//! The modals of `thock::ReceiveVault` and `thock::MoveVaultTo` (spec
//! `thock/specs/v65-vault-owner.md` §11.1).

use editor::{Editor, EditorEvent};
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, SharedString, Subscription, Task, TaskExt as _, WeakEntity,
};
use settings::Settings as _;
use std::path::PathBuf;
use ui::prelude::*;
use ui::{Checkbox, Icon, IconName, IconSize, KeyBinding, Label, ListItem};
use util::ResultExt as _;
use workspace::{ModalView, OpenMode, Workspace};

use crate::bridge_service::desk_name;
use crate::computer_link::ComputerInvite;
use crate::computer_pickers::say;
use crate::computer_service::{self, ComputerService};
use crate::copy_modals::{failure, muted, title, typed_folder};
use crate::editor_sync::{self, Joined};
use crate::handover::{self, Handover, Stage, Status, Target};
use crate::plus;

// --- receiving ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiveRow {
    Folder,
    ChooseFolder,
    ShowLink,
    CopyLink,
}

/// `thock::ReceiveVault`: asks for an empty folder, then shows the link that the
/// vault's owner needs. It waits for as long as it is open.
pub struct ReceiveVaultModal {
    workspace: WeakEntity<Workspace>,
    own_name: String,
    folder: Entity<Editor>,
    /// Has the focus while the cursor is on a row that isn't typed in.
    focus_handle: FocusHandle,
    selected: usize,
    link: Option<SharedString>,
    is_copied: bool,
    error: Option<SharedString>,
    waiting: Option<Task<()>>,
    choosing: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for ReceiveVaultModal {}
impl ModalView for ReceiveVaultModal {}

impl Focusable for ReceiveVaultModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.row() {
            Some(ReceiveRow::Folder) => self.folder.focus_handle(cx),
            _ => self.focus_handle.clone(),
        }
    }
}

/// `thock::ReceiveVault`.
pub(crate) fn receive_vault(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let own_name = computer_service::service_for_project(workspace.project(), cx)
        .map(|service| service.read(cx).name().to_string())
        .unwrap_or_else(desk_name);
    let this = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        let folder = crate::vault::default_vault_path();
        ReceiveVaultModal::new(this, own_name, folder, window, cx)
    });
}

impl ReceiveVaultModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        own_name: String,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let folder = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("An empty folder", window, cx);
            editor.set_text(folder.to_string_lossy().into_owned(), window, cx);
            editor
        });
        Self {
            workspace,
            own_name,
            folder,
            focus_handle: cx.focus_handle(),
            selected: 0,
            link: None,
            is_copied: false,
            error: None,
            waiting: None,
            choosing: None,
        }
    }

    fn rows(&self) -> &'static [ReceiveRow] {
        if self.link.is_some() {
            &[ReceiveRow::CopyLink]
        } else {
            &[
                ReceiveRow::Folder,
                ReceiveRow::ChooseFolder,
                ReceiveRow::ShowLink,
            ]
        }
    }

    fn row(&self) -> Option<ReceiveRow> {
        self.rows().get(self.selected).copied()
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.select((self.selected + 1) % self.rows().len(), window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.rows().len();
        self.select((self.selected + count - 1) % count, window, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select(0, window, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.rows().len() - 1, window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.row() {
            Some(ReceiveRow::ChooseFolder) => self.choose_folder(window, cx),
            Some(ReceiveRow::Folder | ReceiveRow::ShowLink) => self.wait(window, cx),
            Some(ReceiveRow::CopyLink) => {
                if let Some(link) = &self.link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.to_string()));
                    self.is_copied = true;
                    cx.notify();
                }
            }
            None => {}
        }
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        self.choosing = Some(cx.spawn_in(window, async move |this, cx| {
            let Some(folder) = chosen
                .await
                .ok()
                .and_then(|chosen| chosen.log_err().flatten())
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.folder.update(cx, |editor, cx| {
                    editor.set_text(folder.to_string_lossy().into_owned(), window, cx)
                });
                this.select(this.rows().len() - 1, window, cx);
            })
            .log_err();
        }));
    }

    fn wait(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting.is_some() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let fs = workspace.read(cx).project().read(cx).fs().clone();
        let folder = typed_folder(&self.folder, cx);
        self.error = None;
        cx.notify();
        let receiving = editor_sync::receive(folder, self.own_name.clone(), fs, cx);
        self.waiting = Some(cx.spawn_in(window, async move |this, cx| {
            let received = async {
                let receiving = receiving.await?;
                this.update_in(cx, |this, window, cx| {
                    this.link = Some(receiving.invite.to_link().into());
                    this.is_copied = false;
                    this.select(0, window, cx);
                })?;
                receiving.received.await
            };
            let received = received.await;
            this.update_in(cx, |this, window, cx| {
                this.waiting = None;
                match received {
                    Ok(joined) => this.open(joined, window, cx),
                    Err(error) => {
                        this.link = None;
                        this.error = Some(format!("{error:#}").into());
                        this.select(0, window, cx);
                    }
                }
            })
            .ok();
        }));
    }

    /// The files arrive once the folder is open.
    fn open(&mut self, joined: Joined, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    say(
                        workspace,
                        format!("The vault on {} is on its way here", joined.owner),
                        cx,
                    );
                    let mut open = workspace.project().read(cx).visible_worktrees(cx);
                    if open.any(|worktree| *worktree.read(cx).abs_path() == *joined.folder) {
                        return;
                    }
                    drop(open);
                    let mode = OpenMode::Activate;
                    workspace
                        .open_workspace_for_paths(mode, vec![joined.folder], window, cx)
                        .detach_and_log_err(cx);
                })
                .log_err();
        });
    }
}

