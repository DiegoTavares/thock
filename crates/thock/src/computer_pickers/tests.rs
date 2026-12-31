use super::*;
use crate::calendar_service::ShownToasts;
use crate::computer_link::pair_with_owner;
use crate::computer_service::tests::{MemoryKeychain, switch, wait_until};
use crate::computer_service::{AllowThockAgent, DisconnectComputer, ShowSecondVersions};
use fs::{FakeFs, Fs as _};
use gpui::{KeyBinding as Binding, TestAppContext, VisualTestContext};
use serde_json::json;
use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
use std::path::Path;
use workspace::MultiWorkspace;
use zed_credentials_provider::ZedCredentialsProvider;

const OLDER: &str = "a (second version, work-laptop, 2026-12-29 09.00).md";
const NEWER: &str = "daily/b (second version, old-laptop, 2026-12-30 14.05).md";

struct Setup {
    workspace: Entity<Workspace>,
    service: Entity<ComputerService>,
    fs: Arc<FakeFs>,
    cx: VisualTestContext,
}

fn bind_keymap(keymap: &str, cx: &mut App) {
    let bindings: Vec<Binding> = match KeymapFile::load(keymap, cx) {
        KeymapFileLoadResult::Success { key_bindings }
        | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
        KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
    };
    cx.bind_keys(bindings);
}

/// A vault in a workspace, with the shipped keymaps.
async fn setup(cx: &mut TestAppContext, vim: bool, tree: serde_json::Value) -> Setup {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(ZedCredentialsProvider(Arc::new(MemoryKeychain::default())));
        command_palette_hooks::init(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        bind_keymap(
            include_str!("../../../../assets/keymaps/default-linux.json"),
            cx,
        );
        if vim {
            bind_keymap(include_str!("../../../../assets/keymaps/vim.json"), cx);
        }
        crate::vault_role::init(cx);
        crate::computer_service::init(cx);
        crate::calendar_service::init(cx);
        crate::gmail_service::init(cx);
        crate::readwise_service::init(cx);
        crate::inbox_service::init(cx);
        crate::reminder_service::init(cx);
        crate::health_timeline::init(cx);
        crate::vault_sync::init(cx);
        crate::bridge_service::init(cx);
        switch(true, cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/vault", tree).await;
    fs.create_dir(Path::new("/vault/.thock/sync"))
        .await
        .unwrap();
    fs.write(
        Path::new("/vault/.thock/sync/computers.toml"),
        crate::owner_sync::tests::LOOPBACK.as_bytes(),
    )
    .await
    .unwrap();
    let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let service = cx.update(|cx| {
        let service = ComputerService::attach_for_test(Path::new("/vault"), &project, cx);
        crate::owner_sync::attach(&project, &service, cx);
        service
    });
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    Setup {
        workspace,
        service,
        fs,
        cx,
    }
}

impl Setup {
    fn modal<M: ModalView>(&self) -> Option<Entity<M>> {
        self.workspace
            .read_with(&self.cx, |workspace, cx| workspace.active_modal::<M>(cx))
    }

    fn picker(&self) -> Entity<RowPicker> {
        self.modal().expect("the picker is open")
    }

    /// The row under the cursor.
    fn row(&self) -> String {
        self.picker().read_with(&self.cx, |picker, cx| {
            let delegate = &picker.picker.read(cx).delegate;
            delegate.rows[delegate.selected_index].0.to_string()
        })
    }

    fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    /// The files that are open, pane by pane.
    fn open_files(&self) -> Vec<Vec<String>> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .panes()
                .iter()
                .map(|pane| {
                    pane.read(cx)
                        .items()
                        .filter_map(|item| item.project_path(cx))
                        .map(|path| path.path.as_unix_str().to_string())
                        .collect()
                })
                .collect()
        })
    }

    async fn pair(&self, name: &str) {
        let mut cx = self.cx.clone();
        let invite = self
            .service
            .update(&mut cx, |service, cx| service.begin_link(cx))
            .await
            .unwrap();
        // The first hash of the folder may still be running.
        for _ in 0..500 {
            if pair_with_owner(&invite, name, &cx.executor()).await.is_ok() {
                return;
            }
            cx.executor()
                .timer(std::time::Duration::from_millis(2))
                .await;
        }
        panic!("{name} couldn't connect");
    }

    fn computers(&self) -> Vec<String> {
        self.service.read_with(&self.cx, |service, _| {
            let mut names: Vec<String> = service
                .computers()
                .into_iter()
                .map(|computer| computer.name)
                .collect();
            names.sort();
            names
        })
    }
}

fn with_second_versions() -> serde_json::Value {
    json!({
        "a.md": "a\n",
        OLDER: "a, on the laptop\n",
        "daily": {
            "b.md": "b\n",
            "b (second version, old-laptop, 2026-12-30 14.05).md": "b, on the laptop\n",
        },
    })
}

