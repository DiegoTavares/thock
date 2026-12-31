use super::*;
use crate::calendar_service::SyncState;
use crate::command_line::{Connector, OwnerAction};
use crate::computer_link::tests::wait_until;
use crate::computer_link::{ComputerInvite, LinkError, RefusalCode, Standing, pair_with_owner};
use crate::computer_service::tests::{TestKeychain, switch};
use crate::owner_sync::tests::{Home, LOOPBACK, Laptop};
use crate::vault_lock::{Taken, VaultLock};
use crate::vault_sync::PhoneSyncState;
use crate::vault_sync::tests::{KEY, StubServer, stub_http, write_json};
use crate::{
    calendar_service, computer_service, gmail_service, health_timeline, inbox_service, owner_sync,
    readwise_service, reminder_service, tag_service, today_note, vault_sync,
};
use fs::{FakeFs, Fs};
use gpui::{Entity, TestAppContext};
use project::Project;
use std::sync::Mutex;
use thock_sync_core::{ChangeOutcome, Position};

const NOTE: &str = "daily/2026-10-02.md";
const CONFIG: &str = "schema = 1\n[[routines.installed]]\nid = \"agents\"\nenabled = true\n";

/// A vault on the real disk, where locks are and the services read settings,
/// and on a `FakeFs`, where they read and write notes.
struct Machine {
    folder: tempfile::TempDir,
    root: PathBuf,
    fs: Arc<FakeFs>,
    app_state: Arc<AppState>,
}

impl Machine {
    async fn new(cx: &mut TestAppContext, files: &[(&str, &str)]) -> Self {
        cx.executor().allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("vault");
        std::fs::create_dir(&root).unwrap();
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(&root).await.unwrap();
        for (path, text) in files {
            let path = root.join(path);
            let parent = path.parent().unwrap();
            std::fs::create_dir_all(parent).unwrap();
            std::fs::write(&path, text).unwrap();
            fs.create_dir(parent).await.unwrap();
            fs.write(&path, text.as_bytes()).await.unwrap();
        }
        let app_state = cx.update(|cx| {
            let mut app_state = AppState::test(cx);
            Arc::get_mut(&mut app_state).unwrap().fs = fs.clone();
            <dyn Fs>::set_global(fs.clone(), cx);
            cx.set_global(db::AppDatabase::test_new());
            editor::init(cx);
            workspace::init(app_state.clone(), cx);
            switch(true, cx);
            set_up(folder.path(), folder.path().join("sockets"), cx).unwrap();
            app_state
        });
        Self {
            folder,
            root,
            fs,
            app_state,
        }
    }

    async fn keep_secret(&self, cx: &mut TestAppContext, url: &str, secret: &str) {
        let (url, secret) = (url.to_string(), secret.to_string());
        cx.update(|cx| {
            let provider = zed_credentials_provider::global(cx);
            cx.spawn(async move |cx| {
                provider
                    .write_credentials(&url, "me@example.com", secret.as_bytes(), cx)
                    .await
            })
        })
        .await
        .unwrap();
    }

    /// Runs the app on the vault, as the command does.
    async fn start(&self, cx: &mut TestAppContext) -> Entity<Project> {
        let plan = Plan {
            folder: self.root.clone(),
            invite: None,
            receive: false,
        };
        let app_state = self.app_state.clone();
        cx.update(|cx| {
            crate::init(cx);
            crate::history::init(cx);
            run(plan, app_state, cx)
        })
        .await
        .unwrap();
        cx.update(|cx| {
            let store = self.app_state.workspace_store.read(cx);
            let workspace = store.workspaces().find_map(|weak| weak.upgrade()).unwrap();
            workspace.read(cx).project().clone()
        })
    }

    async fn text(&self, path: &str) -> String {
        self.fs.load(&self.root.join(path)).await.unwrap()
    }
}

