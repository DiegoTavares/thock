use super::*;
use crate::owner_sync::tests::Home;
use gpui::TestAppContext;

fn services_in(sockets: PathBuf) -> Services {
    let secrets = SecretsFile::new(&sockets.join("config"));
    Services { sockets, secrets }
}

/// A service on an owner's vault, and a terminal on the same computer.
struct Service {
    home: Home,
    /// Real, as both ends look for it on the disk. What is in it is the
    /// owner's `/vault`.
    folder: tempfile::TempDir,
    sockets: PathBuf,
}

impl Service {
    async fn new(cx: &mut TestAppContext) -> Self {
        let home = Home::new(cx, &[("a.md", "one\n")]).await;
        let folder = tempfile::tempdir().unwrap();
        let sockets = folder.path().join("sockets");
        cx.update(|cx| serve(&sockets, folder.path(), &home.project, cx))
            .unwrap();
        Self {
            home,
            folder,
            sockets,
        }
    }

    /// What a command prints, or the sentence it fails with.
    async fn ask(&self, action: OwnerAction) -> Result<(String, String), String> {
        self.ask_with(action, "").await
    }

    async fn ask_with(
        &self,
        action: OwnerAction,
        input: &'static str,
    ) -> Result<(String, String), String> {
        let (folder, sockets) = (self.folder.path().to_path_buf(), self.sockets.clone());
        // The terminal is another process and waits for the answer.
        smol::unblock(move || {
            let (mut output, mut notes) = (Vec::new(), Vec::new());
            let services = services_in(sockets);
            ask(
                Some(folder),
                action,
                &services,
                input.as_bytes(),
                &mut output,
                &mut notes,
            )
            .map_err(|error| format!("{error:#}"))?;
            let text = |bytes| String::from_utf8(bytes).unwrap();
            Ok((text(output), text(notes)))
        })
        .await
    }

    fn quit(self, cx: &mut TestAppContext) {
        cx.update(|cx| cx.global_mut::<GlobalServing>().0.clear());
        assert_eq!(std::fs::read_dir(&self.sockets).unwrap().count(), 0);
        self.home.quit(cx);
    }
}

#[gpui::test]
async fn the_status_names_the_computers_and_what_waits(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let (before, _) = service.ask(OwnerAction::Status).await.unwrap();
    assert!(before.contains("Computers: none"), "{before}");
    assert!(before.contains("Second versions: none"), "{before}");

    let laptop = service.home.connect(cx).await;
    let second = "a (second version, work-laptop, 2026-12-30 14.05).md";
    crate::owner_sync::tests::write(&service.home.fs, second, "two\n").await;
    cx.run_until_parked();
    let (status, notes) = service.ask(OwnerAction::Status).await.unwrap();
    for line in [
        "Vault: /vault",
        "Role: owner",
        "Epoch: 1",
        "  work-laptop: connected",
        "Phone: not connected",
        &format!("  {second}"),
    ] {
        assert!(status.contains(line), "{line:?} is not in:\n{status}");
    }
    assert!(status.contains("last called 20"), "{status}");
    assert_eq!(notes, "");
    // Nothing that lets anyone in.
    assert!(!status.contains("secret"), "{status}");
    drop(laptop);
    service.quit(cx);
}

#[gpui::test]
async fn a_link_is_printed_alone(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let (link, notes) = service.ask(OwnerAction::ConnectComputer).await.unwrap();
    let invite = crate::computer_link::ComputerInvite::parse(&link).unwrap();
    assert_eq!(invite.name, "home-server");
    assert_eq!(link, format!("{}\n", invite.to_link()));
    assert!(notes.contains("works once"), "{notes}");
    service.quit(cx);
}

#[gpui::test]
async fn a_computer_is_disconnected_by_name(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let disconnect = |name: &str| {
        service.ask(OwnerAction::Disconnect {
            name: name.to_string(),
        })
    };
    let error = disconnect("work-laptop").await.unwrap_err();
    assert!(error.contains("none is connected"), "{error}");

    let laptop = service.home.connect(cx).await;
    let error = disconnect("old-laptop").await.unwrap_err();
    assert!(
        error.contains("No computer is called old-laptop"),
        "{error}"
    );
    assert!(error.contains("work-laptop"), "{error}");
    assert!(laptop.link.is_open());

    disconnect("work-laptop").await.unwrap();
    laptop.link.ended().await;
    let (status, _) = service.ask(OwnerAction::Status).await.unwrap();
    assert!(status.contains("Computers: none"), "{status}");
    drop(laptop);
    service.quit(cx);
}

#[gpui::test]
async fn an_address_is_added(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let add = |address: &str| {
        service.ask(OwnerAction::AddAddress {
            address: address.to_string(),
        })
    };
    assert!(add("not an address").await.is_err());
    add("192.0.2.10").await.unwrap();
    let (link, _) = service.ask(OwnerAction::ConnectComputer).await.unwrap();
    let invite = crate::computer_link::ComputerInvite::parse(&link).unwrap();
    assert!(invite.addresses.contains(&"192.0.2.10".to_string()));
    service.quit(cx);
}

/// The rest of it is in `handover/tests.rs`.
#[gpui::test]
async fn a_move_asks_where_to(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    for (input, sentence) in [
        ("", "No link was given"),
        ("old-laptop\n", "No computer is called old-laptop"),
        ("thock://computer?v=1\n", "link"),
    ] {
        let error = service.ask_with(OwnerAction::MoveTo, input).await;
        let error = error.unwrap_err();
        assert!(error.contains(sentence), "{error}");
    }
    service.quit(cx);
}

