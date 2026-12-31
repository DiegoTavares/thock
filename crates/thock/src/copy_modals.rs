//! The modals of `thock::JoinVault`, `thock::RemoveThisCopy` and
//! `thock::KeepAsOwnVault` (spec `thock/specs/v65-vault-owner.md` §9.2, §11.3).

use editor::Editor;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions,
    ScrollHandle, SharedString, Task, WeakEntity,
};
use std::path::PathBuf;
use ui::prelude::*;
use ui::{Headline, HeadlineSize, Icon, IconName, IconSize, KeyBinding, Label, ListItem};
use util::ResultExt as _;
use workspace::{ModalView, OpenMode, Workspace};

use crate::bridge_service::desk_name;
use crate::computer_link::ComputerInvite;
use crate::computer_pickers::say;
use crate::computer_service;
use crate::editor_sync::{self, EditorSync, Removed, list_of};
use crate::vault_role;

pub(crate) fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

pub(crate) fn failure(text: SharedString) -> impl IntoElement {
    div()
        .px_3()
        .py_1()
        .child(Label::new(text).size(LabelSize::Small).color(Color::Error))
}

pub(crate) fn title(text: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .px_3()
        .pt_2()
        .pb_1()
        .gap_1p5()
        .child(Icon::new(IconName::Screen).size(IconSize::XSmall))
        .child(Headline::new(text).size(HeadlineSize::XSmall))
}

pub(crate) fn typed_folder(line: &Entity<Editor>, cx: &App) -> PathBuf {
    let folder = line.read(cx).text(cx);
    match folder.trim().strip_prefix("~/") {
        Some(inside) => util::paths::home_dir().join(inside),
        None => PathBuf::from(folder.trim()),
    }
}

// --- joining ---

/// What the cursor can be on in [`JoinVaultModal`], from top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Link,
    Folder,
    ChooseFolder,
    Join,
}

const FIELDS: [Field; 4] = [Field::Link, Field::Folder, Field::ChooseFolder, Field::Join];

/// `thock::JoinVault`: a line for the link and one for the folder.
pub struct JoinVaultModal {
    workspace: WeakEntity<Workspace>,
    /// What this computer calls itself to the owner.
    own_name: String,
    link: Entity<Editor>,
    folder: Entity<Editor>,
    /// Has the focus while the cursor is on a row that isn't typed in.
    focus_handle: FocusHandle,
    selected: usize,
    error: Option<SharedString>,
    /// Goes on when the modal is closed: the link is used up by then.
    is_joining: bool,
    choosing: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for JoinVaultModal {}
impl ModalView for JoinVaultModal {}

impl Focusable for JoinVaultModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match FIELDS.get(self.selected) {
            Some(Field::Link) => self.link.focus_handle(cx),
            Some(Field::Folder) => self.folder.focus_handle(cx),
            _ => self.focus_handle.clone(),
        }
    }
}

/// `thock::JoinVault`.
pub(crate) fn join_vault(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let own_name = computer_service::service_for_project(&project, cx)
        .map(|service| service.read(cx).name().to_string())
        .unwrap_or_else(desk_name);
    // Connecting a copy again is most often about the one that is open.
    let copy = vault_role::is_copy(&project, cx);
    let folder = project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .filter(|_| copy)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .unwrap_or_else(crate::vault::default_vault_path);
    let this = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        JoinVaultModal::new(this, own_name, folder, window, cx)
    });
}