#[gpui::test]
async fn an_owner_without_a_screen_does_everything_an_open_one_does(cx: &mut TestAppContext) {
    let bridge = "port = 0\nbind = \"127.0.0.1\"\n";
    let machine = Machine::new(
        cx,
        &[
            (".thock/config.toml", CONFIG),
            (".thock/routines/agents/bridge.toml", bridge),
            (computer_service::COMPUTERS_FILE, LOOPBACK),
            (NOTE, "# Today\n\n## Day planner\n- [ ] Walk\n"),
            ("backlog.md", "one\n"),
        ],
    )
    .await;
    for (url, secret) in [
        ("https://plus.thethock.com/credential", "tpk_test"),
        (vault_sync::KEYCHAIN_URL, &hex::encode(KEY)),
    ] {
        machine.keep_secret(cx, url, secret).await;
    }
    let server = Arc::new(Mutex::new(StubServer::default()));
    {
        let mut server = server.lock().unwrap();
        server.phone_paired = true;
        let write = write_json("c1", NOTE, "Day planner", "- [ ] Buy a card");
        server.queue_write(NOTE, "c1", &write);
    }
    cx.update(|cx| cx.set_http_client(stub_http(server.clone())));
    let project = machine.start(cx).await;

    // Every job of §9.1 is there and is this computer's.
    cx.update(|cx| {
        assert!(is_headless(cx));
        assert!(vault_role::runs_here(&project, cx));
        for (job, is_there) in [
            (
                "calendar",
                calendar_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "mail",
                gmail_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "inbox",
                inbox_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "readwise",
                readwise_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "reminders",
                reminder_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "tags",
                tag_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "health",
                health_timeline::timeline_for_project(&project, cx).is_some(),
            ),
            (
                "today's note",
                today_note::service_for_project(&project, cx).is_some(),
            ),
            (
                "phone",
                vault_sync::service_for_project(&project, cx).is_some(),
            ),
            (
                "agents",
                bridge_service::service_for_project(&project, cx).is_some(),
            ),
            (
                "computers",
                computer_service::service_for_project(&project, cx).is_some(),
            ),
        ] {
            assert!(is_there, "{job} does not run");
        }
        let calendar = calendar_service::service_for_project(&project, cx).unwrap();
        assert!(!matches!(
            calendar.read(cx).state(),
            SyncState::RunsElsewhere { .. }
        ));
    });
    let agents = cx
        .read(|cx| bridge_service::service_for_project(&project, cx))
        .unwrap();
    wait_until(cx, "the agents server listens", || {
        agents.read_with(cx, |agents, _| {
            matches!(agents.state(), bridge_service::BridgeState::Serving { .. })
        })
    })
    .await;
    wait_until(cx, "the vault has a history", || {
        machine.root.join(".thock/history/HEAD").exists()
    })
    .await;

    // The phone's capture goes in and is confirmed.
    let phone = cx
        .read(|cx| vault_sync::service_for_project(&project, cx))
        .unwrap();
    wait_until(cx, "the phone is served", || {
        phone.read_with(cx, |phone, _| {
            matches!(phone.status(), PhoneSyncState::UpToDate { .. })
        })
    })
    .await;
    let note = "# Today\n\n## Day planner\n- [ ] Walk\n- [ ] Buy a card\n";
    assert_eq!(machine.text(NOTE).await, note);
    assert_eq!(
        server.lock().unwrap().plaintext(NOTE).as_deref(),
        Some(note)
    );

    // Another computer connects, and its change is answered.
    let computers = cx
        .read(|cx| computer_service::service_for_project(&project, cx))
        .unwrap();
    let invite = computers
        .update(cx, |computers, cx| computers.begin_link(cx))
        .await
        .unwrap();
    let invite = ComputerInvite {
        addresses: vec!["127.0.0.1".into()],
        ..invite
    };
    // The owner may still be reading its vault, as when anyone joins.
    let paired = loop {
        match pair_with_owner(&invite, "work-laptop", &cx.executor()).await {
            Err(LinkError::Refused(refusal)) if refusal.code == RefusalCode::NotReady => {
                cx.executor().timer(Duration::from_millis(50)).await;
            }
            paired => break paired.unwrap(),
        }
    };
    assert!(
        cx.read(|cx| owner_sync::for_project(&project, cx))
            .is_some()
    );
    let standing = Standing {
        vault_id: paired.vault_id.clone(),
        epoch: 1,
        position: Position::default(),
    };
    let laptop = Laptop::follow(cx, &machine.fs, &paired, standing).await;
    laptop
        .send("a1", "backlog.md", Some("one\n"), "two\n")
        .await;
    let result = laptop.result(cx, "a1").await;
    assert_eq!(result.outcome, ChangeOutcome::Applied);
    assert_eq!(machine.text("backlog.md").await, "two\n");

    // The listener's key and the rest are in the file, and nobody else holds
    // the vault.
    let secrets = SecretsFile::new(machine.folder.path());
    let kept = std::fs::read_to_string(secrets.path()).unwrap();
    assert_eq!(kept.matches("\"username\"").count(), 3, "{kept}");
    // Copying from the keychain knows of every one of them.
    std::fs::write(
        machine.root.join(computer_service::COMPUTERS_FILE),
        machine.text(computer_service::COMPUTERS_FILE).await,
    )
    .unwrap();
    let known = crate::vault_secrets::secrets_of(&machine.root).unwrap();
    let known = known
        .iter()
        .filter(|known| kept.contains(&format!("\"{}\"", known.url)));
    assert_eq!(known.count(), 3);
    assert_eq!(VaultLock::held_by(&machine.root), Some(Holder::Service));

    drop(laptop);
    cx.update(computer_service::close_all_for_test);
}

