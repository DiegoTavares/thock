//! Keystroke tests of the two modals, between a real owner and a computer that
//! waits.

use super::*;
use crate::computer_link::tests::wait_until;
use crate::computer_service::{MoveVaultTo, ReceiveVault, service_for_project};
use crate::copy_modals::tests::{owner, window};
use crate::editor_sync::tests::{Cable, Copy, empty_folder};
use crate::owner_sync::tests::Home;
use crate::vault_role::{self, VaultRole};
use gpui::{Action, TestAppContext, VisualTestContext};
use project::Project;

struct Setup {
    home: Home,
    cable: Cable,
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

impl Setup {
    /// A window of the owner.
    async fn new(cx: &mut TestAppContext, vim: bool) -> Self {
        let (Home { fs, project, .. }, cable) = owner(cx, vim).await;
        let (workspace, mut cx) = window(cx, &project);
        // The window looks for the vault on the disk, where there is none.
        let home = Home::over(&mut cx, fs, project).await;
        cx.update(|_, cx| {
            let service = service_for_project(&home.project, cx).unwrap();
            handover::attach(&home.project, &service, cx);
        });
        Self {
            home,
            cable,
            workspace,
            cx,
        }
    }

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

    fn move_row(&self, modal: &Entity<MoveVaultToModal>) -> Option<MoveRow> {
        modal.read_with(&self.cx, |modal, cx| modal.row(cx))
    }

    fn receive_row(&self, modal: &Entity<ReceiveVaultModal>) -> Option<ReceiveRow> {
        modal.read_with(&self.cx, |modal, _| modal.row())
    }
}

/// The keychain of a test is the app's, so both computers of these tests share
/// one: neither has Plus.
#[gpui::test]
async fn a_vault_is_received_and_moved_with_the_keyboard(cx: &mut TestAppContext) {
    let mut setup = Setup::new(cx, false).await;
    let before = setup.focused();

    // The computer that waits has a window of its own, on a disk of its own.
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    // `Vault::detect` looks at the disk.
    std::fs::create_dir(root.join(".thock")).unwrap();
    std::fs::write(root.join(".thock/config.toml"), "schema = 1\n").unwrap();
    let root_text = root.to_str().unwrap();
    let fs = empty_folder(&mut setup.cx, root_text).await;
    let project = Project::test(fs.clone(), [root.as_path()], &mut setup.cx).await;
    let (other_workspace, mut other) = window(&mut setup.cx, &project);
    other.dispatch_action(ReceiveVault);
    let receiving = other_workspace
        .read_with(&other, |workspace, cx| {
            workspace.active_modal::<ReceiveVaultModal>(cx)
        })
        .expect("the modal is open");
    other.simulate_keystrokes("ctrl-a backspace");
    other.simulate_input(root_text);
    other.simulate_keystrokes("enter");
    wait_until(&other, "the link is shown", || {
        receiving.read_with(&other, |modal, _| modal.link.is_some())
    })
    .await;
    other.simulate_keystrokes("enter");
    let link = other
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("the link is copied");
    assert!(ComputerInvite::parse(&link).is_ok());

    let modal: Entity<MoveVaultToModal> = setup.open(MoveVaultTo);
    // Nothing is chosen yet.
    setup.cx.simulate_keystrokes("enter enter");
    assert!(modal.read_with(&setup.cx, |modal, _| modal.error.is_some()));
    setup.cx.simulate_keystrokes("home");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::Link));
    setup.cx.simulate_input(&link);
    setup.cx.simulate_keystrokes("enter");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::Move));
    setup.cx.simulate_keystrokes("enter");
    let handover = setup
        .cx
        .read(|cx| handover::for_project(&setup.home.project, cx))
        .unwrap();
    assert!(handover.read_with(&setup.cx, |handover, _| handover.is_moving()));

    let state = root.join(crate::vault_sync::STATE_FILE);
    wait_until(&setup.cx, "the folder is a copy", || {
        fs.read_file_sync(&state).is_ok()
    })
    .await;
    let role = |project: &Entity<Project>, cx: &VisualTestContext| {
        cx.read(|cx| vault_role::vault_role(project, cx))
    };
    wait_until(&setup.cx, "the vault has moved", || {
        matches!(
            role(&setup.home.project, &setup.cx),
            Some(VaultRole::Editor { .. })
        ) && role(&project, &setup.cx) == Some(VaultRole::Owner)
    })
    .await;
    wait_until(&setup.cx, "it says so", || {
        let status = handover.read_with(&setup.cx, |handover, _| handover.status().cloned());
        matches!(status, Some(Status::Moved { .. }))
    })
    .await;
    assert!(setup.modal::<MoveVaultToModal>().is_none());
    assert_eq!(setup.focused(), before);
}

async fn with_a_copy(cx: &mut TestAppContext, vim: bool) -> (Setup, Copy) {
    let mut setup = Setup::new(cx, vim).await;
    let copy = Copy::join(&mut setup.cx, &setup.home, &setup.cable).await;
    (setup, copy)
}

