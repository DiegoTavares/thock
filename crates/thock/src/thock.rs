pub mod agent;
pub mod agent_credential;
pub mod agent_details;
pub mod agent_panel;
pub mod backlog;
pub mod backlog_panel;
pub mod bridge_service;
pub mod calendar;
pub mod calendar_google;
pub mod calendar_service;
pub mod chat_panel;
pub mod command_line;
pub mod computer_link;
pub mod computer_pickers;
pub mod computer_service;
pub mod connect_agent;
pub mod connect_computer;
pub mod connect_phone;
pub mod copy_modals;
pub mod day_plan;
pub mod day_planner_panel;
pub mod desk_layout;
pub mod desk_panel;
pub mod editor_sync;
pub mod email_note_view;
pub mod email_reader;
pub mod getting_started;
pub mod gmail;
pub mod gmail_google;
pub mod gmail_service;
pub mod google_auth;
pub mod handover;
pub mod handover_modals;
pub mod headless;
pub mod health_check_in;
pub mod health_prompt;
pub mod health_timeline;
pub mod history;
pub mod hosted_agent;
pub mod inbox;
pub mod inbox_auto_archive;
pub mod inbox_email;
pub mod inbox_service;
pub mod inbox_suggest;
pub mod inbox_view;
pub mod markdown_conceal;
pub mod markdown_syntax;
pub mod markdown_text;
pub mod masthead;
pub mod memory;
pub mod notes;
pub mod nudges;
#[cfg(unix)]
pub mod owner_commands;
pub mod owner_sync;
pub mod plus;
pub mod readwise;
pub mod readwise_service;
pub mod reminder_calendar;
pub mod reminder_day;
pub mod reminder_index;
pub mod reminder_notifier;
pub mod reminder_reading;
pub mod reminder_service;
pub mod reminders;
pub mod reminders_panel;
pub mod routine_collections;
pub mod routines;
pub mod routines_panel;
pub mod secrets_file;
pub mod service_install;
pub mod sync_status;
pub mod sync_write;
pub mod tag_service;
pub mod tasks_google;
pub mod thock_theme;
pub mod today_note;
pub mod ui;
pub mod vault;
mod vault_folder;
pub mod vault_lock;
pub mod vault_role;
mod vault_secrets;
pub mod vault_sync;
pub mod web_pane;
pub mod wikilink_completion;

use anyhow::{Context as _, Result};
use command_palette_hooks::CommandPaletteFilter;
use editor::Editor;
use gpui::{App, AppContext as _, AsyncWindowContext, Task, TaskExt as _, WeakEntity};
use markdown_preview::markdown_preview_view::MarkdownPreviewView;
use std::path::PathBuf;
use std::sync::Arc;
use workspace::{AppState, OpenOptions, OpenVisible, Workspace};

/// The `body_font` value that keeps the editor's own font.
pub const BODY_FONT_BUFFER: &str = "buffer";
/// The `heading_font` value that draws headings in the body face.
pub const HEADING_FONT_BODY: &str = "body";

/// The `thock` block of `settings.json` (V43 §7.1): the faces a vault note
/// is set in while its Markdown is concealed. A change applies to open notes
/// right away, like `buffer_font_family`.
#[derive(Clone, Debug, PartialEq, settings::RegisterSetting)]
pub struct ThockSettings {
    /// The family notes are set in, or `BODY_FONT_BUFFER` for the editor's own.
    pub body_font: String,
    /// The family `#` and `##` headings are drawn in, or `HEADING_FONT_BODY`.
    pub heading_font: String,
    /// How often the chat may start a conversation on its own (V44 §5.8).
    pub openers: settings::OpenerFrequency,
    /// The page's measure in characters (V54 §6).
    pub page: PageSettings,
    /// How the side panels tuck away while you type, or `None` when they
    /// stay (V54 §6).
    pub tides: Option<TidesSettings>,
    /// Whether other computers may edit a copy of a vault (V65). While it is
    /// off nothing of it shows and nothing listens.
    pub computers: bool,
}

/// The page's measure, in characters of the body font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSettings {
    pub measure: u32,
    pub min_measure: u32,
}

/// What each side does while you type, and when it comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TidesSettings {
    pub left: settings::TidePolicy,
    pub right: settings::TidePolicy,
    /// `None` brings panels back only when asked.
    pub flow_back_after: Option<std::time::Duration>,
}