/// A line of a list that `enter` works on while it is selected.
fn row(
    id: (&'static str, usize),
    label: impl Into<SharedString>,
    is_selected: bool,
    focus_handle: &FocusHandle,
    cx: &App,
) -> ListItem {
    ListItem::new(id)
        .inset(true)
        .toggle_state(is_selected)
        .child(Label::new(label).size(LabelSize::Small))
        .when(is_selected, |this| {
            this.end_slot(KeyBinding::for_action_in(&menu::Confirm, focus_handle, cx))
        })
}

fn line(label: &'static str, is_selected: bool, editor: &Entity<Editor>) -> Div {
    let color = if is_selected {
        Color::Accent
    } else {
        Color::Muted
    };
    v_flex()
        .px_3()
        .py_1()
        .gap_0p5()
        .child(Label::new(label).size(LabelSize::Small).color(color))
        .child(editor.clone())
}

fn framed(cx: &App) -> Div {
    v_flex()
        .py_1()
        .bg(cx.theme().colors().editor_background)
        .border_t_1()
        .border_b_1()
        .border_color(cx.theme().colors().border_variant)
}

impl Render for ReceiveVaultModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explanation = if self.link.is_some() {
            "On the computer that owns the vault, run “move vault to” and paste this link there. \
             Keep this open until then: closing it with escape ends the link. Whoever has it can \
             put a vault in this folder."
        } else {
            "For when this computer is to own a vault that another one owns now. It arrives in an \
             empty folder here, with its history, its phone and its sign-ins, and the other \
             computer keeps an editable copy."
        };
        let monospace = theme_settings::ThemeSettings::get_global(cx)
            .buffer_font
            .family
            .clone();
        v_flex()
            .key_context("ThockReceiveVaultModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .elevation_2(cx)
            .w(rems(36.))
            .child(title("Receive a vault"))
            .child(div().px_3().pb_2().child(muted(explanation)))
            .child(framed(cx).map(|this| {
                match &self.link {
                    Some(link) => this.child(
                        div()
                            .id("thock-receive-vault-link")
                            .px_3()
                            .py_2()
                            .font_family(monospace)
                            .text_sm()
                            .child(link.clone()),
                    ),
                    None => this.child(line("An empty folder", self.selected == 0, &self.folder)),
                }
            }))
            .child(
                v_flex()
                    .p_1()
                    .children(self.rows().iter().enumerate().filter_map(|(index, kind)| {
                        let label = match kind {
                            ReceiveRow::Folder => return None,
                            ReceiveRow::ChooseFolder => "Choose a folder…",
                            ReceiveRow::ShowLink if self.waiting.is_some() => "Making a link…",
                            ReceiveRow::ShowLink => "Show the link",
                            ReceiveRow::CopyLink if self.is_copied => "Copied",
                            ReceiveRow::CopyLink => "Copy the link",
                        };
                        let id = ("thock-receive-vault-row", index);
                        let is_selected = index == self.selected;
                        let row = row(id, label, is_selected, &self.focus_handle, cx);
                        Some(row.on_click(cx.listener(move |this, _, window, cx| {
                            this.select(index, window, cx);
                            this.confirm(&menu::Confirm, window, cx);
                        })))
                    })),
            )
            .when_some(self.error.clone(), |this, error| this.child(failure(error)))
    }
}

