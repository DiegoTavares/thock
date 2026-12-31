//! The pickers of `thock::DisconnectComputer` and `thock::ShowSecondVersions`
//! (spec `thock/specs/v65-vault-owner.md` §9.2, §9.4).

use anyhow::Result;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    WeakEntity,
};
use picker::{Picker, PickerDelegate};
use project::Project;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;
use thock_sync_core::{SecondVersionName, second_version_name};
use ui::prelude::*;
use ui::{Headline, HeadlineSize, Icon, IconName, IconSize, KeyBinding, Label, ListItem};
use util::ResultExt as _;
use workspace::{ModalView, OpenOptions, OpenVisible, Workspace};

use crate::calendar_service::{ManualSyncFinished, show_sync_toast};
use crate::computer_service::{AgentAccess, ComputerService};

type OnConfirm = Box<dyn Fn(usize, &mut Window, &mut App)>;

/// A short list to choose one row from.
pub struct RowPicker {
    title: SharedString,
    key_context: &'static str,
    picker: Entity<Picker<RowDelegate>>,
}

pub struct RowDelegate {
    owner: WeakEntity<RowPicker>,
    /// What each row says, and the quieter words after it.
    rows: Vec<(SharedString, SharedString)>,
    selected_index: usize,
    on_confirm: OnConfirm,
}

impl RowPicker {
    fn new(
        title: impl Into<SharedString>,
        key_context: &'static str,
        rows: Vec<(SharedString, SharedString)>,
        on_confirm: OnConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = RowDelegate {
            owner: cx.entity().downgrade(),
            rows,
            selected_index: 0,
            on_confirm,
        };
        Self {
            title: title.into(),
            key_context,
            // Without a field to type in, so that vim motions reach the rows.
            picker: cx.new(|cx| Picker::nonsearchable_uniform_list(delegate, window, cx)),
        }
    }
}

impl ModalView for RowPicker {}
impl EventEmitter<DismissEvent> for RowPicker {}

impl Focusable for RowPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for RowPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context(self.key_context)
            .elevation_2(cx)
            .w(rems(38.))
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall)),
            )
            .child(self.picker.clone())
    }
}

impl PickerDelegate for RowDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "your computers"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "".into()
    }

    fn match_count(&self) -> usize {
        self.rows.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        _query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.dismissed(window, cx);
        (self.on_confirm)(self.selected_index, window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.owner
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .log_err();
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let (label, detail) = self.rows.get(index)?;
        Some(
            ListItem::new(index)
                .inset(true)
                .toggle_state(selected)
                .child(
                    h_flex().gap_2().child(Label::new(label.clone())).child(
                        Label::new(detail.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                ),
        )
    }
}

pub(crate) fn say(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let event = ManualSyncFinished {
        message: message.into(),
        icon: IconName::Info,
    };
    show_sync_toast(workspace, &event, cx);
}

// --- second versions ---

/// A file that holds an edit made on another computer at the same time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondVersion {
    pub path: PathBuf,
    /// The note it stands beside.
    pub original: PathBuf,
    pub name: SecondVersionName,
    pub changed_at: Option<SystemTime>,
}

/// Every second version in the project, the newest first.
pub fn second_versions(project: &Entity<Project>, cx: &App) -> Vec<SecondVersion> {
    let mut found = Vec::new();
    for worktree in project.read(cx).visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        for entry in worktree.files(true, 0) {
            let Some(name) = second_version_name(entry.path.as_unix_str()) else {
                continue;
            };
            let root = worktree.abs_path();
            found.push(SecondVersion {
                path: root.join(entry.path.as_std_path()),
                original: root.join(&name.original),
                name,
                changed_at: entry.mtime.map(|mtime| mtime.timestamp_for_user()),
            });
        }
    }
    found.sort_by(|a, b| {
        let made = |version: &SecondVersion| version.name.made_at;
        made(b).cmp(&made(a)).then_with(|| a.path.cmp(&b.path))
    });
    found
}

