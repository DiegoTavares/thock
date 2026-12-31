//! Keystroke tests of the three modals, against a real owner.

use super::*;
use crate::calendar_service::ShownToasts;
use crate::computer_link::tests::wait_until;
use crate::computer_service::tests::switch;
use crate::computer_service::{JoinVault, KeepAsOwnVault, RemoveThisCopy, service_for_project};
use crate::editor_sync::tests::{Cable, Copy, empty_folder, new_invite};
use crate::owner_sync::tests::Home;
use command_palette_hooks::CommandPaletteFilter;
use fs::FakeFs;
use gpui::{Action, KeyBinding as Binding, TestAppContext, VisualTestContext};
use project::Project;
use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
use std::path::Path;
use std::sync::Arc;
use workspace::MultiWorkspace;

const NOTE: &str = "daily/2026-12-30.md";

fn bind_keymap(keymap: &str, cx: &mut App) {
    let bindings: Vec<Binding> = match KeymapFile::load(keymap, cx) {
        KeymapFileLoadResult::Success { key_bindings }
        | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
        KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
    };
    cx.bind_keys(bindings);
}

/// An owner, and a window of the other computer on the folder `/copy`.
struct Setup {
    home: Home,
    cable: Cable,
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

pub(crate) async fn owner(cx: &mut TestAppContext, vim: bool) -> (Home, Cable) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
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
    });
    let home = Home::new(cx, &[(NOTE, "one\n")]).await;
    cx.update(|cx| {
        vault_role::init(cx);
        computer_service::init(cx);
    });
    (home, Cable::new())
}

pub(crate) fn window(
    cx: &mut TestAppContext,
    project: &Entity<Project>,
) -> (Entity<Workspace>, VisualTestContext) {
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    (workspace, cx)
}

/// With an empty folder, to join into.
async fn before_joining(cx: &mut TestAppContext, vim: bool) -> Setup {
    let (home, cable) = owner(cx, vim).await;
    let fs = empty_folder(cx, "/copy").await;
    let project = Project::test(fs.clone(), [Path::new("/copy")], cx).await;
    let (workspace, cx) = window(cx, &project);
    Setup {
        home,
        cable,
        fs,
        project,
        workspace,
        cx,
    }
}

/// With a copy that is in step.
async fn with_a_copy(cx: &mut TestAppContext, vim: bool) -> (Setup, Copy) {
    let (home, cable) = owner(cx, vim).await;
    let copy = Copy::join(cx, &home, &cable).await;
    let (workspace, cx) = window(cx, &copy.project);
    let service = cx.read(|cx| service_for_project(&copy.project, cx));
    assert!(service.is_some());
    let setup = Setup {
        home,
        cable,
        fs: copy.fs.clone(),
        project: copy.project.clone(),
        workspace,
        cx,
    };
    (setup, copy)
}

impl Setup {
    fn modal<M: ModalView>(&self) -> Option<Entity<M>> {
        self.workspace
            .read_with(&self.cx, |workspace, cx| workspace.active_modal::<M>(cx))
    }

    fn open<M: ModalView>(&mut self, action: impl Action) -> Entity<M> {
        self.cx.dispatch_action(action);
        self.modal().expect("the modal is open")
    }

    fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    async fn new_link(&mut self) -> String {
        let mut invite = new_invite(&self.home, &mut self.cx).await;
        self.cable.lead_to(&self.home, &self.cx);
        invite.port = self.cable.port;
        invite.to_link()
    }

    fn shows_what_is_only_here(&self, modal: &Entity<RemoveThisCopyModal>) -> bool {
        modal.read_with(&self.cx, |modal, _| modal.only_here.is_some())
    }
}

fn field(modal: &Entity<JoinVaultModal>, cx: &VisualTestContext) -> Field {
    modal.read_with(cx, |modal, _| FIELDS[modal.selected])
}