#[gpui::test]
async fn a_computer_is_allowed_the_thock_agent_and_refused_it_by_name(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let server = crate::agent_credential::tests::serve(cx).await;
    let allow = |name: &str| service.ask(OwnerAction::AllowAgent { name: name.into() });
    let revoke = |name: &str| service.ask(OwnerAction::RevokeAgent { name: name.into() });
    let error = allow("work-laptop").await.unwrap_err();
    assert!(error.contains("none is connected"), "{error}");
    let laptop = service.home.connect(cx).await;
    let error = revoke("old-laptop").await.unwrap_err();
    assert!(
        error.contains("No computer is called old-laptop"),
        "{error}"
    );

    let (text, notes) = allow("work-laptop").await.unwrap();
    assert_eq!(text, "work-laptop can use the Thock Agent now.\n");
    assert_eq!(notes, "");
    let (status, _) = service.ask(OwnerAction::Status).await.unwrap();
    assert!(
        status.contains("work-laptop: connected, may use the Thock Agent"),
        "{status}"
    );
    assert!(!status.contains("tpa_"), "{status}");
    assert_eq!(server.lock().unwrap().agents.names(), ["work-laptop"]);

    server.lock().unwrap().agents.half_ends = 1;
    let (text, _) = revoke("work-laptop").await.unwrap();
    assert!(text.contains("still being turned off"), "{text}");
    let (status, _) = service.ask(OwnerAction::Status).await.unwrap();
    assert!(
        status.contains("Thock Agent: The Thock Agent is still being turned off"),
        "{status}"
    );
    let (text, _) = revoke("work-laptop").await.unwrap();
    assert_eq!(text, "work-laptop can't use the Thock Agent any more.\n");
    assert!(server.lock().unwrap().agents.names().is_empty());
    drop(laptop);
    service.quit(cx);
}

#[gpui::test]
async fn only_its_user_reaches_the_service(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&service.sockets), 0o700);
    let folder = service.folder.path().canonicalize().unwrap();
    assert_eq!(mode(&socket_path(&service.sockets, &folder)), 0o600);
    service.quit(cx);
}

/// Neither may keep the next one from being answered.
#[gpui::test]
async fn nonsense_and_silence_are_survived(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let folder = service.folder.path().canonicalize().unwrap();
    let socket = socket_path(&service.sockets, &folder);
    let silent = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    let answer = smol::unblock(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
        stream.write_all(b"{\"command\":\"dance\"}\n").unwrap();
        let mut answer = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut answer)
            .unwrap();
        answer
    })
    .await;
    assert!(answer.contains("another version"), "{answer}");
    service.ask(OwnerAction::Status).await.unwrap();
    drop(silent);
    service.quit(cx);
}

/// A socket that a crashed service left is not one that runs.
#[gpui::test]
async fn a_new_service_takes_the_place_of_a_dead_one(cx: &mut TestAppContext) {
    let service = Service::new(cx).await;
    let folder = service.folder.path().canonicalize().unwrap();
    let socket = socket_path(&service.sockets, &folder);
    cx.update(|cx| cx.global_mut::<GlobalServing>().0.clear());
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());
    let error = service.ask(OwnerAction::Status).await.unwrap_err();
    assert!(error.contains("No Thock runs for"), "{error}");

    let project = service.home.project.clone();
    cx.update(|cx| serve(&service.sockets, &folder, &project, cx))
        .unwrap();
    drop(project);
    service.ask(OwnerAction::Status).await.unwrap();
    service.quit(cx);
}

#[test]
fn a_command_without_a_service_says_so() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join(".thock")).unwrap();
    let services = services_in(folder.path().join("sockets"));
    let ask_for = |vault: Option<PathBuf>, action| {
        let (mut output, mut notes) = (Vec::new(), Vec::new());
        // Never read, as nobody is there to give the token to.
        let input = "a-token\n".as_bytes();
        let error = super::ask(vault, action, &services, input, &mut output, &mut notes)
            .unwrap_err()
            .to_string();
        assert!(output.is_empty() && notes.is_empty());
        error
    };
    let ask = |vault| ask_for(vault, OwnerAction::Status);
    let vault = folder.path().to_path_buf();
    assert!(ask(Some(vault.clone())).contains("No Thock runs for"));
    assert!(ask(Some(vault.join("missing"))).contains("There is no folder"));
    assert!(ask(None).contains("No Thock runs without a screen"));

    for connector in [Connector::Google, Connector::Readwise] {
        let error = ask_for(Some(vault.clone()), OwnerAction::SignIn { connector });
        assert!(error.contains("No Thock runs for"), "{error}");
    }
    assert!(!services.secrets.path().exists());

    let held = VaultLock::take(&vault, Holder::Window, true).unwrap();
    assert!(ask(Some(vault)).contains("open in a Thock window"));
    drop(held);
}

#[test]
fn a_question_says_what_the_command_was() {
    let question = Question::Disconnect {
        name: "work-laptop".into(),
    };
    assert_eq!(
        serde_json::to_string(&question).unwrap(),
        r#"{"command":"disconnect","name":"work-laptop"}"#
    );
}