/// `thock::ShowSecondVersions`.
pub(crate) fn show_second_versions(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let versions = second_versions(workspace.project(), cx);
    if versions.is_empty() {
        say(workspace, "No note has a second version", cx);
        return;
    }
    let rows = versions
        .iter()
        .map(|version| {
            let note = &version.name.original;
            let note = note.strip_suffix(".md").unwrap_or(note);
            let made_at = version.name.made_at.and_utc().with_timezone(&chrono::Local);
            let detail = format!(
                "{} · {}",
                version.name.device_name,
                made_at.format("%Y-%m-%d %H:%M")
            );
            (note.to_string().into(), detail.into())
        })
        .collect();
    let this = workspace.weak_handle();
    let on_confirm: OnConfirm = Box::new(move |index, window, cx| {
        let Some(version) = versions.get(index).cloned() else {
            return;
        };
        let this = this.clone();
        // After the picker has closed and given the focus back.
        window.defer(cx, move |window, cx| {
            this.update(cx, |workspace, cx| {
                open_side_by_side(workspace, version, window, cx)
            })
            .log_err();
        });
    });
    workspace.toggle_modal(window, cx, |window, cx| {
        RowPicker::new(
            "Notes with a second version",
            "ThockSecondVersionsPicker",
            rows,
            on_confirm,
            window,
            cx,
        )
    });
}

fn open_side_by_side(
    workspace: &mut Workspace,
    version: SecondVersion,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    cx.spawn_in(window, async move |this, cx| {
        let opened: Result<()> = async {
            // The note itself may have been deleted since.
            if fs.is_file(&version.original).await {
                this.update_in(cx, |workspace, window, cx| {
                    let options = OpenOptions {
                        visible: Some(OpenVisible::None),
                        ..Default::default()
                    };
                    workspace.open_abs_path(version.original, options, window, cx)
                })?
                .await?;
            }
            this.update_in(cx, |workspace, window, cx| {
                workspace.split_abs_path(version.path, false, window, cx)
            })?
            .await?;
            Ok(())
        }
        .await;
        if let Err(error) = opened {
            this.update(cx, |workspace, cx| {
                workspace.show_error(format!("Couldn't open the two versions: {error:#}"), cx)
            })
            .log_err();
        }
    })
    .detach();
}

// --- disconnecting ---

/// `thock::DisconnectComputer`.
pub(crate) fn disconnect_computer(
    workspace: &mut Workspace,
    service: &Entity<ComputerService>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let computers = service.read(cx).computers();
    if computers.is_empty() {
        say(workspace, "No other computer edits this vault", cx);
        return;
    }
    let rows = computers
        .iter()
        .map(|computer| {
            (
                computer.name.clone().into(),
                crate::sync_status::computer_detail(computer, chrono::Utc::now()).into(),
            )
        })
        .collect();
    let this = workspace.weak_handle();
    let service = service.downgrade();
    let on_confirm: OnConfirm = Box::new(move |index, window, cx| {
        let Some(name) = computers.get(index).map(|computer| computer.name.clone()) else {
            return;
        };
        let (this, service) = (this.clone(), service.clone());
        window.defer(cx, move |window, cx| {
            this.update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |_, cx| {
                    DisconnectComputerModal::new(service, name, cx)
                });
            })
            .log_err();
        });
    });
    workspace.toggle_modal(window, cx, |window, cx| {
        RowPicker::new(
            "Disconnect which computer?",
            "ThockDisconnectComputerPicker",
            rows,
            on_confirm,
            window,
            cx,
        )
    });
}

/// `thock::AllowThockAgent`: the rows say who may, and confirming one turns it
/// on or off.
pub(crate) fn allow_agent(
    workspace: &mut Workspace,
    service: &Entity<ComputerService>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let computers = service.read(cx).computers();
    if computers.is_empty() {
        say(workspace, "No other computer edits this vault", cx);
        return;
    }
    let rows = computers
        .iter()
        .map(|computer| {
            let detail = match computer.agent {
                AgentAccess::No => "no",
                AgentAccess::Waiting => "yes, from the next time it is connected",
                AgentAccess::Yes => "yes",
            };
            (computer.name.clone().into(), detail.into())
        })
        .collect();
    let service = service.downgrade();
    let on_confirm: OnConfirm = Box::new(move |index, _, cx| {
        let Some(computer) = computers.get(index) else {
            return;
        };
        let (name, allow) = (computer.name.clone(), !computer.agent.is_allowed());
        service
            .update(cx, |service, cx| {
                let chosen = service.set_may_use_agent(name.clone(), allow, cx);
                cx.spawn(async move |service, cx| {
                    let chosen = chosen.await;
                    service.update(cx, |service, cx| {
                        let (message, icon) = match chosen {
                            Ok(()) => {
                                let icon = match service.agent_problem() {
                                    Some(_) => IconName::Warning,
                                    None => IconName::Check,
                                };
                                (agent_sentence(service, &name, allow), icon)
                            }
                            Err(error) => (
                                format!("Couldn't change that for {name}: {error:#}"),
                                IconName::Warning,
                            ),
                        };
                        cx.emit(ManualSyncFinished {
                            message: message.into(),
                            icon,
                        })
                    })
                })
                .detach_and_log_err(cx);
            })
            .log_err();
    });
    workspace.toggle_modal(window, cx, |window, cx| {
        RowPicker::new(
            "Which computers may use the Thock Agent on your Plus allowance?",
            "ThockAllowAgentPicker",
            rows,
            on_confirm,
            window,
            cx,
        )
    });
}