impl JoinVaultModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        own_name: String,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut line = |placeholder: &str, text: String| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(placeholder, window, cx);
                editor.set_text(text, window, cx);
                editor
            })
        };
        let link = line("The link your other computer shows", String::new());
        let folder = line("A folder", folder.to_string_lossy().into_owned());
        Self {
            workspace,
            own_name,
            link,
            folder,
            focus_handle: cx.focus_handle(),
            selected: 0,
            error: None,
            is_joining: false,
            choosing: None,
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.select((self.selected + 1) % FIELDS.len(), window, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(
            (self.selected + FIELDS.len() - 1) % FIELDS.len(),
            window,
            cx,
        );
    }

    fn select_first(&mut self, _: &menu::SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select(0, window, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.select(FIELDS.len() - 1, window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match FIELDS.get(self.selected) {
            Some(Field::Link) => self.select(1, window, cx),
            Some(Field::ChooseFolder) => self.choose_folder(window, cx),
            Some(Field::Folder | Field::Join) => self.join(window, cx),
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
                this.select(FIELDS.len() - 1, window, cx);
            })
            .log_err();
        }));
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    fn join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_joining {
            return;
        }
        let invite = match ComputerInvite::parse(self.link.read(cx).text(cx).trim()) {
            Ok(invite) => invite,
            Err(error) => return self.fail(format!("{error:#}"), cx),
        };
        let folder = typed_folder(&self.folder, cx);
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let fs = workspace.read(cx).project().read(cx).fs().clone();
        self.is_joining = true;
        self.error = None;
        cx.notify();
        let joined = editor_sync::join(invite, folder, self.own_name.clone(), fs, cx);
        let workspace = workspace.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let joined = match joined.await {
                Ok(joined) => joined,
                Err(error) => {
                    log::error!("Thock: bringing a vault here: {error:#}");
                    let shown = this.update(cx, |this, cx| {
                        this.is_joining = false;
                        this.fail(format!("{error:#}"), cx);
                    });
                    if shown.is_err() {
                        workspace.update(cx, |workspace, cx| {
                            workspace.show_error(
                                format!("The vault couldn't be brought here: {error:#}"),
                                cx,
                            )
                        })?;
                    }
                    return anyhow::Ok(());
                }
            };
            this.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    say(
                        workspace,
                        format!("This vault is kept in step with {} now", joined.owner),
                        cx,
                    );
                    let is_open = workspace
                        .project()
                        .read(cx)
                        .visible_worktrees(cx)
                        .any(|worktree| *worktree.read(cx).abs_path() == *joined.folder);
                    (!is_open).then(|| {
                        workspace.open_workspace_for_paths(
                            OpenMode::Activate,
                            vec![joined.folder],
                            window,
                            cx,
                        )
                    })
                })?
                .unwrap_or_else(|| Task::ready(Err(anyhow::anyhow!("already open"))))
                .await
                .log_err();
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_line(&self, field: usize, label: &'static str, editor: &Entity<Editor>) -> Div {
        v_flex()
            .px_3()
            .py_1()
            .gap_0p5()
            .child(
                Label::new(label)
                    .size(LabelSize::Small)
                    .color(if self.selected == field {
                        Color::Accent
                    } else {
                        Color::Muted
                    }),
            )
            .child(editor.clone())
    }

    fn render_row(
        &self,
        index: usize,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        ListItem::new(("thock-join-vault-row", index))
            .inset(true)
            .toggle_state(index == self.selected)
            .child(Label::new(label).size(LabelSize::Small))
            .when(index == self.selected, |this| {
                this.end_slot(KeyBinding::for_action_in(
                    &menu::Confirm,
                    &self.focus_handle,
                    cx,
                ))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select(index, window, cx);
                this.confirm(&menu::Confirm, window, cx);
            }))
    }
}

impl Render for JoinVaultModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ThockJoinVaultModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .elevation_2(cx)
            .w(rems(36.))
            .child(title("Bring a vault to this computer"))
            .child(div().px_3().pb_2().child(muted(
                "On the computer that has the vault, run “connect computer” and copy the link it \
                 shows. This computer then keeps a full copy that you can edit, also while the \
                 other one is out of reach.",
            )))
            .child(
                v_flex()
                    .py_1()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(self.render_line(0, "Link", &self.link))
                    .child(self.render_line(
                        1,
                        "Folder: an empty one, or one that already holds this vault",
                        &self.folder,
                    )),
            )
            .child(
                v_flex()
                    .p_1()
                    .child(self.render_row(2, "Choose a folder…", cx))
                    .child(self.render_row(
                        3,
                        if self.is_joining {
                            "Connecting…"
                        } else {
                            "Bring the vault here"
                        },
                        cx,
                    )),
            )
            .when_some(self.error.clone(), |this, error| this.child(failure(error)))
    }
}

// --- the two that ask first ---