/// What a command has printed while it still runs.
#[derive(Clone, Default)]
struct Screen(Arc<Mutex<Vec<u8>>>);

impl Screen {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Screen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const GOOGLE_CLIENT: &str = "schema = 1\n[google]\nclient_id = \"client\"\n";

impl Machine {
    /// Runs `thock owner sign-in` in a terminal of its own.
    fn sign_in(
        &self,
        connector: Connector,
        input: &'static str,
        screen: &Screen,
    ) -> impl Future<Output = Result<()>> + use<> {
        let services = owner_commands::Services {
            sockets: self.folder.path().join("sockets"),
            secrets: SecretsFile::new(self.folder.path()),
        };
        let (root, mut screen) = (self.root.clone(), screen.clone());
        smol::unblock(move || {
            let action = OwnerAction::SignIn { connector };
            let mut notes = screen.clone();
            let input = input.as_bytes();
            owner_commands::ask(
                Some(root),
                action,
                &services,
                input,
                &mut screen,
                &mut notes,
            )
        })
    }

    fn secret(&self, url: &str) -> Option<String> {
        let secrets = SecretsFile::new(self.folder.path());
        let (_, secret) = secrets.read(url).unwrap()?;
        Some(String::from_utf8(secret).unwrap())
    }
}

/// Waits for the address on the screen and calls back as the browser does once
/// the person has answered with `answer`.
async fn answer_page(cx: &mut TestAppContext, screen: &Screen, answer: &str) {
    wait_until(cx, "the address is shown", || {
        screen.text().contains("https://accounts.google.com/")
    })
    .await;
    let text = screen.text();
    let address = text.lines().find(|line| line.starts_with("https://"));
    let address = url::Url::parse(address.unwrap()).unwrap();
    let query: std::collections::HashMap<_, _> = address.query_pairs().into_owned().collect();
    let back = url::Url::parse(&query["redirect_uri"]).unwrap();
    let port = back.port().unwrap();
    assert!(
        text.contains(&format!("-L {port}:127.0.0.1:{port} ")),
        "{text}"
    );
    let request = format!(
        "GET {}?{answer}&state={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        back.path(),
        query["state"]
    );
    smol::unblock(move || {
        use std::io::{Read as _, Write as _};
        let mut browser = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        browser.write_all(request.as_bytes()).unwrap();
        let mut page = Vec::new();
        browser.read_to_end(&mut page).ok();
    })
    .await;
}

fn google() -> Arc<dyn http_client::HttpClient> {
    http_client::FakeHttpClient::create(|request| async move {
        let uri = request.uri().to_string();
        let body = if uri.starts_with("https://oauth2.googleapis.com/token") {
            r#"{"access_token":"short","refresh_token":"long","expires_in":3599}"#
        } else if uri.contains("/calendarList") {
            r#"{"items":[{"id":"me@example.com","summary":"Me","primary":true}]}"#
        } else {
            anyhow::bail!("nobody answers {uri}");
        };
        Ok(http_client::Response::builder()
            .status(200)
            .body(body.to_string().into())?)
    })
}

#[gpui::test]
async fn google_is_signed_in_to_from_the_terminal(cx: &mut TestAppContext) {
    let files = [
        (".thock/config.toml", "schema = 1\n"),
        (".thock/google.toml", GOOGLE_CLIENT),
    ];
    let machine = Machine::new(cx, &files).await;
    cx.update(|cx| cx.set_http_client(google()));
    machine.start(cx).await;

    // Refused on Google's page.
    let screen = Screen::default();
    let asked = cx
        .executor()
        .spawn(machine.sign_in(Connector::Google, "", &screen));
    answer_page(cx, &screen, "error=access_denied").await;
    let error = asked.await.unwrap_err().to_string();
    assert!(error.contains("Not signed in to Google"), "{error}");
    assert!(error.contains("was refused"), "{error}");
    assert_eq!(machine.secret(crate::google_auth::KEYCHAIN_URL), None);

    // Agreed to.
    let screen = Screen::default();
    let asked = cx
        .executor()
        .spawn(machine.sign_in(Connector::Google, "", &screen));
    answer_page(cx, &screen, "code=agreed").await;
    asked.await.unwrap();
    let text = screen.text();
    assert!(
        text.contains("Signed in to Google as me@example.com."),
        "{text}"
    );
    for secret in ["short", "long", "agreed"] {
        assert!(!text.contains(secret), "{text}");
    }
    assert_eq!(
        machine.secret(crate::google_auth::KEYCHAIN_URL).as_deref(),
        Some("long")
    );
    let google = machine.text(".thock/google.toml").await;
    assert!(google.contains("me@example.com"), "{google}");

    // Left alone.
    cx.update(|cx| cx.global_mut::<Headless>().sign_in_time = Duration::from_millis(50));
    let screen = Screen::default();
    let error = machine.sign_in(Connector::Google, "", &screen).await;
    let error = error.unwrap_err().to_string();
    assert!(
        error.contains("nobody finished the sign-in in time"),
        "{error}"
    );
    cx.update(computer_service::close_all_for_test);
}

/// The second one gets the page, and the first is told why it gets no answer.
#[gpui::test]
async fn a_second_sign_in_takes_the_place_of_the_first(cx: &mut TestAppContext) {
    let files = [
        (".thock/config.toml", "schema = 1\n"),
        (".thock/google.toml", GOOGLE_CLIENT),
    ];
    let machine = Machine::new(cx, &files).await;
    cx.update(|cx| cx.set_http_client(google()));
    machine.start(cx).await;
    let (first, second) = (Screen::default(), Screen::default());
    let left = cx
        .executor()
        .spawn(machine.sign_in(Connector::Google, "", &first));
    wait_until(cx, "the first address is shown", || {
        first.text().contains("https://accounts.google.com/")
    })
    .await;
    let asked = cx
        .executor()
        .spawn(machine.sign_in(Connector::Google, "", &second));
    let error = left.await.unwrap_err().to_string();
    assert!(error.contains("another sign-in was started"), "{error}");
    answer_page(cx, &second, "code=agreed").await;
    asked.await.unwrap();
    cx.update(computer_service::close_all_for_test);
}

#[gpui::test]
async fn readwise_takes_a_token_from_standard_input(cx: &mut TestAppContext) {
    let machine = Machine::new(cx, &[(".thock/config.toml", "schema = 1\n")]).await;
    cx.update(|cx| {
        cx.set_http_client(http_client::FakeHttpClient::create(|request| async move {
            let is_known = request
                .headers()
                .get("Authorization")
                .is_some_and(|token| token == "Token good-token");
            Ok(http_client::Response::builder()
                .status(if is_known { 204 } else { 401 })
                .body(Default::default())?)
        }))
    });
    let project = machine.start(cx).await;
    let kept = |machine: &Machine| machine.secret(readwise_service::KEYCHAIN_URL);
    let offered = |machine: &Machine| machine.secret(readwise_service::OFFERED_URL);

    for (token, sentence) in [("", "No token was given"), ("bad-token\n", "Not signed in")] {
        let screen = Screen::default();
        let error = machine.sign_in(Connector::Readwise, token, &screen).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(sentence), "{error}");
        assert!(!error.contains("bad-token"), "{error}");
        assert_eq!((kept(&machine), offered(&machine)), (None, None));
    }