#[gpui::test]
async fn a_vault_is_joined_with_the_keyboard(cx: &mut TestAppContext) {
    let mut setup = before_joining(cx, false).await;
    let link = setup.new_link().await;
    let modal: Entity<JoinVaultModal> = setup.open(JoinVault);
    setup.cx.simulate_input("not a link");
    setup.cx.simulate_keystrokes("enter enter");
    assert!(modal.read_with(&setup.cx, |modal, _| modal.error.is_some()));
    assert!(setup.fs.files().is_empty());

    setup.cx.simulate_keystrokes("up");
    assert_eq!(field(&modal, &setup.cx), Field::Link);
    setup.cx.simulate_keystrokes("ctrl-a backspace");
    setup.cx.simulate_input(&link);
    setup.cx.simulate_keystrokes("tab ctrl-a backspace");
    setup.cx.simulate_input("/copy");
    setup.cx.simulate_keystrokes("enter");
    let state = Path::new("/copy").join(crate::vault_sync::STATE_FILE);
    wait_until(&setup.cx, "the folder is a copy", || {
        setup.fs.read_file_sync(&state).is_ok() && setup.modal::<JoinVaultModal>().is_none()
    })
    .await;
    let state = setup.fs.read_file_sync(&state).unwrap();
    assert!(crate::vault_role::is_a_copy(
        std::str::from_utf8(&state).unwrap()
    ));
    // Without being told, the open window begins to keep it in step.
    wait_until(&setup.cx, "the note is here", || {
        setup
            .fs
            .read_file_sync(Path::new("/copy").join(NOTE))
            .is_ok_and(|text| text == b"one\n")
    })
    .await;
    let copy = setup
        .cx
        .read(|cx| editor_sync::for_project(&setup.project, cx));
    assert!(copy.is_some());
}

#[gpui::test]
async fn a_vault_joined_into_another_folder_is_opened(cx: &mut TestAppContext) {
    let mut setup = before_joining(cx, false).await;
    setup
        .fs
        .insert_tree("/copy", serde_json::json!({ "own.md": "mine" }))
        .await;
    let link = setup.new_link().await;
    let modal: Entity<JoinVaultModal> = setup.open(JoinVault);
    setup.cx.simulate_input(&link);
    setup.cx.simulate_keystrokes("tab ctrl-a backspace");
    // This one holds something else.
    setup.cx.simulate_input("/copy");
    setup.cx.simulate_keystrokes("enter");
    wait_until(&setup.cx, "it is refused", || {
        modal.read_with(&setup.cx, |modal, _| modal.error.is_some())
    })
    .await;
    setup.cx.simulate_keystrokes("ctrl-a backspace");
    setup.cx.simulate_input("/elsewhere/vault");
    setup.cx.simulate_keystrokes("enter");
    wait_until(&setup.cx, "the note is here", || {
        setup
            .fs
            .read_file_sync(Path::new("/elsewhere/vault").join(NOTE))
            .is_ok()
    })
    .await;
    let own = setup.fs.read_file_sync("/copy/own.md").unwrap();
    assert_eq!(own, b"mine");
}

#[gpui::test]
async fn the_join_modals_rows_are_reached_by_keys(cx: &mut TestAppContext) {
    let mut setup = before_joining(cx, true).await;
    let before = setup.focused();
    let modal: Entity<JoinVaultModal> = setup.open(JoinVault);
    // In a line, letters are letters.
    setup.cx.simulate_keystrokes("j k");
    let typed = modal.read_with(&setup.cx, |modal, cx| modal.link.read(cx).text(cx));
    assert_eq!(typed, "jk");
    setup.cx.simulate_keystrokes("down down");
    assert_eq!(field(&modal, &setup.cx), Field::ChooseFolder);
    setup.cx.simulate_keystrokes("j");
    assert_eq!(field(&modal, &setup.cx), Field::Join);
    setup.cx.simulate_keystrokes("k");
    assert_eq!(field(&modal, &setup.cx), Field::ChooseFolder);
    setup.cx.simulate_keystrokes("end");
    assert_eq!(field(&modal, &setup.cx), Field::Join);
    setup.cx.simulate_keystrokes("home");
    setup.cx.simulate_keystrokes("shift-tab");
    assert_eq!(field(&modal, &setup.cx), Field::Join);
    setup.cx.simulate_keystrokes("escape");
    assert!(setup.modal::<JoinVaultModal>().is_none());
    assert_eq!(setup.focused(), before);
}