impl settings::Settings for ThockSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let thock = content.thock.clone().unwrap_or_default();
        Self {
            body_font: thock
                .body_font
                .unwrap_or_else(|| "IBM Plex Sans".to_string()),
            heading_font: thock.heading_font.unwrap_or_else(|| "Petrona".to_string()),
            openers: thock.openers.unwrap_or_default(),
            page: {
                let page = thock.page.unwrap_or_default();
                let measure = page.measure.unwrap_or(80).max(1);
                PageSettings {
                    measure,
                    min_measure: page.min_measure.unwrap_or(48).clamp(1, measure),
                }
            },
            tides: match thock.tides {
                Some(settings::TidesContent::Enabled(false)) => None,
                Some(settings::TidesContent::Enabled(true)) | None => {
                    Some(TidesSettings::from_content(Default::default()))
                }
                Some(settings::TidesContent::Settings(tides)) => {
                    Some(TidesSettings::from_content(tides))
                }
            },
            computers: thock
                .vault_sync
                .and_then(|vault_sync| vault_sync.computers)
                .unwrap_or(true),
        }
    }
}

impl TidesSettings {
    /// What the dock at `position` does while you type. The bottom dock
    /// always stays.
    pub fn policy(&self, position: workspace::dock::DockPosition) -> settings::TidePolicy {
        match position {
            workspace::dock::DockPosition::Left => self.left,
            workspace::dock::DockPosition::Right => self.right,
            workspace::dock::DockPosition::Bottom => settings::TidePolicy::Stay,
        }
    }

    fn from_content(tides: settings::TidesSettingsContent) -> Self {
        Self {
            left: tides.left.unwrap_or_default(),
            right: tides.right.unwrap_or_default(),
            flow_back_after: match tides.flow_back_after {
                Some(settings::FlowBackAfter::Seconds(seconds)) => {
                    Some(std::time::Duration::from_secs(seconds))
                }
                Some(settings::FlowBackAfter::Never) => None,
                None => Some(std::time::Duration::from_secs(8)),
            },
        }
    }
}

impl ThockSettings {
    /// The family a concealed note's body is set in, or `None` to leave the
    /// editor's own font through.
    pub fn body_family(&self) -> Option<gpui::SharedString> {
        (self.body_font != BODY_FONT_BUFFER).then(|| self.body_font.clone().into())
    }

    /// The family headings are drawn in: the heading face, or the body
    /// face when asked for `"body"`, which may itself be the editor's own.
    pub fn heading_family(&self) -> Option<gpui::SharedString> {
        if self.heading_font == HEADING_FONT_BODY {
            self.body_family()
        } else {
            Some(self.heading_font.clone().into())
        }
    }
}

pub use agent_panel::AgentPanel;
pub use backlog_panel::BacklogPanel;
pub use chat_panel::ChatPanel;
pub use day_planner_panel::DayPlannerPanel;
pub use desk_panel::DeskPanel;
pub use routines_panel::{RoutinesPanel, show_panel_if_vault};
pub use sync_status::SyncStatusIndicator;
pub use vault::{Vault, VaultStatus, default_vault_path, scaffold_vault};

pub fn init(cx: &mut App) {
    // Before every service that asks which computer it runs on.
    vault_role::init(cx);
    routines_panel::init(cx);
    desk_panel::init(cx);
    agent_panel::init(cx);
    chat_panel::init(cx);
    desk_layout::init(cx);
    calendar_service::init(cx);
    gmail_service::init(cx);
    inbox_service::init(cx);
    inbox_view::init(cx);
    web_pane::init(cx);
    email_note_view::init(cx);
    readwise_service::init(cx);
    reminders::init(cx);
    reminder_service::init(cx);
    reminder_notifier::init(cx);
    tag_service::init(cx);
    // After the tag index, which the timeline reads.
    health_timeline::init(cx);
    health_check_in::init(cx);
    health_prompt::init(cx);
    sync_status::init(cx);
    vault_sync::init(cx);
    bridge_service::init(cx);
    computer_service::init(cx);
    // After vault sync, so a vault's sync service exists before the
    // today-note service asks whether its first pass has settled.
    today_note::init(cx);
    markdown_conceal::init(cx);
    masthead::init(cx);
    wikilink_completion::init(cx);
    reminder_calendar::init(cx);
    hide_inherited_zed_actions(cx);
}

/// Hides command-palette actions that inherited crates still register but a
/// note-taker never needs: account and collaboration plumbing, developer
/// tooling, and Zed-branded surfaces (V12 de-Zed-ification). Namespaces whose
/// crates V42 deleted are gone from the registry and need no hiding.
fn hide_inherited_zed_actions(cx: &mut App) {
    use std::any::TypeId;
    if CommandPaletteFilter::try_global(cx).is_none() {
        // `update_global` silently no-ops without the global, which would
        // resurface every hidden Zed command.
        log::warn!(
            "Thock: command palette filter not initialized; inherited Zed actions will stay visible"
        );
    }
    CommandPaletteFilter::update_global(cx, |filter, _| {
        for namespace in ["client", "collab", "debugger", "dev", "feedback"] {
            filter.hide_namespace(namespace);
        }
        filter.hide_action_types(&[TypeId::of::<workspace::welcome::ShowWelcome>()]);
    });
}