#[gpui::test]
async fn enter_opens_a_note_and_its_second_version_side_by_side(cx: &mut TestAppContext) {
    let mut setup = setup(cx, false, with_second_versions()).await;
    setup.cx.dispatch_action(ShowSecondVersions);
    // The newest is first.
    assert_eq!(setup.row(), "daily/b");
    setup.cx.simulate_keystrokes("down");
    assert_eq!(setup.row(), "a");
    setup.cx.simulate_keystrokes("up");
    assert_eq!(setup.row(), "daily/b");
    setup.cx.simulate_keystrokes("down enter");
    setup.cx.run_until_parked();
    assert!(setup.modal::<RowPicker>().is_none());
    let mut open = setup.open_files();
    open.sort();
    assert_eq!(open, [vec![OLDER.to_string()], vec!["a.md".to_string()]]);
}

#[gpui::test]
async fn a_second_version_without_its_note_opens_alone(cx: &mut TestAppContext) {
    let mut setup = setup(cx, true, with_second_versions()).await;
    setup
        .fs
        .remove_file(Path::new("/vault/daily/b.md"), Default::default())
        .await
        .unwrap();
    setup.cx.run_until_parked();
    setup.cx.dispatch_action(ShowSecondVersions);
    setup.cx.simulate_keystrokes("j");
    assert_eq!(setup.row(), "a");
    setup.cx.simulate_keystrokes("k enter");
    setup.cx.run_until_parked();
    let open: Vec<String> = setup.open_files().into_iter().flatten().collect();
    assert_eq!(open, [NEWER]);
}

#[gpui::test]
async fn escape_closes_the_second_versions_and_gives_the_focus_back(cx: &mut TestAppContext) {
    let mut setup = setup(cx, false, with_second_versions()).await;
    let before = setup.focused();
    assert!(before.is_some());
    setup.cx.dispatch_action(ShowSecondVersions);
    assert_ne!(setup.focused(), before);
    setup.cx.simulate_keystrokes("escape");
    assert!(setup.modal::<RowPicker>().is_none());
    assert_eq!(setup.focused(), before);
    assert!(setup.open_files().into_iter().flatten().next().is_none());
}

#[gpui::test]
async fn without_a_second_version_no_picker_opens(cx: &mut TestAppContext) {
    let mut setup = setup(cx, false, json!({ "a.md": "a\n" })).await;
    setup.cx.dispatch_action(ShowSecondVersions);
    setup.cx.dispatch_action(DisconnectComputer);
    assert!(setup.modal::<RowPicker>().is_none());
}

async fn disconnecting(cx: &mut TestAppContext, vim: bool, next: &str) {
    let mut setup = setup(cx, vim, json!({ "a.md": "a\n" })).await;
    setup.pair("old-laptop").await;
    setup.pair("work-laptop").await;
    assert_eq!(setup.computers(), ["old-laptop", "work-laptop"]);
    let before = setup.focused();

    // Leaving the picker, or keeping the computer, changes nothing.
    setup.cx.dispatch_action(DisconnectComputer);
    setup.cx.simulate_keystrokes("escape");
    assert_eq!(setup.focused(), before);
    setup.cx.dispatch_action(DisconnectComputer);
    setup.cx.simulate_keystrokes(next);
    let chosen = setup.row();
    setup.cx.simulate_keystrokes("enter");
    assert!(setup.modal::<DisconnectComputerModal>().is_some());
    setup.cx.simulate_keystrokes("enter");
    assert!(setup.modal::<DisconnectComputerModal>().is_none());
    assert_eq!(setup.computers().len(), 2);
    assert_eq!(setup.focused(), before);

    setup.cx.dispatch_action(DisconnectComputer);
    setup
        .cx
        .simulate_keystrokes(&format!("{next} enter escape"));
    assert!(setup.modal::<DisconnectComputerModal>().is_none());
    assert_eq!(setup.computers().len(), 2);

    setup.cx.dispatch_action(DisconnectComputer);
    setup
        .cx
        .simulate_keystrokes(&format!("{next} enter {next} enter"));
    assert!(setup.modal::<DisconnectComputerModal>().is_none());
    let left = setup.computers();
    assert_eq!(left.len(), 1);
    assert!(!left.contains(&chosen));
    wait_until(&setup.cx, "the list is saved", || {
        let list = setup
            .fs
            .read_file_sync("/vault/.thock/sync/computers.toml")
            .unwrap();
        !String::from_utf8(list).unwrap().contains(&chosen)
    })
    .await;
}

#[gpui::test]
async fn disconnecting_a_computer_asks_first(cx: &mut TestAppContext) {
    disconnecting(cx, false, "down").await;
}

#[gpui::test]
async fn vim_motions_disconnect_a_computer(cx: &mut TestAppContext) {
    disconnecting(cx, true, "j").await;
}