#[gpui::test]
async fn a_copy_is_removed_with_the_keyboard(cx: &mut TestAppContext) {
    let (mut setup, copy) = with_a_copy(cx, false).await;
    let before = setup.focused();
    let modal: Entity<RemoveThisCopyModal> = setup.open(RemoveThisCopy);
    wait_until(&setup.cx, "it has looked", || {
        setup.shows_what_is_only_here(&modal)
    })
    .await;
    // The first button keeps it, and so does escape.
    setup.cx.simulate_keystrokes("enter");
    assert!(setup.modal::<RemoveThisCopyModal>().is_none());
    assert_eq!(setup.focused(), before);
    setup.cx.dispatch_action(RemoveThisCopy);
    setup.cx.simulate_keystrokes("down escape");
    assert!(setup.modal::<RemoveThisCopyModal>().is_none());
    assert!(copy.text(NOTE).is_some());

    setup.cable.cut();
    wait_until(&setup.cx, "it is noticed", || {
        !copy.status(&setup.cx).is_connected
    })
    .await;
    copy.write(NOTE, "only here\n").await;
    let modal: Entity<RemoveThisCopyModal> = setup.open(RemoveThisCopy);
    // Nothing is agreed to before it is shown.
    setup.cx.simulate_keystrokes("down");
    wait_until(&setup.cx, "it has looked", || {
        setup.shows_what_is_only_here(&modal)
    })
    .await;
    let named = modal.read_with(&setup.cx, |modal, _| modal.only_here.clone());
    assert_eq!(named, Some(vec![NOTE.to_string()]));
    setup.cx.simulate_keystrokes("enter");
    wait_until(&setup.cx, "it is gone", || setup.fs.files().is_empty()).await;
    assert_eq!(setup.home.text(NOTE).await.as_deref(), Some("one\n"));
    wait_until(&setup.cx, "it says so", || {
        setup.cx.read(|cx| {
            let toasts = cx.try_global::<ShownToasts>();
            toasts.is_some_and(|toasts| {
                let mut toasts = toasts.0.iter();
                toasts.any(|toast| toast.contains("disconnect this computer there too"))
            })
        })
    })
    .await;
}

/// Who is asked to lose files can see each of them, and gets to both buttons.
async fn the_list_and_the_buttons_are_reached(cx: &mut TestAppContext, vim: bool, keys: [&str; 6]) {
    let [up, down, left, right, first, last] = keys;
    let (mut setup, copy) = with_a_copy(cx, vim).await;
    setup.cable.cut();
    wait_until(&setup.cx, "it is noticed", || {
        !copy.status(&setup.cx).is_connected
    })
    .await;
    for number in 0..40 {
        copy.write(&format!("new/{number:02}.md"), "only here\n")
            .await;
    }
    let modal: Entity<RemoveThisCopyModal> = setup.open(RemoveThisCopy);
    wait_until(&setup.cx, "it has looked", || {
        setup.shows_what_is_only_here(&modal)
    })
    .await;
    setup.cx.run_until_parked();
    let selected = |setup: &Setup| modal.read_with(&setup.cx, |modal, _| modal.selected);
    let scrolled = |setup: &mut Setup| {
        setup.cx.run_until_parked();
        modal.read_with(&setup.cx, |modal, _| -modal.list_scroll.offset().y)
    };
    assert_eq!(selected(&setup), Place::No);
    assert_eq!(scrolled(&mut setup), px(0.));
    setup.cx.simulate_keystrokes(up);
    assert_eq!(selected(&setup), Place::File(39));
    assert!(scrolled(&mut setup) > px(0.));
    // Nothing is agreed to on a line of the list.
    setup.cx.simulate_keystrokes("enter");
    assert!(setup.modal::<RemoveThisCopyModal>().is_some());
    setup.cx.simulate_keystrokes(first);
    assert_eq!(selected(&setup), Place::File(0));
    assert_eq!(scrolled(&mut setup), px(0.));
    setup.cx.simulate_keystrokes(down);
    assert_eq!(selected(&setup), Place::File(1));
    setup.cx.simulate_keystrokes(last);
    assert_eq!(selected(&setup), Place::Yes);
    setup.cx.simulate_keystrokes(left);
    assert_eq!(selected(&setup), Place::No);
    setup.cx.simulate_keystrokes(right);
    assert_eq!(selected(&setup), Place::Yes);
    setup.cx.simulate_keystrokes("escape");
    assert!(copy.text("new/00.md").is_some());

    let modal: Entity<KeepAsOwnVaultModal> = setup.open(KeepAsOwnVault);
    for (key, is_yes) in [
        (right, true),
        (left, false),
        (down, true),
        (up, false),
        (last, true),
        (first, false),
    ] {
        setup.cx.simulate_keystrokes(key);
        let selected = modal.read_with(&setup.cx, |modal, _| modal.is_yes_selected);
        assert_eq!(selected, is_yes, "{key}");
    }
}

#[gpui::test]
async fn both_questions_are_answered_with_arrows(cx: &mut TestAppContext) {
    let keys = ["up", "down", "left", "right", "home", "end"];
    the_list_and_the_buttons_are_reached(cx, false, keys).await;
}