    let screen = Screen::default();
    machine
        .sign_in(Connector::Readwise, "good-token\n", &screen)
        .await
        .unwrap();
    let text = screen.text();
    assert!(text.contains(readwise_service::TOKEN_PAGE_URL), "{text}");
    assert!(text.contains("Signed in to Readwise."), "{text}");
    assert!(!text.contains("good-token"), "{text}");
    assert_eq!(kept(&machine).as_deref(), Some("good-token"));
    assert_eq!(offered(&machine), None);

    // The command is ended while the service looks at what it left.
    for (token, is_good) in [("good-token", true), ("bad-token", false)] {
        cx.update(|cx| {
            let offer = zed_credentials_provider::global(cx);
            cx.spawn(async move |cx| {
                offer
                    .write_credentials(readwise_service::OFFERED_URL, "", token.as_bytes(), cx)
                    .await
            })
        })
        .await
        .unwrap();
        assert!(offered(&machine).is_some());
        let adopted = cx.update(|cx| {
            readwise_service::service_for_project(&project, cx)
                .unwrap()
                .update(cx, |readwise, cx| readwise.adopt_offered_token(cx))
        });
        assert_eq!(adopted.await.is_ok(), is_good);
        assert_eq!(offered(&machine), None, "{token}");
    }
    cx.update(computer_service::close_all_for_test);
}