async fn allowing_the_agent(cx: &mut TestAppContext, vim: bool, next: &str) {
    let mut setup = setup(cx, vim, json!({ "a.md": "a\n" })).await;
    let server = crate::agent_credential::tests::serve(cx).await;
    setup.pair("old-laptop").await;
    setup.pair("work-laptop").await;
    let before = setup.focused();
    let allowed = |setup: &Setup| -> Vec<String> {
        setup.service.read_with(&setup.cx, |service, _| {
            let computers = service.computers().into_iter();
            computers
                .filter(|computer| computer.agent.is_allowed())
                .map(|computer| computer.name)
                .collect()
        })
    };

    setup.cx.dispatch_action(AllowThockAgent);
    setup.cx.simulate_keystrokes("escape");
    assert_eq!(setup.focused(), before);
    assert!(allowed(&setup).is_empty());

    setup.cx.dispatch_action(AllowThockAgent);
    setup.cx.simulate_keystrokes(next);
    let chosen = setup.row();
    setup.cx.simulate_keystrokes("enter");
    assert!(setup.modal::<RowPicker>().is_none());
    assert_eq!(setup.focused(), before);
    wait_until(&setup.cx, "one is made", || {
        server.lock().unwrap().agents.names() == [chosen.as_str()]
    })
    .await;
    assert_eq!(allowed(&setup), [chosen.as_str()]);

    // The same keys on the same row turn it off.
    setup.cx.dispatch_action(AllowThockAgent);
    setup.cx.simulate_keystrokes(&format!("{next} enter"));
    wait_until(&setup.cx, "it is ended", || {
        server.lock().unwrap().agents.names().is_empty()
    })
    .await;
    assert!(allowed(&setup).is_empty());
}

#[gpui::test]
async fn a_computer_is_allowed_the_thock_agent_with_the_keyboard(cx: &mut TestAppContext) {
    allowing_the_agent(cx, false, "down").await;
}

#[gpui::test]
async fn vim_motions_allow_a_computer_the_thock_agent(cx: &mut TestAppContext) {
    allowing_the_agent(cx, true, "j").await;
}

#[gpui::test]
async fn an_editing_computer_signs_in_to_nothing_and_links_nobody(cx: &mut TestAppContext) {
    let state = crate::vault_role::tests::EDITOR_STATE;
    let tree = json!({ ".thock": { "sync": { "state.json": state } }, "a.md": "a\n" });
    let mut setup = setup(cx, false, tree).await;
    let before = setup.focused();
    // Every action that calls `says_not_here`.
    let actions: Vec<Box<dyn gpui::Action>> = vec![
        Box::new(crate::calendar_service::ConnectGoogleWorkspace),
        Box::new(crate::calendar_service::ChooseCalendars),
        Box::new(crate::calendar_service::SyncCalendarNow),
        Box::new(crate::calendar_service::DisconnectGoogleWorkspace),
        Box::new(crate::gmail_service::SyncGmailNow),
        Box::new(crate::gmail_service::EnableGmailArchive),
        Box::new(crate::gmail_service::DisableGmailArchive),
        Box::new(crate::gmail_service::AllowGmailReplies),
        Box::new(crate::readwise_service::ConnectReadwise),
        Box::new(crate::readwise_service::DisconnectReadwise),
        Box::new(crate::readwise_service::SyncReadwiseNow),
        Box::new(crate::inbox_service::SyncInboxNow),
        Box::new(crate::inbox_service::RunInboxAutoArchive),
        Box::new(crate::reminder_service::RebuildReminders),
        Box::new(crate::health_timeline::RebuildHealthTimeline),
        Box::new(crate::vault_sync::ConnectPhone),
        Box::new(crate::vault_sync::DisconnectPhone),
        Box::new(crate::vault_sync::TurnVaultSyncOff),
        Box::new(crate::vault_sync::SyncVaultNow),
        Box::new(crate::bridge_service::ConnectOtherAgent),
        Box::new(crate::bridge_service::DisconnectAgent),
        Box::new(crate::bridge_service::ToggleBridge),
        Box::new(crate::bridge_service::ShowAgentDetails {
            name: "an-agent".into(),
        }),
        Box::new(crate::computer_service::ConnectComputer),
        Box::new(DisconnectComputer),
        Box::new(AllowThockAgent),
    ];
    for action in actions {
        let name = action.name();
        setup
            .cx
            .update(|window, cx| window.dispatch_action(action, cx));
        setup.cx.run_until_parked();
        let shown = setup
            .cx
            .update(|_, cx| std::mem::take(cx.default_global::<ShownToasts>()).0);
        assert_eq!(shown, ["Runs on home-server"], "{name}");
        assert_eq!(setup.focused(), before, "{name} opened something");
        assert_eq!(setup.cx.opened_url(), None, "{name} opened a browser");
    }
}