#[gpui::test]
async fn the_move_modals_rows_are_reached_by_keys(cx: &mut TestAppContext) {
    let (mut setup, copy) = with_a_copy(cx, true).await;
    crate::plus::write_credential("tpk_test", &setup.cx.to_async())
        .await
        .unwrap();
    let before = setup.focused();
    let modal: Entity<MoveVaultToModal> = setup.open(MoveVaultTo);
    setup.cx.run_until_parked();
    // In the line, letters are letters.
    setup.cx.simulate_keystrokes("j k");
    let typed = modal.read_with(&setup.cx, |modal, cx| modal.link.read(cx).text(cx));
    assert_eq!(typed, "jk");
    setup.cx.simulate_keystrokes("down");
    let laptop = crate::editor_sync::tests::LAPTOP.to_string();
    assert_eq!(
        setup.move_row(&modal),
        Some(MoveRow::Computer(laptop.clone()))
    );
    // It is that computer or a link.
    setup.cx.simulate_keystrokes("enter");
    let (chosen, typed) = modal.read_with(&setup.cx, |modal, cx| {
        (modal.chosen.clone(), modal.link.read(cx).text(cx))
    });
    assert_eq!((chosen, typed), (Some(laptop), String::new()));
    setup.cx.simulate_keystrokes("j");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::KeepAgent));
    assert!(modal.read_with(&setup.cx, |modal, _| modal.keeps_agent));
    setup.cx.simulate_keystrokes("enter");
    assert!(!modal.read_with(&setup.cx, |modal, _| modal.keeps_agent));
    setup.cx.simulate_keystrokes("j");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::Move));
    setup.cx.simulate_keystrokes("k k home up");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::Move));
    setup.cx.simulate_keystrokes("escape");
    assert!(setup.modal::<MoveVaultToModal>().is_none());
    assert_eq!(setup.focused(), before);
    drop(copy);
}

#[gpui::test]
async fn a_move_that_waits_can_be_given_up_with_the_keyboard(cx: &mut TestAppContext) {
    let (mut setup, copy) = with_a_copy(cx, false).await;
    setup.cable.cut();
    let modal: Entity<MoveVaultToModal> = setup.open(MoveVaultTo);
    setup.cx.simulate_keystrokes("down enter end enter");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::GiveUp));
    // It goes on without the modal, and is shown again.
    setup.cx.simulate_keystrokes("escape");
    let modal: Entity<MoveVaultToModal> = setup.open(MoveVaultTo);
    assert_eq!(setup.move_row(&modal), Some(MoveRow::GiveUp));
    setup.cx.simulate_keystrokes("enter");
    assert_eq!(setup.move_row(&modal), Some(MoveRow::Link));
    let role = setup
        .cx
        .read(|cx| vault_role::vault_role(&setup.home.project, cx));
    assert_eq!(role, Some(VaultRole::Owner));
    drop(copy);
}

#[gpui::test]
async fn the_receive_modals_rows_are_reached_by_keys(cx: &mut TestAppContext) {
    let mut setup = Setup::new(cx, true).await;
    let before = setup.focused();
    let modal: Entity<ReceiveVaultModal> = setup.open(ReceiveVault);
    assert_eq!(setup.receive_row(&modal), Some(ReceiveRow::Folder));
    setup.cx.simulate_keystrokes("down");
    assert_eq!(setup.receive_row(&modal), Some(ReceiveRow::ChooseFolder));
    setup.cx.simulate_keystrokes("j");
    assert_eq!(setup.receive_row(&modal), Some(ReceiveRow::ShowLink));
    setup.cx.simulate_keystrokes("k k");
    assert_eq!(setup.receive_row(&modal), Some(ReceiveRow::Folder));
    // A folder that holds a vault is refused.
    setup.cx.simulate_keystrokes("ctrl-a backspace");
    setup.cx.simulate_input("/vault");
    setup.cx.simulate_keystrokes("enter");
    wait_until(&setup.cx, "it is refused", || {
        modal.read_with(&setup.cx, |modal, _| modal.error.is_some())
    })
    .await;
    setup.cx.simulate_keystrokes("escape");
    assert!(setup.modal::<ReceiveVaultModal>().is_none());
    assert_eq!(setup.focused(), before);
}

#[gpui::test]
async fn a_copy_can_not_be_given_away(cx: &mut TestAppContext) {
    let (setup, copy) = with_a_copy(cx, false).await;
    let mut app = setup.cx.cx;
    let (workspace, mut cx) = window(&mut app, &copy.project);
    assert!(
        cx.read(|cx| service_for_project(&copy.project, cx))
            .is_some()
    );
    cx.dispatch_action(MoveVaultTo);
    let modal = workspace.read_with(&cx, |workspace, cx| {
        workspace.active_modal::<MoveVaultToModal>(cx)
    });
    assert!(modal.is_none());
}

#[test]
fn it_says_what_a_restart_does_to_the_move() {
    for stage in Stage::ALL {
        let goes_on = explanation(Some(stage)).contains("also after a restart");
        assert_eq!(goes_on, stage >= Stage::Offer, "{stage:?}");
    }
}