/// What became of [`ComputerService::set_may_use_agent`].
pub(crate) fn agent_sentence(service: &ComputerService, name: &str, is_allowed: bool) -> String {
    if let Some(problem) = service.agent_problem() {
        return problem.to_string();
    }
    if !is_allowed {
        return format!("{name} can't use the Thock Agent any more");
    }
    let has_it = service
        .computers()
        .iter()
        .any(|computer| computer.name == name && computer.is_open);
    if has_it {
        format!("{name} can use the Thock Agent now")
    } else {
        format!("{name} can use the Thock Agent from the next time it is connected")
    }
}

/// Asks before a computer is disconnected.
pub struct DisconnectComputerModal {
    service: WeakEntity<ComputerService>,
    name: String,
    focus_handle: FocusHandle,
    /// Whether the cursor is on *Disconnect* and not on *Keep*.
    is_disconnect_selected: bool,
}

impl EventEmitter<DismissEvent> for DisconnectComputerModal {}
impl ModalView for DisconnectComputerModal {}

impl Focusable for DisconnectComputerModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DisconnectComputerModal {
    fn new(service: WeakEntity<ComputerService>, name: String, cx: &mut Context<Self>) -> Self {
        Self {
            service,
            name,
            focus_handle: cx.focus_handle(),
            is_disconnect_selected: false,
        }
    }

    fn move_cursor(&mut self, cx: &mut Context<Self>) {
        self.is_disconnect_selected = !self.is_disconnect_selected;
        cx.notify();
    }

    fn finish(&mut self, disconnect: bool, cx: &mut Context<Self>) {
        if disconnect {
            let name = self.name.clone();
            self.service
                .update(cx, |service, cx| {
                    let forget = service.forget_computer(name.clone(), cx);
                    cx.spawn(async move |service, cx| {
                        let event = match forget.await {
                            Ok(()) => ManualSyncFinished {
                                message: format!("{name} is disconnected").into(),
                                icon: IconName::Check,
                            },
                            Err(error) => {
                                log::error!("Thock: forgetting a computer: {error:#}");
                                ManualSyncFinished {
                                    message: format!(
                                        "{name} is disconnected until Thock restarts, because \
                                         the list couldn't be saved: {error:#}"
                                    )
                                    .into(),
                                    icon: IconName::Warning,
                                }
                            }
                        };
                        service.update(cx, |_, cx| cx.emit(event))
                    })
                    .detach_and_log_err(cx);
                })
                .log_err();
        }
        cx.emit(DismissEvent);
    }

    fn render_button(
        &self,
        id: &'static str,
        label: &'static str,
        disconnects: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let selected = self.is_disconnect_selected == disconnects;
        Button::new(id, label)
            .style(if selected {
                ButtonStyle::Filled
            } else {
                ButtonStyle::Subtle
            })
            .toggle_state(selected)
            .when(selected, |button| {
                button.key_binding(KeyBinding::for_action_in(
                    &menu::Confirm,
                    &self.focus_handle,
                    cx,
                ))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.finish(disconnects, cx)))
    }
}

impl Render for DisconnectComputerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explanation = format!(
            "{} will no longer be able to edit this vault. Its copy stays on that computer as an \
             ordinary folder: Thock can't delete it from here.",
            self.name
        );
        v_flex()
            .key_context("ThockDisconnectComputerModal menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| {
                this.finish(this.is_disconnect_selected, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_cursor(cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_cursor(cx)))
            .elevation_2(cx)
            .w(rems(30.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .gap_1p5()
                    .child(Icon::new(IconName::Screen).size(IconSize::XSmall))
                    .child(
                        Headline::new(format!("Disconnect {}?", self.name))
                            .size(HeadlineSize::XSmall),
                    ),
            )
            .child(
                div().px_3().pb_2().child(
                    Label::new(explanation)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(
                h_flex()
                    .px_3()
                    .pb_3()
                    .gap_2()
                    .child(self.render_button("thock-computer-keep", "Keep", false, cx))
                    .child(self.render_button("thock-computer-disconnect", "Disconnect", true, cx)),
            )
    }
}

#[cfg(test)]
mod tests;