/// Another process is another holder of the lock: the system can't tell them
/// apart.
#[gpui::test]
async fn a_second_thock_on_the_folder_only_edits(cx: &mut TestAppContext) {
    let machine = Machine::new(
        cx,
        &[
            (".thock/config.toml", CONFIG),
            (
                computer_service::COMPUTERS_FILE,
                "port = 0\nbind = \"127.0.0.1\"\n[[computer]]\nname = \"work-laptop\"\n\
                 secret_sha256 = \"00\"\n",
            ),
            (NOTE, "one\n"),
        ],
    )
    .await;
    cx.update(|cx| cx.remove_global::<Headless>());
    for (url, secret) in [
        ("https://plus.thethock.com/credential", "tpk_test"),
        (vault_sync::KEYCHAIN_URL, &hex::encode(KEY)),
    ] {
        machine.keep_secret(cx, url, secret).await;
    }
    let server = Arc::new(Mutex::new(StubServer::default()));
    cx.update(|cx| cx.set_http_client(stub_http(server.clone())));
    let Taken::Lock(service) = VaultLock::take(&machine.root, Holder::Service, true).unwrap()
    else {
        panic!("the lock is taken");
    };
    cx.update(|cx| {
        crate::init(cx);
        crate::history::init(cx);
    });
    let opened = cx
        .update(|cx| {
            workspace::open_paths(
                std::slice::from_ref(&machine.root),
                machine.app_state.clone(),
                OpenOptions::default(),
                cx,
            )
        })
        .await
        .unwrap();
    let project = opened
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    wait_until(cx, "the window knows", || {
        cx.read(|cx| vault_role::is_viewer(&project, cx))
    })
    .await;
    cx.run_until_parked();

    let idle = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let computers = computer_service::service_for_project(&project, cx).unwrap();
            assert_eq!(
                *computers.read(cx).listener_state(),
                computer_service::ListenerState::Closed
            );
            assert!(owner_sync::for_project(&project, cx).is_none());
            assert!(editor_sync::for_project(&project, cx).is_none());
            let agents = bridge_service::service_for_project(&project, cx).unwrap();
            assert!(matches!(
                agents.read(cx).state(),
                bridge_service::BridgeState::RunsElsewhere { .. }
            ));
            let phone = vault_sync::service_for_project(&project, cx).unwrap();
            assert!(matches!(
                phone.read(cx).status(),
                PhoneSyncState::RunsElsewhere { .. }
            ));
        });
        let server = server.lock().unwrap();
        assert!(server.plaintext(NOTE).is_none(), "the vault was published");
    };
    idle(cx);
    let link = cx
        .update(|cx| computer_service::service_for_project(&project, cx))
        .unwrap()
        .update(cx, |computers, cx| computers.begin_link(cx))
        .await;
    assert!(format!("{:#}", link.unwrap_err()).contains("another Thock on this computer"));

    // A file is edited all the same.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(machine.root.join(NOTE), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "zero\n")], None, cx));
    project
        .update(cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .unwrap();
    assert_eq!(machine.text(NOTE).await, "zero\none\n");

    // The window leaves the vault to a service that restarts.
    drop(service);
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    idle(cx);
    cx.update(computer_service::close_all_for_test);
}