// --- moving ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum MoveRow {
    Link,
    /// One that edits this vault.
    Computer(String),
    /// Only with Thock Plus connected.
    KeepAgent,
    Move,
    /// While it can still be given up.
    GiveUp,
}

/// `thock::MoveVaultTo`: asks where to, then shows each stage as it runs. The
/// move goes on when it is closed.
pub struct MoveVaultToModal {
    service: WeakEntity<ComputerService>,
    handover: Entity<Handover>,
    link: Entity<Editor>,
    /// Has the focus while the cursor is on a row that isn't typed in.
    focus_handle: FocusHandle,
    selected: usize,
    chosen: Option<String>,
    has_plus: bool,
    keeps_agent: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for MoveVaultToModal {}
impl ModalView for MoveVaultToModal {}

impl Focusable for MoveVaultToModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.row(cx) {
            Some(MoveRow::Link) => self.link.focus_handle(cx),
            _ => self.focus_handle.clone(),
        }
    }
}

/// `thock::MoveVaultTo`.
pub(crate) fn move_vault_to(
    workspace: &mut Workspace,
    service: &Entity<ComputerService>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(handover) = handover::for_project(workspace.project(), cx) else {
        return;
    };
    let service = service.downgrade();
    workspace.toggle_modal(window, cx, |window, cx| {
        MoveVaultToModal::new(service, handover, window, cx)
    });
}