/// The two buttons of a question. The one that changes nothing is first and has
/// the cursor when the question opens. `selected` is whether the cursor is on
/// the second, if it is on either.
fn buttons<M: Render>(
    labels: [&'static str; 2],
    selected: Option<bool>,
    focus_handle: &FocusHandle,
    on_click: fn(&mut M, bool, &mut Window, &mut Context<M>),
    cx: &mut Context<M>,
) -> impl IntoElement {
    let [no, yes] = labels;
    h_flex()
        .px_3()
        .pb_3()
        .gap_2()
        .children([(no, false), (yes, true)].map(|(label, is_yes)| {
            let selected = selected == Some(is_yes);
            Button::new(label, label)
                .style(if selected {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .toggle_state(selected)
                .when(selected, |button| {
                    button.key_binding(KeyBinding::for_action_in(&menu::Confirm, focus_handle, cx))
                })
                .on_click(
                    cx.listener(move |this, _, window, cx| on_click(this, is_yes, window, cx)),
                )
        }))
}

/// The copy in the workspace, or a sentence about why there is none.
fn copy_of(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Option<Entity<EditorSync>> {
    let project = workspace.project().clone();
    let copy = editor_sync::for_project(&project, cx);
    if copy.is_none() {
        let sentence = match editor_sync::problem_of_project(&project, cx) {
            Some(problem) => format!("{problem}. Nothing was changed."),
            None if vault_role::is_viewer(&project, cx) => {
                "Another Thock on this computer keeps this vault in step. Close it first, then \
                 open the vault here again."
                    .to_string()
            }
            None => "This vault isn't a copy of one on another computer.".to_string(),
        };
        workspace.show_error(sentence, cx);
    }
    copy
}

/// What the cursor is on in [`RemoveThisCopyModal`]: a line of the list, or one
/// of the buttons under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    File(usize),
    No,
    Yes,
}

/// `thock::RemoveThisCopy`: names what would be lost and asks.
pub struct RemoveThisCopyModal {
    workspace: WeakEntity<Workspace>,
    copy: Entity<EditorSync>,
    owner: String,
    folder: PathBuf,
    focus_handle: FocusHandle,
    selected: Place,
    list_scroll: ScrollHandle,
    /// What only this computer has. `None` while that is being found out.
    only_here: Option<Vec<String>>,
    error: Option<SharedString>,
    looking: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for RemoveThisCopyModal {}
impl ModalView for RemoveThisCopyModal {}

impl Focusable for RemoveThisCopyModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// `thock::RemoveThisCopy`.
pub(crate) fn remove_this_copy(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(copy) = copy_of(workspace, cx) else {
        return;
    };
    let this = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |_, cx| RemoveThisCopyModal::new(this, copy, cx));
}

impl RemoveThisCopyModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        copy: Entity<EditorSync>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (owner, folder) = {
            let copy = copy.read(cx);
            (copy.owner().to_string(), copy.folder().to_path_buf())
        };
        let only_here = copy.update(cx, |copy, cx| copy.only_here(cx));
        let looking = cx.spawn(async move |this, cx| {
            let only_here = only_here.await;
            this.update(cx, |this, cx| {
                match only_here {
                    Ok(only_here) => this.only_here = Some(only_here),
                    Err(error) => {
                        this.error =
                            Some(format!("This copy couldn't be looked through: {error:#}").into())
                    }
                }
                cx.notify();
            })
            .ok();
        });
        Self {
            workspace,
            copy,
            owner,
            folder,
            focus_handle: cx.focus_handle(),
            selected: Place::No,
            list_scroll: ScrollHandle::new(),
            only_here: None,
            error: None,
            looking: Some(looking),
        }
    }

    fn files(&self) -> usize {
        self.only_here.as_ref().map_or(0, Vec::len)
    }

    fn select(&mut self, place: Place, cx: &mut Context<Self>) {
        self.selected = place;
        if let Place::File(index) = place {
            self.list_scroll.scroll_to_item(index);
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let next = match self.selected {
            Place::File(index) if index + 1 < self.files() => Place::File(index + 1),
            Place::File(_) => Place::No,
            Place::No | Place::Yes => Place::Yes,
        };
        self.select(next, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = match self.selected {
            Place::Yes => Place::No,
            Place::No => self.files().checked_sub(1).map_or(Place::No, Place::File),
            Place::File(index) => Place::File(index.saturating_sub(1)),
        };
        self.select(previous, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        let has_files = self.files() > 0;
        self.select(if has_files { Place::File(0) } else { Place::No }, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.select(Place::Yes, cx);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected {
            Place::File(_) => {}
            Place::No => self.finish(false, window, cx),
            Place::Yes => self.finish(true, window, cx),
        }
    }

    fn finish(&mut self, is_yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !is_yes {
            cx.emit(DismissEvent);
            return;
        }
        // Nothing is agreed to before it has been shown.
        let Some(confirmed) = self.only_here.clone() else {
            return;
        };
        self.looking = None;
        let removed = EditorSync::remove(&self.copy, confirmed, cx);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let removed = removed.await;
            workspace.update(cx, |workspace, cx| match removed {
                Ok(removed) => say(workspace, removed_sentence(&removed), cx),
                Err(error) => {
                    log::error!("Thock: removing this copy: {error:#}");
                    workspace.show_error(format!("This copy wasn't removed: {error:#}"), cx);
                }
            })
        })
        .detach_and_log_err(cx);
        cx.emit(DismissEvent);
    }
}

pub(crate) fn removed_sentence(removed: &Removed) -> String {
    let owner = &removed.owner;
    match (removed.is_forgotten, removed.is_agent_ended) {
        (true, true) => format!("This copy is removed. Your vault on {owner} is not affected"),
        (false, true) => format!(
            "This copy is removed. {owner} couldn't be reached: disconnect this computer there too"
        ),
        // The owner heard that this computer is gone, and keeps trying.
        (true, false) => format!(
            "This copy is removed. This computer's use of the Thock Agent couldn't be ended from \
             here, so {owner} ends it"
        ),
        (false, false) => format!(
            "This copy is removed. {owner} couldn't be reached, and this computer's use of the \
             Thock Agent couldn't be ended from here: disconnect this computer on {owner}, which \
             ends both"
        ),
    }
}

impl Render for RemoveThisCopyModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explanation = format!(
            "This deletes {} from this computer, with its history and the key that connects it to \
             {}. Your vault on {} is not affected. Copies that this computer made on its own, \
             such as system backups or a search index, are not reached.",
            self.folder.display(),
            self.owner,
            self.owner
        );
        let is_losing = self
            .only_here
            .as_ref()
            .is_some_and(|paths| !paths.is_empty());
        v_flex()
            .key_context("ThockRemoveThisCopyModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(
                cx.listener(|this, _: &menu::SelectParent, _, cx| this.select(Place::No, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectChild, _, cx| this.select(Place::Yes, cx)),
            )
            .elevation_2(cx)
            .w(rems(36.))
            .child(title("Remove this copy?"))
            .child(div().px_3().pb_2().child(muted(explanation)))
            .child(div().px_3().pb_2().map(|this| {
                match &self.only_here {
                    None if self.error.is_some() => this,
                    None => this.child(muted("Looking for changes that are only here…")),
                    Some(paths) if paths.is_empty() => this.child(muted(format!(
                        "{} has every file that is here.",
                        self.owner
                    ))),
                    Some(paths) => this
                        .child(
                            Label::new(format!(
                                "Only here, and lost if you remove this copy ({}):",
                                paths.len()
                            ))
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                        )
                        .child(
                            v_flex()
                                .id("thock-only-here")
                                .max_h(rems(14.))
                                .overflow_y_scroll()
                                .track_scroll(&self.list_scroll)
                                .children(paths.iter().enumerate().map(|(index, path)| {
                                    div()
                                        .flex_none()
                                        .when(self.selected == Place::File(index), |this| {
                                            this.bg(cx.theme().colors().element_selected)
                                        })
                                        .child(Label::new(path.clone()).size(LabelSize::Small))
                                })),
                        ),
                }
            }))
            .when_some(self.error.clone(), |this, error| this.child(failure(error)))
            .child(buttons(
                [
                    "Keep",
                    if is_losing {
                        "Lose these and remove"
                    } else {
                        "Remove"
                    },
                ],
                match self.selected {
                    Place::File(_) => None,
                    Place::No => Some(false),
                    Place::Yes => Some(true),
                },
                &self.focus_handle.clone(),
                Self::finish,
                cx,
            ))
    }
}

/// `thock::KeepAsOwnVault`: says what a lost owner takes with it, and asks.
pub struct KeepAsOwnVaultModal {
    workspace: WeakEntity<Workspace>,
    copy: Entity<EditorSync>,
    owner: String,
    never_arrived: Vec<String>,
    focus_handle: FocusHandle,
    is_yes_selected: bool,
}

impl EventEmitter<DismissEvent> for KeepAsOwnVaultModal {}
impl ModalView for KeepAsOwnVaultModal {}

impl Focusable for KeepAsOwnVaultModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// `thock::KeepAsOwnVault`.
pub(crate) fn keep_as_own_vault(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(copy) = copy_of(workspace, cx) else {
        return;
    };
    let this = workspace.weak_handle();
    let owner = copy.read(cx).owner().to_string();
    let never_arrived = copy.read(cx).never_arrived();
    workspace.toggle_modal(window, cx, |_, cx| KeepAsOwnVaultModal {
        workspace: this,
        copy,
        owner,
        never_arrived,
        focus_handle: cx.focus_handle(),
        is_yes_selected: false,
    });
}

impl KeepAsOwnVaultModal {
    fn select(&mut self, is_yes: bool, cx: &mut Context<Self>) {
        self.is_yes_selected = is_yes;
        cx.notify();
    }

    fn finish(&mut self, is_yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if is_yes {
            let kept = EditorSync::keep_as_own(&self.copy, cx);
            let workspace = self.workspace.clone();
            let owner = self.owner.clone();
            cx.spawn_in(window, async move |_, cx| {
                let kept = kept.await;
                workspace.update(cx, |workspace, cx| match kept {
                    Ok(()) => say(
                        workspace,
                        format!("This vault is its own now and no longer follows {owner}"),
                        cx,
                    ),
                    Err(error) => {
                        log::error!("Thock: keeping a copy as its own vault: {error:#}");
                        workspace.show_error(format!("Nothing was changed: {error:#}"), cx);
                    }
                })
            })
            .detach_and_log_err(cx);
        }
        cx.emit(DismissEvent);
    }

    /// What the person has to know before saying yes (§11.3).
    fn paragraphs(&self) -> Vec<String> {
        let owner = &self.owner;
        let mut paragraphs = vec![
            format!(
                "For when {owner} is lost. Every file that is here stays, with the changes it never got, and \
                 this vault follows nobody from then on. If {owner} is only out of reach, wait: \
                 your changes are kept. If you have a backup of {owner}, restore that instead; it \
                 is then the owner again and nothing below is lost."
            ),
            format!(
                "It does not bring back what only {owner} had: its history, the sign-ins of \
                 calendar, email and Readwise, the pairing with your phone, and what was left of \
                 the Plus allowance."
            ),
            "Notes taken on the phone that hadn't arrived are only on the phone. Look through it \
             and copy what is missing before you pair it again."
                .to_string(),
            "With Plus you start again here with a new invite code, and connect your other \
             computers to this one with a new link."
                .to_string(),
        ];
        if !self.never_arrived.is_empty() {
            let files: Vec<&String> = self.never_arrived.iter().collect();
            let count = match files.len() {
                1 => "1 file".to_string(),
                count => format!("{count} files"),
            };
            paragraphs.insert(
                1,
                format!(
                    "{count} of {owner} never arrived here in the newest version: {}.",
                    list_of(&files)
                ),
            );
        }
        paragraphs
    }
}

impl Render for KeepAsOwnVaultModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("ThockKeepAsOwnVaultModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.finish(this.is_yes_selected, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(false, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, _, cx| this.select(false, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectLast, _, cx| this.select(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectParent, _, cx| this.select(false, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectChild, _, cx| this.select(true, cx)))
            .elevation_2(cx)
            .w(rems(36.))
            .child(title(format!("Stop following {}?", self.owner)))
            .child(
                v_flex()
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .children(self.paragraphs().into_iter().map(muted)),
            )
            .child(buttons(
                ["Keep following", "Make it its own vault"],
                Some(self.is_yes_selected),
                &self.focus_handle.clone(),
                Self::finish,
                cx,
            ))
    }
}

#[cfg(test)]
pub(crate) mod tests;
