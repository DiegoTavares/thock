//! The modals of `thock::ConnectComputer` and `thock::AddOwnerAddress` (spec
//! `thock/specs/v65-vault-owner.md` §9.2). Connecting mirrors
//! `connect_phone.rs`, but shows a link to paste and never a picture to scan:
//! the other computer has a clipboard and rarely a camera.

use editor::Editor;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity,
};
use settings::Settings as _;
use ui::prelude::*;
use ui::{Checkbox, Headline, HeadlineSize, Icon, IconName, IconSize, KeyBinding, Label, ListItem};
use util::ResultExt as _;
use workspace::ModalView;

use crate::calendar_service::ManualSyncFinished;
use crate::computer_service::ComputerService;

/// What can be done in the modal, in the order of its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    CopyLink,
    NewLink,
    /// Only with Thock Plus connected: whether the computer that uses the link
    /// may use the Thock Agent (V65 §7.8).
    AllowAgent,
}

pub struct ConnectComputerModal {
    service: WeakEntity<ComputerService>,
    focus_handle: FocusHandle,
    link: Option<SharedString>,
    error: Option<SharedString>,
    is_expired: bool,
    is_copied: bool,
    selected: usize,
    has_plus: bool,
    may_use_agent: bool,
    /// The computers listed before the link was shown; a new name means that it
    /// was used.
    names_before: Vec<String>,
    linking: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<DismissEvent> for ConnectComputerModal {}
impl ModalView for ConnectComputerModal {}

impl Focusable for ConnectComputerModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ConnectComputerModal {
    pub fn new(
        service: WeakEntity<ComputerService>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = match service.upgrade() {
            Some(service) => cx.observe(&service, Self::service_changed),
            None => Subscription::new(|| {}),
        };
        let mut this = Self {
            service,
            focus_handle: cx.focus_handle(),
            link: None,
            error: None,
            is_expired: false,
            is_copied: false,
            selected: 0,
            has_plus: false,
            may_use_agent: false,
            names_before: Vec::new(),
            linking: None,
            _subscription: subscription,
        };
        this.make_link(cx);
        cx.spawn(async move |this, cx| {
            let has_plus = crate::plus::read_credential(cx).await?.is_some();
            this.update(cx, |this, cx| {
                this.has_plus = has_plus;
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        this
    }

    fn rows(&self) -> &'static [Row] {
        if self.has_plus {
            &[Row::CopyLink, Row::NewLink, Row::AllowAgent]
        } else {
            &[Row::CopyLink, Row::NewLink]
        }
    }

    /// The choice belongs to the link, and a new one starts without it.
    fn tell_link_of_agent(&self, cx: &mut Context<Self>) {
        let may_use_agent = self.may_use_agent;
        self.service
            .update(cx, |service, _| {
                service.set_link_may_use_agent(may_use_agent)
            })
            .log_err();
    }

    fn make_link(&mut self, cx: &mut Context<Self>) {
        self.link = None;
        self.error = None;
        self.is_expired = false;
        self.is_copied = false;
        cx.notify();
        let Some(service) = self.service.upgrade() else {
            return;
        };
        let invite = service.update(cx, |service, cx| service.begin_link(cx));
        self.linking = Some(cx.spawn(async move |this, cx| {
            let invite = invite.await;
            this.update(cx, |this, cx| {
                this.linking = None;
                match invite {
                    Ok(invite) => {
                        this.tell_link_of_agent(cx);
                        // The list may only have been read for this link.
                        if let Some(service) = this.service.upgrade() {
                            this.names_before = computer_names(&service, cx);
                        }
                        this.link = Some(invite.to_link().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("Couldn't make a link: {error:#}.").into())
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn service_changed(&mut self, service: Entity<ComputerService>, cx: &mut Context<Self>) {
        if self.link.is_none() {
            return;
        }
        let new_name = computer_names(&service, cx)
            .into_iter()
            .find(|name| !self.names_before.contains(name));
        if let Some(name) = new_name {
            // Said once, however often the list changes before this closes.
            self.link = None;
            service.update(cx, |_, cx| {
                cx.emit(ManualSyncFinished {
                    message: format!("{name} is connected to this vault").into(),
                    icon: IconName::Check,
                })
            });
            cx.emit(DismissEvent);
        } else if !service.read(cx).has_waiting_link() {
            self.link = None;
            self.is_expired = true;
            cx.notify();
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.rows().get(self.selected) {
            self.activate(*row, cx);
        }
    }

    fn activate(&mut self, row: Row, cx: &mut Context<Self>) {
        match row {
            Row::CopyLink => {
                if let Some(link) = &self.link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.to_string()));
                    self.is_copied = true;
                    cx.notify();
                }
            }
            Row::NewLink => {
                if self.linking.is_none() {
                    self.make_link(cx);
                }
            }
            Row::AllowAgent => {
                self.may_use_agent = !self.may_use_agent;
                self.tell_link_of_agent(cx);
                cx.notify();
            }
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select((self.selected + 1) % self.rows().len(), cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(
            (self.selected + self.rows().len() - 1) % self.rows().len(),
            cx,
        );
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select(0, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.rows().len() - 1, cx);
    }
}

fn computer_names(service: &Entity<ComputerService>, cx: &App) -> Vec<String> {
    service
        .read(cx)
        .computers()
        .into_iter()
        .map(|computer| computer.name)
        .collect()
}

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

impl Render for ConnectComputerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let monospace = theme_settings::ThemeSettings::get_global(cx)
            .buffer_font
            .family
            .clone();
        let has_link = self.link.is_some();
        v_flex()
            .key_context("ThockConnectComputerModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .elevation_2(cx)
            .w(rems(36.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .gap_1p5()
                    .child(Icon::new(IconName::Screen).size(IconSize::XSmall))
                    .child(Headline::new("Connect a computer").size(HeadlineSize::XSmall)),
            )
            .child(div().px_3().pb_2().child(muted(
                "Copy this link and paste it into Thock on your other computer. That computer \
                 then keeps a full copy of this vault that you can edit there, and the two talk \
                 to each other directly.",
            )))
            .child(
                div()
                    .px_3()
                    .py_3()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .map(|this| match (&self.link, &self.error) {
                        (Some(link), _) => this.child(
                            div()
                                .id("thock-computer-link")
                                .font_family(monospace)
                                .text_sm()
                                .child(link.clone()),
                        ),
                        (None, Some(error)) => this.child(
                            Label::new(error.clone())
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        ),
                        (None, None) if self.is_expired => {
                            this.child(muted("This link no longer works. Make a new one."))
                        }
                        (None, None) => this.child(muted("Making a link…")),
                    }),
            )
            .child(
                v_flex()
                    .p_1()
                    .children(self.rows().iter().enumerate().map(|(index, row)| {
                        let row = *row;
                        let (text, is_enabled) = match row {
                            Row::CopyLink if self.is_copied => ("Copied", has_link),
                            Row::CopyLink => ("Copy the link", has_link),
                            Row::NewLink => ("Make a new link", true),
                            Row::AllowAgent => (
                                "This computer may use the Thock Agent on your Plus allowance",
                                true,
                            ),
                        };
                        ListItem::new(("thock-connect-computer-row", index))
                            .inset(true)
                            .toggle_state(index == self.selected)
                            .when(row == Row::AllowAgent, |this| {
                                // The whole row toggles it.
                                this.start_slot(Checkbox::new(
                                    "thock-connect-computer-agent",
                                    self.may_use_agent.into(),
                                ))
                            })
                            .child(
                                Label::new(text)
                                    .size(LabelSize::Small)
                                    .color(if is_enabled {
                                        Color::Default
                                    } else {
                                        Color::Disabled
                                    }),
                            )
                            .when(index == self.selected, |this| {
                                this.end_slot(KeyBinding::for_action_in(
                                    &menu::Confirm,
                                    &self.focus_handle,
                                    cx,
                                ))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select(index, cx);
                                this.activate(row, cx);
                            }))
                    })),
            )
            .when(has_link, |this| {
                this.child(div().px_3().pb_2().child(muted(
                    "The link works once, for 10 minutes, also after you close this with escape. \
                     Whoever has it can read and change this vault, so only paste it into your \
                     own computer.",
                )))
            })
    }
}

/// `thock::AddOwnerAddress`: one line to type a name or address in.
pub struct AddOwnerAddressModal {
    service: WeakEntity<ComputerService>,
    editor: Entity<Editor>,
    error: Option<SharedString>,
    adding: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for AddOwnerAddressModal {}
impl ModalView for AddOwnerAddressModal {}

impl Focusable for AddOwnerAddressModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl AddOwnerAddressModal {
    pub fn new(
        service: WeakEntity<ComputerService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("home-server.example or 192.0.2.10", window, cx);
            editor
        });
        Self {
            service,
            editor,
            error: None,
            adding: None,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return;
        }
        let address = self.editor.read(cx).text(cx);
        let Ok(added) = self
            .service
            .update(cx, |service, cx| service.add_owner_address(&address, cx))
        else {
            cx.emit(DismissEvent);
            return;
        };
        self.adding = Some(cx.spawn(async move |this, cx| {
            let added = added.await;
            this.update(cx, |this, cx| {
                this.adding = None;
                match added {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }
}

impl Render for AddOwnerAddressModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ThockAddOwnerAddressModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(32.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .gap_1p5()
                    .child(Icon::new(IconName::Screen).size(IconSize::XSmall))
                    .child(Headline::new("Add an address").size(HeadlineSize::XSmall)),
            )
            .child(div().px_3().pb_2().child(muted(
                "Another name or address where this vault's owner can be reached, for example on \
                 a private network you use away from home. The known ones are still tried.",
            )))
            .child(
                div()
                    .py_2()
                    .px_3()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(self.editor.clone()),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_3()
                        .py_1()
                        .child(Label::new(error).size(LabelSize::Small).color(Color::Error)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_link::{ComputerInvite, pair_with_owner};
    use crate::computer_service::tests::{MemoryKeychain, Record, switch, wait_until};
    use crate::computer_service::{AddOwnerAddress, ConnectComputer, ListenerState};
    use command_palette_hooks::CommandPaletteFilter;
    use fs::FakeFs;
    use gpui::{Action, KeyBinding, TestAppContext, VisualTestContext};
    use project::Project;
    use serde_json::json;
    use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use workspace::{MultiWorkspace, Workspace};
    use zed_credentials_provider::ZedCredentialsProvider;

    struct Setup {
        workspace: Entity<Workspace>,
        service: Entity<ComputerService>,
        cx: VisualTestContext,
    }

    fn bind_keymap(keymap: &str, cx: &mut App) {
        let bindings: Vec<KeyBinding> = match KeymapFile::load(keymap, cx) {
            KeymapFileLoadResult::Success { key_bindings }
            | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
            KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
        };
        cx.bind_keys(bindings);
    }

    /// A vault in a workspace, with the shipped keymaps. Its listener is on a
    /// loopback port that the system picks.
    async fn setup(cx: &mut TestAppContext, vim: bool) -> Setup {
        let setup = setup_opening(cx, vim, "").await;
        setup.cx.run_until_parked();
        setup
    }

    /// The same with `listed` in its list of computers, which is not read yet.
    async fn setup_opening(cx: &mut TestAppContext, vim: bool, listed: &str) -> Setup {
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
                include_str!("../../../assets/keymaps/default-linux.json"),
                cx,
            );
            if vim {
                bind_keymap(include_str!("../../../assets/keymaps/vim.json"), cx);
            }
            crate::computer_service::init(cx);
        });
        cx.update(|cx| switch(true, cx));
        let fs = FakeFs::new(cx.executor());
        let computers = format!("port = 0\nbind = \"127.0.0.1\"\n{listed}");
        fs.insert_tree(
            "/vault",
            json!({ ".thock": { "sync": { "computers.toml": computers } } }),
        )
        .await;
        let project = Project::test(fs, [Path::new("/vault")], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let service =
            cx.update(|cx| ComputerService::attach_for_test(Path::new("/vault"), &project, cx));
        service.update(cx, |service, _| {
            service.set_owner_side(Some(Arc::new(Record::new())))
        });
        let cx = VisualTestContext::from_window(window.into(), cx);
        Setup {
            workspace,
            service,
            cx,
        }
    }

    impl Setup {
        fn modal<M: ModalView>(&mut self) -> Option<Entity<M>> {
            self.workspace
                .read_with(&self.cx, |workspace, cx| workspace.active_modal::<M>(cx))
        }

        async fn open(&mut self) -> Entity<ConnectComputerModal> {
            self.cx.dispatch_action(ConnectComputer);
            let modal = self.modal().expect("the modal is open");
            self.wait_for_link(&modal).await;
            modal
        }

        async fn wait_for_link(&self, modal: &Entity<ConnectComputerModal>) {
            wait_until(&self.cx, "the link is shown", || {
                modal.read_with(&self.cx, |modal, _| modal.link.is_some())
            })
            .await;
        }

        fn selected(&self, modal: &Entity<ConnectComputerModal>) -> Row {
            modal.read_with(&self.cx, |modal, _| modal.rows()[modal.selected])
        }

        fn link(&self, modal: &Entity<ConnectComputerModal>) -> Option<String> {
            modal.read_with(&self.cx, |modal, _| {
                modal.link.as_ref().map(|l| l.to_string())
            })
        }

        fn copied(&self) -> Option<String> {
            self.cx.read_from_clipboard().and_then(|item| item.text())
        }
    }

    #[gpui::test]
    async fn arrows_move_and_enter_copies_or_makes_a_link(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let modal = setup.open().await;
        assert_eq!(setup.selected(&modal), Row::CopyLink);
        setup.cx.simulate_keystrokes("enter");
        let first = setup.link(&modal).unwrap();
        assert_eq!(setup.copied().as_deref(), Some(first.as_str()));
        ComputerInvite::parse(&first).unwrap();

        setup.cx.simulate_keystrokes("down");
        assert_eq!(setup.selected(&modal), Row::NewLink);
        setup.cx.simulate_keystrokes("down");
        assert_eq!(setup.selected(&modal), Row::CopyLink);
        setup.cx.simulate_keystrokes("up");
        assert_eq!(setup.selected(&modal), Row::NewLink);
        setup.cx.simulate_keystrokes("home");
        assert_eq!(setup.selected(&modal), Row::CopyLink);
        setup.cx.simulate_keystrokes("end enter");
        setup.wait_for_link(&modal).await;
        let second = setup.link(&modal).unwrap();
        assert_ne!(first, second);
        // The first is no longer good.
        let invite = ComputerInvite::parse(&first).unwrap();
        pair_with_owner(&invite, "work-laptop", &setup.cx.executor())
            .await
            .unwrap_err();
    }

    #[gpui::test]
    async fn vim_motions_move(cx: &mut TestAppContext) {
        let mut setup = setup(cx, true).await;
        let modal = setup.open().await;
        setup.cx.simulate_keystrokes("j");
        assert_eq!(setup.selected(&modal), Row::NewLink);
        setup.cx.simulate_keystrokes("k");
        assert_eq!(setup.selected(&modal), Row::CopyLink);
    }

    /// The checkbox is the last row, and its choice goes with the link that is
    /// shown.
    async fn allowing_the_agent(cx: &mut TestAppContext, vim: bool, next: &str, last: &str) {
        let mut setup = setup(cx, vim).await;
        let server = crate::agent_credential::tests::serve(cx).await;
        let modal = setup.open().await;
        setup.cx.run_until_parked();
        let is_ticked = |setup: &Setup| modal.read_with(&setup.cx, |modal, _| modal.may_use_agent);
        assert!(!is_ticked(&setup));
        setup.cx.simulate_keystrokes(&format!("{next} {next}"));
        assert_eq!(setup.selected(&modal), Row::AllowAgent);
        setup.cx.simulate_keystrokes(next);
        assert_eq!(setup.selected(&modal), Row::CopyLink);
        setup.cx.simulate_keystrokes(last);
        assert_eq!(setup.selected(&modal), Row::AllowAgent);
        setup.cx.simulate_keystrokes("enter");
        assert!(is_ticked(&setup));
        setup.cx.simulate_keystrokes("enter");
        assert!(!is_ticked(&setup));
        setup.cx.simulate_keystrokes("enter");

        // A new link keeps the choice.
        let before = setup.link(&modal).unwrap();
        setup.cx.simulate_keystrokes("up enter");
        wait_until(&setup.cx, "another link is shown", || {
            setup.link(&modal).is_some_and(|link| link != before)
        })
        .await;
        assert!(is_ticked(&setup));
        let invite = ComputerInvite::parse(&setup.link(&modal).unwrap()).unwrap();
        pair_with_owner(&invite, "work-laptop", &setup.cx.executor())
            .await
            .unwrap();
        wait_until(&setup.cx, "one is made for it", || {
            server.lock().unwrap().agents.names() == ["work-laptop"]
        })
        .await;
        let computers = setup
            .service
            .read_with(&setup.cx, |service, _| service.computers());
        assert!(computers[0].agent.is_allowed());
    }

    #[gpui::test]
    async fn the_checkbox_is_reached_and_ticked_by_keys(cx: &mut TestAppContext) {
        allowing_the_agent(cx, false, "down", "end").await;
    }

    #[gpui::test]
    async fn vim_motions_reach_the_checkbox(cx: &mut TestAppContext) {
        allowing_the_agent(cx, true, "j", "k").await;
    }

    #[gpui::test]
    async fn without_thock_plus_there_is_no_checkbox(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let modal = setup.open().await;
        setup.cx.run_until_parked();
        let rows = modal.read_with(&setup.cx, |modal, _| modal.rows());
        assert_eq!(rows, [Row::CopyLink, Row::NewLink]);
    }

    #[gpui::test]
    async fn escape_gives_the_focus_back_and_leaves_the_link_good(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let focused = |setup: &mut Setup| setup.cx.update(|window, cx| window.focused(cx));
        let before = focused(&mut setup);
        assert!(before.is_some());
        let modal = setup.open().await;
        assert_ne!(focused(&mut setup), before);
        let link = setup.link(&modal).unwrap();
        setup.cx.simulate_keystrokes("escape");
        assert!(setup.modal::<ConnectComputerModal>().is_none());
        assert_eq!(focused(&mut setup), before);

        let invite = ComputerInvite::parse(&link).unwrap();
        pair_with_owner(&invite, "work-laptop", &setup.cx.executor())
            .await
            .unwrap();
    }

    #[gpui::test]
    async fn the_modal_closes_when_the_link_is_used(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let modal = setup.open().await;
        let said = Arc::new(Mutex::new(Vec::new()));
        let service = setup.service.clone();
        let _subscription = setup.cx.update(|_, cx| {
            let said = said.clone();
            cx.subscribe(&service, move |_, event: &ManualSyncFinished, _| {
                said.lock().unwrap().push(event.message.to_string());
            })
        });
        let invite = ComputerInvite::parse(&setup.link(&modal).unwrap()).unwrap();
        pair_with_owner(&invite, "work-laptop", &setup.cx.executor())
            .await
            .unwrap();
        let workspace = setup.workspace.clone();
        wait_until(&setup.cx, "the modal closes", || {
            workspace.read_with(&setup.cx, |workspace, cx| {
                workspace.active_modal::<ConnectComputerModal>(cx).is_none()
            })
        })
        .await;
        assert_eq!(
            *said.lock().unwrap(),
            ["work-laptop is connected to this vault"]
        );
    }

    #[gpui::test]
    async fn computers_listed_before_are_not_taken_for_new_ones(cx: &mut TestAppContext) {
        let listed = "[[computer]]\nname = \"old-laptop\"\nsecret_sha256 = \"aa\"\n";
        let mut setup = setup_opening(cx, false, listed).await;
        let names = |setup: &Setup| {
            let service = &setup.service;
            service.read_with(&setup.cx, |service, _| service.computers().len())
        };
        assert_eq!(names(&setup), 0, "the list is not read yet");
        let modal = setup.open().await;
        assert_eq!(names(&setup), 1);
        setup.service.update(&mut setup.cx, |_, cx| cx.notify());
        setup.cx.run_until_parked();
        assert!(setup.modal::<ConnectComputerModal>().is_some());
        assert!(setup.link(&modal).is_some());
    }

    #[gpui::test]
    async fn an_old_link_is_taken_away(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let modal = setup.open().await;
        setup
            .cx
            .executor()
            .advance_clock(Duration::from_secs(10 * 60 + 1));
        wait_until(&setup.cx, "the link is taken away", || {
            modal.read_with(&setup.cx, |modal, _| {
                modal.link.is_none() && modal.is_expired
            })
        })
        .await;
    }

    #[gpui::test]
    async fn an_address_is_typed_and_added(cx: &mut TestAppContext) {
        let mut setup = setup(cx, true).await;
        setup.cx.dispatch_action(AddOwnerAddress);
        let modal = setup.modal::<AddOwnerAddressModal>().unwrap();
        setup.cx.simulate_input("two words");
        setup.cx.simulate_keystrokes("enter");
        assert!(modal.read_with(&setup.cx, |modal, _| modal.error.is_some()));
        modal.update_in(&mut setup.cx, |modal, window, cx| {
            modal
                .editor
                .update(cx, |editor, cx| editor.clear(window, cx))
        });
        setup.cx.simulate_input("vpn.example");
        setup.cx.simulate_keystrokes("enter");
        assert!(setup.modal::<AddOwnerAddressModal>().is_none());

        let modal = setup.open().await;
        let invite = ComputerInvite::parse(&setup.link(&modal).unwrap()).unwrap();
        assert_eq!(invite.addresses, ["vpn.example", "127.0.0.1"]);

        setup.cx.simulate_keystrokes("escape");
        setup.cx.dispatch_action(AddOwnerAddress);
        setup.cx.simulate_keystrokes("escape");
        assert!(setup.modal::<AddOwnerAddressModal>().is_none());
    }

    #[gpui::test]
    async fn switched_off_nothing_shows_and_nothing_listens(cx: &mut TestAppContext) {
        let mut setup = setup(cx, false).await;
        let actions: [&dyn Action; 2] = [&ConnectComputer, &AddOwnerAddress];
        let is_hidden = |setup: &mut Setup| {
            setup.cx.update(|_, cx| {
                actions.map(|action| CommandPaletteFilter::global_mut(cx).is_hidden(action))
            })
        };
        assert_eq!(is_hidden(&mut setup), [false, false]);
        setup.cx.update(|_, cx| switch(false, cx));
        setup.cx.run_until_parked();
        assert_eq!(is_hidden(&mut setup), [true, true]);

        setup.cx.dispatch_action(ConnectComputer);
        setup.cx.dispatch_action(AddOwnerAddress);
        assert!(setup.modal::<ConnectComputerModal>().is_none());
        assert!(setup.modal::<AddOwnerAddressModal>().is_none());
        assert_eq!(
            setup
                .service
                .read_with(&setup.cx, |service, _| service.listener_state().clone()),
            ListenerState::Closed
        );
    }

    #[gpui::test]
    fn it_is_on_by_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            assert!(crate::computer_service::is_switched_on(cx));
        });
    }
}