impl MoveVaultToModal {
    fn new(
        service: WeakEntity<ComputerService>,
        handover: Entity<Handover>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let link = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("The link your other computer shows", window, cx);
            editor
        });
        let subscriptions = vec![
            cx.subscribe_in(&handover, window, Self::status_changed),
            cx.subscribe(&link, |this, link, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) && !link.read(cx).text(cx).is_empty()
                {
                    this.chosen = None;
                    cx.notify();
                }
            }),
        ];
        cx.spawn(async move |this, cx| {
            let has_plus = plus::read_credential(cx).await?.is_some();
            this.update(cx, |this, cx| {
                // The cursor stays on its row.
                let row = this.row(cx);
                this.has_plus = has_plus;
                let rows = this.rows(cx);
                this.selected = rows
                    .iter()
                    .position(|other| Some(other) == row.as_ref())
                    .unwrap_or(0);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        Self {
            service,
            handover,
            link,
            focus_handle: cx.focus_handle(),
            selected: 0,
            chosen: None,
            has_plus: false,
            keeps_agent: true,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn rows(&self, cx: &App) -> Vec<MoveRow> {
        let handover = self.handover.read(cx);
        if handover.can_cancel() {
            return vec![MoveRow::GiveUp];
        }
        if handover.is_moving() {
            return Vec::new();
        }
        let computers = self.service.upgrade().into_iter();
        let computers = computers
            .flat_map(|service| service.read(cx).computers())
            .map(|computer| MoveRow::Computer(computer.name));
        std::iter::once(MoveRow::Link)
            .chain(computers)
            .chain(self.has_plus.then_some(MoveRow::KeepAgent))
            .chain([MoveRow::Move])
            .collect()
    }

    fn row(&self, cx: &App) -> Option<MoveRow> {
        self.rows(cx).into_iter().nth(self.selected)
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.rows(cx).len().max(1);
        self.select((self.selected + 1) % count, window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.rows(cx).len().max(1);
        self.select((self.selected + count - 1) % count, window, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select(0, window, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.rows(cx).len().saturating_sub(1), window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.row(cx) {
            Some(MoveRow::Link) => {
                let last = self.rows(cx).len() - 1;
                self.select(last, window, cx);
            }
            Some(MoveRow::Computer(name)) => {
                if self.chosen.as_ref() == Some(&name) {
                    self.chosen = None;
                } else {
                    self.chosen = Some(name);
                    self.link.update(cx, |link, cx| link.clear(window, cx));
                }
                cx.notify();
            }
            Some(MoveRow::KeepAgent) => {
                self.keeps_agent = !self.keeps_agent;
                cx.notify();
            }
            Some(MoveRow::Move) => self.begin(window, cx),
            Some(MoveRow::GiveUp) => {
                self.handover.update(cx, |handover, cx| handover.cancel(cx));
                self.select(0, window, cx);
            }
            None => {}
        }
    }

    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let link = self.link.read(cx).text(cx);
        let target = match &self.chosen {
            Some(name) => Ok(Target::Computer(name.clone())),
            None if link.trim().is_empty() => Err(anyhow::anyhow!(
                "Paste the link that the other computer shows, or choose a computer."
            )),
            None => ComputerInvite::parse(link.trim()).map(Target::Waiting),
        };
        let keeps_agent = self.has_plus && self.keeps_agent;
        let begun = target.and_then(|target| {
            self.handover
                .update(cx, |handover, cx| handover.begin(target, keeps_agent, cx))
        });
        match begun {
            Ok(()) => self.select(0, window, cx),
            Err(error) => {
                self.error = Some(format!("{error:#}").into());
                cx.notify();
            }
        }
    }

    fn status_changed(
        &mut self,
        _: &Entity<Handover>,
        status: &Status,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match status {
            Status::Moving { .. } => {}
            // A toast says so.
            Status::Moved { .. } => return cx.emit(DismissEvent),
            Status::Failed(sentence) => self.error = Some(sentence.clone()),
        }
        let count = self.rows(cx).len();
        self.select(self.selected.min(count.saturating_sub(1)), window, cx);
    }

    fn render_stages(&self, to: &str, current: Stage, detail: Option<SharedString>) -> Div {
        v_flex()
            .px_3()
            .py_1()
            .gap_1()
            .children(Stage::ALL.map(|stage| {
                let (icon, color) = match stage.cmp(&current) {
                    std::cmp::Ordering::Less => (IconName::Check, Color::Success),
                    std::cmp::Ordering::Equal => (IconName::ArrowRight, Color::Accent),
                    std::cmp::Ordering::Greater => (IconName::Circle, Color::Muted),
                };
                let detail = detail.clone().filter(|_| stage == current);
                h_flex()
                    .gap_2()
                    .child(Icon::new(icon).size(IconSize::Small).color(color))
                    .child(Label::new(stage.title(to)).size(LabelSize::Small))
                    .children(detail.map(muted))
            }))
    }
}

fn explanation(moving: Option<Stage>) -> &'static str {
    match moving {
        None => {
            "The other computer becomes the owner: it takes over this vault's history, its phone, \
             its sign-ins and Thock Plus, and must be on for them. This computer keeps an editable \
             copy. On a computer that doesn't have this vault yet, run “receive vault” first and \
             paste the link it shows."
        }
        Some(stage) if stage < Stage::Offer => {
            "You can go on writing, and close this with escape. Closing Thock before the keys are \
             handed over gives up the move."
        }
        Some(_) => {
            "You can go on writing, and close this with escape. The move goes on, also after a \
             restart."
        }
    }
}

impl Render for MoveVaultToModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let moving = match self.handover.read(cx).status() {
            Some(Status::Moving { to, stage, detail }) => {
                Some((to.clone(), *stage, detail.clone()))
            }
            _ => None,
        };
        let explanation = explanation(moving.as_ref().map(|(_, stage, _)| *stage));
        v_flex()
            .key_context("ThockMoveVaultToModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .elevation_2(cx)
            .w(rems(36.))
            .child(title("Move this vault to another computer"))
            .child(div().px_3().pb_2().child(muted(explanation)))
            .child(framed(cx).map(|this| match moving {
                Some((to, stage, detail)) => this.child(self.render_stages(&to, stage, detail)),
                None => this.child(line("Link", self.selected == 0, &self.link)),
            }))
            .child(
                v_flex()
                    .p_1()
                    .children(
                        self.rows(cx)
                            .into_iter()
                            .enumerate()
                            .filter_map(|(index, kind)| {
                                let (label, checked) = match kind {
                                    MoveRow::Link => return None,
                                    MoveRow::Computer(name) => {
                                        let is_chosen = self.chosen.as_ref() == Some(&name);
                                        (name, Some(is_chosen))
                                    }
                                    MoveRow::KeepAgent => (
                                        "This computer keeps using the Thock Agent".to_string(),
                                        Some(self.keeps_agent),
                                    ),
                                    MoveRow::Move => ("Move the vault".to_string(), None),
                                    MoveRow::GiveUp => ("Give up the move".to_string(), None),
                                };
                                let id = ("thock-move-vault-row", index);
                                let row =
                                    row(id, label, index == self.selected, &self.focus_handle, cx);
                                Some(
                                    row.when_some(checked, |this, checked| {
                                        // The whole row toggles it.
                                        this.start_slot(Checkbox::new(
                                            ("thock-move-vault-check", index),
                                            checked.into(),
                                        ))
                                    })
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.select(index, window, cx);
                                            this.confirm(&menu::Confirm, window, cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .when_some(self.error.clone(), |this, error| this.child(failure(error)))
    }
}

#[cfg(test)]
mod tests;