/// Of two windows, the second takes over when the first is closed.
#[gpui::test]
async fn a_second_window_takes_over_from_the_first(cx: &mut TestAppContext) {
    let machine = Machine::new(cx, &[(".thock/config.toml", "schema = 1\n")]).await;
    cx.update(|cx| cx.remove_global::<Headless>());
    let Taken::Lock(first) = VaultLock::take(&machine.root, Holder::Window, true).unwrap() else {
        panic!("the lock is taken");
    };
    let project = Project::test(machine.fs.clone(), [machine.root.as_path()], cx).await;
    cx.update(|cx| vault_role::attach(&project, cx));
    cx.run_until_parked();
    cx.update(|cx| assert!(vault_role::is_viewer(&project, cx)));
    drop(first);
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    cx.update(|cx| assert!(vault_role::runs_here(&project, cx)));
    assert_eq!(VaultLock::held_by(&machine.root), Some(Holder::Window));
}

/// With the switch off nothing of this is there, unless a service has been.
#[gpui::test]
async fn one_window_with_the_switch_off_leaves_no_lock(cx: &mut TestAppContext) {
    let machine = Machine::new(cx, &[(".thock/config.toml", "schema = 1\n")]).await;
    cx.update(|cx| {
        cx.remove_global::<Headless>();
        switch(false, cx);
    });
    let project = Project::test(machine.fs.clone(), [machine.root.as_path()], cx).await;
    cx.update(|cx| vault_role::attach(&project, cx));
    cx.run_until_parked();
    cx.update(|cx| assert!(vault_role::runs_here(&project, cx)));
    assert!(!machine.root.join(".thock/sync").exists());
}

fn arguments(folder: &Path) -> HeadlessArgs {
    HeadlessArgs {
        headless: true,
        join: false,
        receive: false,
        folder: folder.into(),
        data: crate::command_line::DataDir {
            user_data_dir: None,
        },
    }
}

#[test]
fn only_a_vault_is_opened_without_a_screen() {
    let folder = tempfile::tempdir().unwrap();
    let ask = |folder: &Path| prepare(&arguments(folder), std::io::empty());
    let refused = |folder: &Path| ask(folder).unwrap_err().to_string();
    assert!(refused(folder.path()).contains("is not a Thock vault"));
    assert!(refused(&folder.path().join("missing")).contains("There is no folder at"));
    let file = folder.path().join("file");
    std::fs::write(&file, "").unwrap();
    assert!(refused(&file).contains("is a file"));

    let config = folder.path().join(".thock/config.toml");
    std::fs::create_dir(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "schema = ").unwrap();
    assert!(refused(folder.path()).contains("can't be opened"));
    std::fs::write(&config, "schema = 1\n").unwrap();
    let plan = ask(folder.path()).unwrap();
    assert_eq!(plan.folder, folder.path().canonicalize().unwrap());
    assert!(plan.invite.is_none());
}