#[gpui::test]
async fn both_questions_are_answered_with_vim_keys(cx: &mut TestAppContext) {
    let keys = ["k", "j", "h", "l", "g g", "shift-g"];
    the_list_and_the_buttons_are_reached(cx, true, keys).await;
}

/// The person may still find them on the owner's disk.
#[gpui::test]
async fn files_that_never_arrived_are_named(cx: &mut TestAppContext) {
    let (mut setup, copy) = with_a_copy(cx, false).await;
    let buffer = copy
        .project
        .update(&mut setup.cx, |project, cx| {
            project.open_local_buffer(Path::new("/copy").join(NOTE), cx)
        })
        .await
        .unwrap();
    buffer.update(&mut setup.cx, |buffer, cx| {
        buffer.edit([(0..0, "unsaved ")], None, cx)
    });
    let home = setup.home.fs.clone();
    crate::owner_sync::tests::write(&home, NOTE, "one\ntwo\n").await;
    wait_until(&setup.cx, "the owner's note waits", || {
        setup.cx.read(|cx| copy.editor.read(cx).never_arrived()) == [NOTE]
    })
    .await;
    let modal: Entity<KeepAsOwnVaultModal> = setup.open(KeepAsOwnVault);
    let said = modal.read_with(&setup.cx, |modal, _| modal.paragraphs().join(" "));
    assert!(
        said.contains("1 file of home-server never arrived"),
        "{said}"
    );
    assert!(said.contains(NOTE), "{said}");
}

#[gpui::test]
async fn a_copy_is_kept_as_its_own_vault_with_the_keyboard(cx: &mut TestAppContext) {
    let (mut setup, _copy) = with_a_copy(cx, true).await;
    let before = setup.focused();
    let modal: Entity<KeepAsOwnVaultModal> = setup.open(KeepAsOwnVault);
    let said = modal
        .read_with(&setup.cx, |modal, _| modal.paragraphs())
        .join(" ");
    for gone in [
        "history",
        "sign-ins",
        "phone",
        "allowance",
        "invite",
        "backup",
    ] {
        assert!(said.contains(gone), "{gone}");
    }
    setup.cx.simulate_keystrokes("escape");
    assert!(setup.modal::<KeepAsOwnVaultModal>().is_none());
    assert_eq!(setup.focused(), before);

    let role = |setup: &Setup| {
        setup
            .cx
            .read(|cx| vault_role::vault_role(&setup.project, cx))
    };
    setup.cx.dispatch_action(KeepAsOwnVault);
    setup.cx.simulate_keystrokes("j k enter");
    assert_eq!(role(&setup), Some(crate::vault_role::tests::editor()));
    setup.cx.dispatch_action(KeepAsOwnVault);
    setup.cx.simulate_keystrokes("j enter");
    wait_until(&setup.cx, "it follows nobody", || {
        role(&setup) == Some(vault_role::VaultRole::Solo)
    })
    .await;
}

#[gpui::test]
async fn a_vault_that_is_no_copy_can_not_be_removed_or_kept(cx: &mut TestAppContext) {
    let mut setup = before_joining(cx, false).await;
    setup.cx.dispatch_action(RemoveThisCopy);
    setup.cx.dispatch_action(KeepAsOwnVault);
    assert!(setup.modal::<RemoveThisCopyModal>().is_none());
    assert!(setup.modal::<KeepAsOwnVaultModal>().is_none());
}

#[gpui::test]
async fn switched_off_none_of_them_shows(cx: &mut TestAppContext) {
    let (mut setup, _copy) = with_a_copy(cx, false).await;
    let actions: [&dyn Action; 3] = [&JoinVault, &RemoveThisCopy, &KeepAsOwnVault];
    let is_hidden = |setup: &mut Setup| {
        setup.cx.update(|_, cx| {
            actions.map(|action| CommandPaletteFilter::global_mut(cx).is_hidden(action))
        })
    };
    assert_eq!(is_hidden(&mut setup), [false; 3]);
    setup.cx.update(|_, cx| switch(false, cx));
    setup.cx.run_until_parked();
    assert_eq!(is_hidden(&mut setup), [true; 3]);
    setup.cx.dispatch_action(JoinVault);
    setup.cx.dispatch_action(RemoveThisCopy);
    setup.cx.dispatch_action(KeepAsOwnVault);
    assert!(setup.modal::<JoinVaultModal>().is_none());
    assert!(setup.modal::<RemoveThisCopyModal>().is_none());
    assert!(setup.modal::<KeepAsOwnVaultModal>().is_none());
}