/// Opens `path` and lands the user on a rendered markdown preview of it
/// ("viewing mode") instead of the raw buffer. There is no one-shot
/// open-as-preview API, so this opens the file as an editor first and then
/// attaches an independent preview item to the same pane.
pub async fn open_abs_path_as_preview(
    workspace: WeakEntity<Workspace>,
    path: PathBuf,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                path.clone(),
                OpenOptions {
                    visible: Some(OpenVisible::All),
                    ..Default::default()
                },
                window,
                cx,
            )
        })?
        .await?;
    let editor = item
        .downcast::<Editor>()
        .with_context(|| format!("{} did not open as a markdown editor", path.display()))?;
    workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace.active_pane().clone();
        MarkdownPreviewView::open_preview_in_pane(workspace, editor, pane, window, cx);
    })?;
    Ok(())
}

/// What a fresh scaffold leaves for the startup flow to open: `welcome.md`
/// and, when today had no note yet, the filled-in example day.
struct FreshVault {
    example_day: Option<PathBuf>,
}

/// Opens the default vault as the workspace, scaffolding the sample vault
/// first if it doesn't exist yet. On a fresh scaffold, `welcome.md` is opened
/// as a rendered preview so the user lands on a readable page, not raw
/// markup (V18 §5.2), and today's note is written as a filled-in example and
/// opened on top of it, so the first thing on screen is what a day can look
/// like (V22). Used at startup when there is no previous session to restore.
pub fn open_startup_vault(app_state: Arc<AppState>, cx: &mut App) -> Task<Result<()>> {
    let vault_root = vault::default_vault_path();
    let scaffold = cx.background_spawn({
        let vault_root = vault_root.clone();
        let fs = app_state.fs.clone();
        async move {
            let already_vault = vault_root
                .join(vault::VAULT_MARKER_DIR)
                .join(vault::VAULT_CONFIG_FILE)
                .is_file();
            if already_vault {
                return anyhow::Ok(None);
            }
            vault::scaffold_vault(&vault_root)?;
            let example_day = match vault::Vault::detect(&vault_root) {
                vault::VaultStatus::Valid(vault) => {
                    let now = chrono::Local::now();
                    notes::ensure_example_day(&fs, &vault, now.date_naive(), now.time()).await?
                }
                other => {
                    anyhow::bail!("the vault just scaffolded at {vault_root:?} is {other:?}")
                }
            };
            anyhow::Ok(Some(FreshVault { example_day }))
        }
    });

    cx.spawn(async move |cx| {
        let open_result = async {
            let fresh_vault = scaffold.await?;
            let opened = cx
                .update(|cx| {
                    workspace::open_paths(
                        std::slice::from_ref(&vault_root),
                        app_state.clone(),
                        workspace::OpenOptions::default(),
                        cx,
                    )
                })
                .await?;
            if let Some(fresh_vault) = fresh_vault {
                let welcome_path = vault_root.join(vault::WELCOME_FILE);
                let workspace = opened.workspace.downgrade();
                opened.window.update(cx, |_, window, cx| {
                    cx.spawn_in(window, async move |_, cx| {
                        open_abs_path_as_preview(workspace.clone(), welcome_path, cx).await?;
                        // Opened last so it is the active tab; the rendered
                        // welcome stays one tab behind it.
                        if let Some(example_day) = fresh_vault.example_day {
                            workspace
                                .update_in(cx, |workspace, window, cx| {
                                    workspace.open_abs_path(
                                        example_day,
                                        OpenOptions {
                                            visible: Some(OpenVisible::All),
                                            ..Default::default()
                                        },
                                        window,
                                        cx,
                                    )
                                })?
                                .await?;
                        }
                        anyhow::Ok(())
                    })
                    .detach_and_log_err(cx);
                })?;
            }
            anyhow::Ok(())
        }
        .await;

        if let Err(error) = open_result {
            log::error!(
                "Thock: couldn't open the default vault, falling back to an empty workspace: {error:?}"
            );
            cx.update(|cx| workspace::open_new(Default::default(), app_state, cx, |_, _, _| {}))
                .await?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn hides_inherited_zed_actions_from_the_command_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            command_palette_hooks::init(cx);
            hide_inherited_zed_actions(cx);

            let filter = CommandPaletteFilter::try_global(cx)
                .expect("command palette filter global should be set by init");

            assert!(
                filter.is_hidden(&zed_actions::feedback::FileBugReport),
                "actions in hidden namespaces should be hidden"
            );
            assert!(filter.is_hidden(&workspace::welcome::ShowWelcome));

            assert!(
                !filter.is_hidden(&routines_panel::OpenToday),
                "Thock actions should stay visible"
            );
        });
    }
}