/// A copy that was joined and never opened has no settings yet.
#[test]
fn a_new_copy_is_opened_without_its_settings() {
    let folder = tempfile::tempdir().unwrap();
    let state = folder.path().join(STATE_FILE);
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(state, r#"{"role":"editor","owner_name":"home-server"}"#).unwrap();
    prepare(&arguments(folder.path()), std::io::empty()).unwrap();
}

#[gpui::test]
async fn a_vault_is_received_in_an_empty_folder(cx: &mut TestAppContext) {
    crate::owner_sync::tests::init_test(cx);
    let folder = PathBuf::from("/empty");
    let arguments = HeadlessArgs {
        receive: true,
        ..arguments(&folder)
    };
    // The folder isn't a vault yet, and nothing is read.
    let plan = prepare(&arguments, "a line".as_bytes()).unwrap();
    assert!(plan.receive && plan.invite.is_none());
    assert_eq!(plan.folder, folder);

    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/empty",
        serde_json::json!({ ".thock": { "config.toml": "" } }),
    )
    .await;
    let mut app = cx.to_async();
    let refused = receive(
        plan.folder,
        "work-laptop".into(),
        fs,
        |_| panic!("a link was shown"),
        &mut app,
    );
    let error = refused.await.err().expect("it waits in a vault");
    assert!(error.to_string().contains("empty one"), "{error}");
}

#[gpui::test]
async fn a_link_on_standard_input_makes_a_copy(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let folder = PathBuf::from("/copy");
    let join = |text: &str| {
        let arguments = HeadlessArgs {
            join: true,
            ..arguments(&folder)
        };
        prepare(&arguments, text.as_bytes())
    };
    assert!(join("").unwrap_err().to_string().contains("standard input"));
    assert!(join("https://example.com\n").is_err());

    let link = home.invite.to_link();
    let plan = join(&format!("{link}\nmore")).unwrap();
    assert_eq!(plan.folder, folder);
    let laptop: Arc<dyn Fs> = FakeFs::new(cx.executor());
    let joined = cx
        .update(|cx| {
            editor_sync::join(
                plan.invite.unwrap(),
                plan.folder,
                "work-laptop".into(),
                laptop.clone(),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(joined.owner, "home-server");
    let state = laptop.load(&folder.join(STATE_FILE)).await.unwrap();
    assert!(vault_role::is_a_copy(&state));
    let secret = editor_sync::kept_secret(&state).unwrap();
    let keychain = cx.read(|cx| cx.global::<TestKeychain>().0.entries());
    assert!(keychain.contains(&secret.url));
    home.quit(cx);
}

/// Whoever is at work in the folder would write over what joining writes.
#[gpui::test]
async fn a_folder_that_another_thock_has_open_is_not_joined(cx: &mut TestAppContext) {
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".thock")).unwrap();
    let laptop = FakeFs::new(cx.executor());
    // All that a joining which failed leaves.
    let lock = root.join(crate::vault_lock::LOCK_FILE);
    laptop.create_dir(lock.parent().unwrap()).await.unwrap();
    laptop.write(&lock, b"window").await.unwrap();
    let join = |cx: &mut TestAppContext| {
        let (invite, root, fs) = (home.invite.clone(), root.clone(), laptop.clone());
        cx.update(|cx| editor_sync::join(invite, root, "work-laptop".into(), fs, cx))
    };
    let held = VaultLock::take(&root, Holder::Window, true).unwrap();
    let error = join(cx).await.unwrap_err().to_string();
    assert!(error.contains("has this folder open"), "{error}");
    drop(held);
    // The link was not used up.
    join(cx).await.unwrap();
    home.quit(cx);
}

#[test]
fn a_sign_in_can_be_finished_on_another_computer() {
    let text = sign_in_elsewhere(
        "https://accounts.example.com/auth?client_id=1",
        "http://127.0.0.1:49200/callback",
    );
    assert!(text.contains("https://accounts.example.com/auth?client_id=1"));
    assert!(text.contains("-L 49200:127.0.0.1:49200 "), "{text}");
}
