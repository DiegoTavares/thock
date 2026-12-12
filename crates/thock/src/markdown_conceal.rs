//! Concealed markup in the Markdown editor (specs V10 and V24). While the
//! cursor is elsewhere, a vault note's markup renders the way it would in
//! preview: heading markers, link syntax, `~~` and `**` delimiters, backticks
//! and HTML comments are folded away behind an invisible placeholder,
//! headings and link labels are coloured, struck text takes its line,
//! emphasis takes its weight and slant, a quoted line recedes, a task list's
//! `- [ ]` draws as a checkbox alone, a plain list bullet as a `•`, a `___`
//! line as a rule, and a journal entry's or a task's time takes its colour
//! (V43 §7.3). Putting the cursor on a line restores that whole line's source
//! (§4.2), except a bullet's or task's prefix, which stays drawn until the
//! cursor enters it (V49 §4.4). Folds and highlights live in the `DisplayMap`
//! and are display-only (§4.3); the two writes are the ones the user asks
//! for — ticking a task (by clicking its box or `thock::ToggleTask`) and
//! backspace at an item's text start dropping the whole prefix (V49 §4).
//! An empty line under the cursor carries a *Type / for formatting* hint
//! until the `/` menu has been learned or ignored (V49 §5.6).
//!
//! With conceal on, the note is also set in the vault's body face (V43
//! §7.1) through a text-style refinement, dropped again when the source is
//! shown, so the source reads in the editor's own font, and `#` and `##`
//! lines are drawn as replace blocks in the heading face (V43 §7.2) — two
//! rows for an H1, one for an H2 — that give way to the source line while
//! the cursor is on it.

use crate::ThockSettings;
use crate::markdown_syntax::{self, ConcealSpan, SpanKind};
use crate::markdown_text;
use crate::reminders::{
    ChipState, DayChanged, ReminderChip, ReminderClock, ReminderDay, ReminderSettings,
    carried_chip, is_reminder_note, load_reminder_settings, reminder_chip,
};
use crate::thock_theme::{on_accent_color, task_box};
use crate::vault::{Vault, VaultStatus};
use anyhow::Context as _;
use chrono::NaiveDate;
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use editor::actions::GoToDefinition;
use editor::display_map::{
    BlockContext, BlockId, BlockPlacement, BlockProperties, BlockStyle, Crease, CreaseId,
    CustomBlockId,
};
use editor::{Editor, EditorEvent, EditorMode, FoldPlaceholder, HighlightKey, Inlay};
use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Empty, Entity, FontFeatures, FontStyle,
    FontWeight, HighlightStyle, Hsla, ImageSource, InteractiveElement as _, IntoElement as _,
    MouseButton, ParentElement as _, Resource, RetainAllImageCache, SharedString, SharedUri,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, Subscription, Task,
    TaskExt as _, TextStyleRefinement, WeakEntity, Window, div, img, px,
};
use language::language_settings;
use multi_buffer::{
    Anchor, MultiBufferOffset, MultiBufferPoint, MultiBufferRow, MultiBufferSnapshot,
    ToOffset as _, ToPoint as _,
};
use project::{InlayId, Project, ProjectPath};
use serde::{Deserialize, Serialize};
use settings::{Settings as _, SettingsStore};
use std::any::TypeId;
use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thock_sync_core::{MirrorLine, ReminderConfig, parse_note};
use ui::prelude::FluentBuilder as _;
use ui::{ActiveTheme as _, Color, Icon, IconName, IconSize};
use util::ResultExt as _;
use util::paths::PathStyle;
use util::rel_path::{RelPath, RelPathBuf};
use workspace::Workspace;

gpui::actions!(
    thock,
    [
        /// Shows or hides the Markdown markup in the current note.
        ToggleMarkdownSource,
        /// Ticks or unticks the task on this line.
        ToggleTask,
        /// Shows or hides the email view on a synced email note.
        ToggleEmailView,
        /// Collapses or expands the email reply under the cursor.
        ToggleMessage,
        /// Moves to the next reply in an email note.
        NextMessage,
        /// Moves to the previous reply in an email note.
        PreviousMessage
    ]
);

const REPARSE_DEBOUNCE: Duration = Duration::from_millis(50);

/// Tags the conceal folds so removal never touches the user's own folds and
/// theirs never diff as ours (§10.2).
struct ConcealFoldTag;

fn fold_type_tag() -> TypeId {
    TypeId::of::<ConcealFoldTag>()
}

/// Tags the email view's reply and quote folds (V16 §5.3). A separate tag
/// from `ConcealFoldTag` so the conceal diff never removes a collapsed reply
/// and the reveal rule never pops one open.
struct EmailFoldTag;

fn email_fold_type_tag() -> TypeId {
    TypeId::of::<EmailFoldTag>()
}

/// A scanned span re-anchored into the buffer so it survives edits between
/// reparses.
struct AnchorSpan {
    range: Range<Anchor>,
    kind: SpanKind,
}

/// One message's crease geometry, anchored (V16 §5.3).
struct MessageAnchors {
    header_start: Anchor,
    body: Range<Anchor>,
}

/// The email-view half of the plan: present only when the buffer parses as
/// an email note and the view is enabled.
struct EmailAnchors {
    messages: Vec<MessageAnchors>,
    quotes: Vec<Range<Anchor>>,
}

/// What the addon knows about the buffer's vault at install time.
#[derive(Clone, Default)]
pub struct ConcealSettings {
    pub conceal: bool,
    pub email_view: bool,
    /// The connected Google account, for the own-reply tint (V16 §6).
    pub account: Option<String>,
    /// The vault's images folder, which a bare `images/x.png` resolves
    /// against the root rather than the note (V39 §4.3).
    pub images_dir: String,
    /// Where the note sits for reminders, or `None` where a token is text
    /// (V45 §4.2).
    pub reminder_note: Option<ReminderNote>,
}

/// A note that can hold reminders: its vault-relative path and how the vault
/// reads them.
#[derive(Clone)]
pub struct ReminderNote {
    pub path: String,
    pub config: ReminderConfig,
    /// Where `.thock/reminders.toml` is read from, for the vault's heading
    /// names.
    pub vault_root: PathBuf,
}

/// One `#` or `##` line drawn as a block (V43 §7.2): the line it stands on,
/// its level and text, and the blocks drawn for it — the replace block
/// while the cursor is elsewhere, or the one-row spacer that keeps an H1's
/// height while its source shows.
struct HeadingEntry {
    /// The start of the heading's text. Line boundaries are taken fresh
    /// from its row each pass, since anchors on them drift onto a
    /// neighbouring line when a newline is typed at either end.
    start: Anchor,
    level: u8,
    text: String,
    /// The heading follows a `___` rule with only blank lines between. The
    /// rule already sets the section apart, so an H1 there takes no row of
    /// breathing room above it.
    after_rule: bool,
    /// The list items under it when this is the agents' section heading
    /// (V58 §4.2), which is drawn as a rule over a small label instead.
    agent_items: Option<usize>,
    /// False once the heading is gone from the plan; the entry stays only
    /// until its blocks are removed.
    live: bool,
    block: Option<CustomBlockId>,
    spacer: Option<CustomBlockId>,
    /// The row the blocks were drawn on; they are redrawn once the heading
    /// moves off it.
    drawn_on: Option<u32>,
}

/// One image line's picture: the line it sits under, what it points at, and
/// the block drawn for it (V39 §5.5).
struct ImageEntry {
    /// The start of the line's `src`, which pins the block's row through
    /// edits elsewhere in the note.
    line: Anchor,
    src: String,
    /// The picture once `src` resolves to a file in the vault or a remote
    /// URL; `None` when it points nowhere, which the folded tail says.
    resource: Option<Resource>,
    block: Option<CustomBlockId>,
}

pub struct MarkdownConcealAddon {
    enabled: bool,
    email_enabled: bool,
    account: Option<String>,
    images_dir: String,
    reminder_note: Option<ReminderNote>,
    spans: Vec<AnchorSpan>,
    email: Option<EmailAnchors>,
    images: Vec<ImageEntry>,
    headings: Vec<HeadingEntry>,
    /// The heading `note_today` writes under, from the Agents Routine's
    /// `bridge.toml` (V58 §4.1).
    agents_heading: String,
    /// The agents' section heading's text start and its list items, when the
    /// note has one.
    agent_section: Option<(Anchor, usize)>,
    /// Decoded pictures, kept for the editor's lifetime so scrolling past
    /// the same image never decodes it twice.
    image_cache: Entity<RetainAllImageCache>,
    crease_ids: Vec<CreaseId>,
    /// The collapsed-by-default state is imposed once per open (V16 §5.3);
    /// after that the user's toggles are law.
    default_folds_applied: bool,
    /// Set when `apply_folds` notifies the editor, so the self-observe below
    /// can skip the echo of its own write rather than re-entering.
    self_applied: bool,
    /// The last repair `apply_folds` tried and the fold map did not take.
    last_attempt: Option<ApplyAttempt>,
    /// The kind each chip fold (a reminder, a task's time) was drawn with, by
    /// range. A closed chip can carry the same label as an open one
    /// (*Today*, `09:00`), so the fold diff compares the whole kind. Anchored,
    /// so an edit above a chip doesn't make it look redrawn and refold it.
    drawn_chips: Vec<(Range<Anchor>, SpanKind)>,
    /// Whether the wrap overrides were last set for the body face; `None`
    /// until first set. Settings changes only touch the wrap when the face
    /// switches on or off, so a soft-wrap toggle survives a theme change.
    wrap_set_for_body_face: Option<bool>,
    reparse: Task<()>,
    /// The row the formatting hint is drawn on, if any.
    hint_row: Option<u32>,
    /// The row the hint was last drawn on, so coming back to it — or typing
    /// on it and deleting again — is not a new sighting.
    last_hint_row: Option<u32>,
    _subscriptions: Vec<Subscription>,
}

/// One repair pass of `apply_folds`: the folds it removed and the ones it
/// added. If the identical repair comes back around, the previous one did not
/// land in the fold map, and repeating it can only spin.
#[derive(PartialEq)]
struct ApplyAttempt {
    stale: Vec<Range<MultiBufferOffset>>,
    new: Vec<(Range<MultiBufferOffset>, SpanKind)>,
    restored_impostors: Vec<Range<MultiBufferOffset>>,
}

impl editor::Addon for MarkdownConcealAddon {
    fn extend_key_context(&self, key_context: &mut gpui::KeyContext, _: &App) {
        key_context.add("ThockMarkdownConceal");
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }

    fn to_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| register(editor, cx))
        .detach();
    load_slash_hint(cx);
}

/// Installs the addon on editors where conceal applies: a full, writable,
/// singleton editor over a `.md` file that lives under a Thock vault root
/// (§4.4). Every other editor — a README in a code repo, pickers, minimaps —
/// is left exactly as it is today.
fn register(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full()
        || matches!(editor.mode(), EditorMode::Minimap { .. })
        || editor.read_only(cx)
    {
        return;
    }
    if let Some(settings) = vault_markdown_settings(editor, cx) {
        install(editor, settings, cx);
        return;
    }
    // The buffer may acquire a qualifying file later — an untitled buffer
    // saved as `note.md` into a vault, or a file renamed to `.md` — so retry
    // the file gate whenever the file handle changes.
    cx.subscribe(&cx.entity(), |editor, _, event: &EditorEvent, cx| {
        if !matches!(event, EditorEvent::FileHandleChanged) {
            return;
        }
        if editor.addon::<MarkdownConcealAddon>().is_some() {
            return;
        }
        if let Some(settings) = vault_markdown_settings(editor, cx) {
            install(editor, settings, cx);
        }
    })
    .detach();
}

/// Whether the editor's buffer is a `.md` file under a Thock vault root,
/// returning the vault's markdown settings when it is. The account read is
/// blocking config I/O, same as the sync services' reloads — done once per
/// qualifying editor, and only when the email view could use it.
fn vault_markdown_settings(editor: &Editor, cx: &App) -> Option<ConcealSettings> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?;
    if file.path().extension() != Some("md") {
        return None;
    }
    let file = project::File::from_dyn(Some(file))?;
    let vault_root = file.worktree.read(cx).abs_path();
    match Vault::detect(&vault_root) {
        VaultStatus::Valid(vault) => {
            let email_view = vault.config.markdown.email_view;
            let account = email_view
                .then(|| {
                    crate::google_auth::resolve_google_settings(
                        &vault_root,
                        crate::gmail::GMAIL_CONFIG_FILE,
                    )
                    .account
                })
                .flatten();
            let path = file.path.as_unix_str().to_string();
            let reminder_note = is_reminder_note(&vault, &path).then(|| ReminderNote {
                path,
                config: ReminderSettings::default().reminder_config(&vault),
                vault_root: vault_root.to_path_buf(),
            });
            Some(ConcealSettings {
                conceal: vault.config.markdown.conceal,
                email_view,
                account,
                images_dir: vault.config.images.dir,
                reminder_note,
            })
        }
        _ => None,
    }
}

/// Installs the addon and its subscriptions on an editor that passed the
/// vault gate. Split from `register` so tests can drive an editor without a
/// vault on the real filesystem.
fn install(editor: &mut Editor, settings: ConcealSettings, cx: &mut Context<Editor>) {
    let mut subscriptions = Vec::new();
    subscriptions.push(cx.subscribe(
        &cx.entity(),
        |editor, _, event: &EditorEvent, cx| match event {
            EditorEvent::BufferEdited => {
                schedule_reparse(editor, cx);
                update_hint(editor, cx);
            }
            EditorEvent::SelectionsChanged { .. } => {
                apply_folds(editor, cx);
                apply_heading_blocks(editor, cx);
                update_hint(editor, cx);
            }
            _ => {}
        },
    ));
    // A user fold operation (`unfold_at`, `zR`, a gutter click) sweeps
    // intersecting conceal folds away with it and notifies the editor —
    // the display map itself never notifies. Heal on the editor's own
    // notify rather than waiting for the next cursor move.
    //
    // `apply_folds` notifies whenever it changes a fold, and this observer
    // watches the very editor it notified, so the echo has to be dropped
    // here: without that, a pass that doesn't reach a fixed point re-enters
    // itself forever and pins the main thread inside `flush_effects`.
    // Swallowing an echo can at worst delay one heal to the next cursor
    // move, which is invisible; not swallowing it freezes the app.
    subscriptions.push(cx.observe(&cx.entity(), |editor, _, cx| {
        if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>()
            && std::mem::take(&mut addon.self_applied)
        {
            return;
        }
        apply_folds(editor, cx);
        apply_heading_blocks(editor, cx);
    }));
    // Chips say *Today* and *Tomorrow*, so they relabel when the day turns.
    let reminder_day = ReminderDay::global(cx);
    subscriptions.push(
        cx.subscribe(&reminder_day, |editor, _, _: &DayChanged, cx| {
            schedule_reparse(editor, cx)
        }),
    );
    // Highlight styles capture theme colours, so a theme change needs a
    // re-apply to pick up the new palette; the body face is a setting too.
    // Heading blocks read their face at render time, so they follow on
    // their own.
    subscriptions.push(cx.observe_global::<SettingsStore>(|editor, cx| {
        apply_highlights(editor, cx);
        apply_body_font(editor, cx);
    }));

    let editor_handle = cx.weak_entity();
    subscriptions.push(
        editor.register_action::<ToggleMarkdownSource>(move |_, _, cx| {
            editor_handle
                .update(cx, |editor, cx| toggle(editor, cx))
                .ok();
        }),
    );
    let editor_handle = cx.weak_entity();
    subscriptions.push(editor.register_action::<ToggleTask>(move |_, window, cx| {
        let toggled = editor_handle
            .update(cx, |editor, cx| {
                toggle_tasks_under_selections(editor, window, cx)
            })
            .unwrap_or(false);
        // `cmd-enter` stays `NewlineBelow` off a task line.
        if !toggled {
            cx.propagate();
        }
    }));
    let editor_handle = cx.weak_entity();
    subscriptions.push(editor.register_action::<editor::actions::Backspace>(
        move |_, window, cx| {
            let removed = editor_handle
                .update(cx, |editor, cx| remove_list_prefix(editor, window, cx))
                .unwrap_or(false);
            if !removed {
                cx.propagate();
            }
        },
    ));
    // Registered before the built-in `go_to_definition` (custom editor
    // actions are installed first at paint), so this listener sees the
    // action first and propagates it when the cursor isn't on a wikilink.
    let editor_handle = cx.weak_entity();
    subscriptions.push(
        editor.register_action::<GoToDefinition>(move |_, window, cx| {
            go_to_wikilink(&editor_handle, window, cx)
        }),
    );
    let editor_handle = cx.weak_entity();
    subscriptions.push(editor.register_action::<ToggleEmailView>(move |_, _, cx| {
        editor_handle
            .update(cx, |editor, cx| toggle_email_view(editor, cx))
            .ok();
    }));
    let editor_handle = cx.weak_entity();
    subscriptions.push(editor.register_action::<ToggleMessage>(move |_, _, cx| {
        editor_handle
            .update(cx, |editor, cx| toggle_message(editor, cx))
            .ok();
    }));
    let editor_handle = cx.weak_entity();
    subscriptions.push(editor.register_action::<NextMessage>(move |_, window, cx| {
        editor_handle
            .update(cx, |editor, cx| move_to_message(editor, true, window, cx))
            .ok();
    }));
    let editor_handle = cx.weak_entity();
    subscriptions.push(
        editor.register_action::<PreviousMessage>(move |_, window, cx| {
            editor_handle
                .update(cx, |editor, cx| move_to_message(editor, false, window, cx))
                .ok();
        }),
    );

    editor.register_addon(MarkdownConcealAddon {
        enabled: settings.conceal,
        email_enabled: settings.email_view,
        account: settings.account,
        images_dir: settings.images_dir,
        reminder_note: settings.reminder_note,
        spans: Vec::new(),
        email: None,
        images: Vec::new(),
        headings: Vec::new(),
        agents_heading: thock_bridge::DEFAULT_TODAY_HEADING.to_string(),
        agent_section: None,
        image_cache: RetainAllImageCache::new(cx),
        crease_ids: Vec::new(),
        default_folds_applied: false,
        self_applied: false,
        last_attempt: None,
        drawn_chips: Vec::new(),
        wrap_set_for_body_face: None,
        reparse: Task::ready(()),
        hint_row: None,
        last_hint_row: None,
        _subscriptions: subscriptions,
    });
    apply_body_font(editor, cx);
    schedule_reparse(editor, cx);
    load_reminder_headings(editor, cx);
    load_agents_heading(editor, cx);
}

/// Follows the heading `note_today` writes under (V58 §4.1): the running
/// Agents service's, on each of its changes, or `bridge.toml` read once when
/// no service runs. The default stands until then, and when the file can't
/// be read.
fn load_agents_heading(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(project) = editor.project().cloned() else {
        return;
    };
    if let Some(service) = crate::bridge_service::service_for_project(&project, cx) {
        let subscription = cx.observe(&service, |editor, service, cx| {
            let heading = service.read(cx).today_heading().to_string();
            set_agents_heading(editor, heading, cx);
        });
        let heading = service.read(cx).today_heading().to_string();
        if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
            addon._subscriptions.push(subscription);
        }
        set_agents_heading(editor, heading, cx);
        return;
    }
    let Some(vault_root) = editor
        .buffer()
        .read(cx)
        .as_singleton()
        .and_then(|buffer| project::File::from_dyn(buffer.read(cx).file()))
        .map(|file| file.worktree.read(cx).abs_path())
    else {
        return;
    };
    let fs = project.read(cx).fs().clone();
    cx.spawn(async move |editor, cx| {
        let path = vault_root.join(crate::bridge_service::BRIDGE_CONFIG_PATH);
        // A vault without the Agents Routine has no file; the default stands.
        let Ok(raw) = fs.load(&path).await else {
            return;
        };
        let Some(config) = thock_bridge::BridgeConfig::parse(&raw).log_err() else {
            return;
        };
        editor
            .update(cx, |editor, cx| {
                set_agents_heading(editor, config.today_heading, cx)
            })
            .log_err();
    })
    .detach();
}

fn set_agents_heading(editor: &mut Editor, heading: String, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() else {
        return;
    };
    if addon.agents_heading == heading {
        return;
    }
    addon.agents_heading = heading;
    schedule_reparse(editor, cx);
}

/// Reads the vault's day-section names from `.thock/reminders.toml`, which
/// tell a mirror line from a home line (V45 §7.1), and reparses with them.
/// The defaults stand until then, and when the file can't be read.
fn load_reminder_headings(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(vault_root) = editor
        .addon::<MarkdownConcealAddon>()
        .and_then(|addon| Some(addon.reminder_note.as_ref()?.vault_root.clone()))
    else {
        return;
    };
    let Some(project) = editor.project().cloned() else {
        return;
    };
    let observed =
        crate::reminder_service::observe_settings(&project, cx, |editor, settings, cx| {
            set_reminder_headings(editor, settings, cx)
        });
    if let Some(settings) = observed {
        set_reminder_headings(editor, &settings, cx);
        return;
    }
    let fs = project.read(cx).fs().clone();
    cx.spawn(async move |editor, cx| {
        let Some(settings) = load_reminder_settings(&fs, &vault_root).await.log_err() else {
            return;
        };
        editor
            .update(cx, |editor, cx| {
                set_reminder_headings(editor, &settings, cx)
            })
            .log_err();
    })
    .detach();
}

fn set_reminder_headings(
    editor: &mut Editor,
    settings: &ReminderSettings,
    cx: &mut Context<Editor>,
) {
    if let Some(note) = editor
        .addon_mut::<MarkdownConcealAddon>()
        .and_then(|addon| addon.reminder_note.as_mut())
    {
        note.config.day_headings = settings.day_headings.clone();
    }
    schedule_reparse(editor, cx);
}

/// Sets the note in the body face from settings with lining numerals while
/// concealed, and lets the editor's own font through otherwise, so showing
/// the source is unmistakable (V43 §7.1). A column count means nothing in a
/// proportional face: the wrap guide is measured in spaces and the wrap
/// itself in `m`s, so they land in different places. While the body face is
/// on, the note wraps at the editor width and shows no guide; the source
/// view gets the user's wrap settings back. The wrap is only reset when the
/// face switches on or off, so the user's own wrap toggle outlives unrelated
/// settings changes.
fn apply_body_font(editor: &mut Editor, cx: &mut Context<Editor>) {
    let family = body_font(editor, cx);
    let body_face_on = family.is_some();
    let refinement = match family {
        Some(family) => TextStyleRefinement {
            font_family: Some(family),
            font_features: Some(FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))),
            ..Default::default()
        },
        None => TextStyleRefinement::default(),
    };
    editor.set_text_style_refinement(refinement);

    let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() else {
        return;
    };
    if addon.wrap_set_for_body_face == Some(body_face_on) {
        cx.notify();
        return;
    }
    addon.wrap_set_for_body_face = Some(body_face_on);
    if body_face_on {
        editor.set_soft_wrap_mode_override(Some(language_settings::SoftWrap::EditorWidth), cx);
        editor.set_show_wrap_guides_override(Some(false), cx);
    } else {
        editor.set_soft_wrap_mode_override(None, cx);
        editor.set_show_wrap_guides_override(None, cx);
    }
}

/// The family the note's body is set in right now: the settings' face while
/// concealed, otherwise `None` for the editor's own.
fn body_font(editor: &Editor, cx: &App) -> Option<SharedString> {
    let addon = editor.addon::<MarkdownConcealAddon>()?;
    addon
        .enabled
        .then(|| ThockSettings::get_global(cx).body_family())
        .flatten()
}

/// Makes `[[wikilinks]]` act like code references: go-to-definition with the
/// newest cursor on one opens the linked note, and on an image line opens
/// the picture in the image viewer (V39 §5.6). Anywhere else the action
/// propagates to the built-in handler, so nothing changes for it. A link
/// whose target doesn't resolve does nothing — no file is created.
fn go_to_wikilink(editor: &WeakEntity<Editor>, window: &mut Window, cx: &mut App) {
    let Some(editor) = editor.upgrade() else {
        cx.propagate();
        return;
    };
    // Outer `None`: the cursor isn't on a link — fall through to the
    // built-in. Inner `None`: a link that doesn't resolve — swallow.
    let destination = editor.update(cx, |editor, cx| {
        let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
        let offset = editor
            .selections
            .newest_anchor()
            .head()
            .to_offset(&buffer_snapshot);
        let text = buffer_snapshot.text();
        if let Some(reference) = markdown_syntax::wikilink_at(&text, offset.0) {
            let target = text.get(reference.target)?;
            return Some(wikilink_destination(editor, target, cx));
        }
        let image = markdown_syntax::image_at(&text, offset.0)?;
        let src = text.get(image.src)?;
        Some(image_destination(editor, src, cx))
    });
    match destination {
        None => cx.propagate(),
        Some(None) => {}
        Some(Some((workspace, project_path))) => {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.open_path(project_path, None, true, window, cx)
                })
                .detach_and_log_err(cx);
        }
    }
}

/// The workspace and project path a wikilink target opens, resolved against
/// the buffer's worktree snapshot — in memory, no disk IO.
fn wikilink_destination(
    editor: &Editor,
    target: &str,
    cx: &App,
) -> Option<(Entity<Workspace>, ProjectPath)> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = project::File::from_dyn(buffer.read(cx).file())?;
    let worktree = file.worktree.read(cx);
    let path = resolve_wikilink_target(
        target,
        worktree.files(false, 0).map(|entry| entry.path.as_ref()),
    )?;
    let project_path = ProjectPath {
        worktree_id: worktree.id(),
        path: path.into(),
    };
    Some((editor.workspace()?, project_path))
}

/// The workspace and project path an image line's picture opens, when it
/// is a file in the vault; a remote or missing picture opens nothing.
fn image_destination(
    editor: &Editor,
    src: &str,
    cx: &App,
) -> Option<(Entity<Workspace>, ProjectPath)> {
    let images_dir = editor.addon::<MarkdownConcealAddon>()?.images_dir.clone();
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = project::File::from_dyn(buffer.read(cx).file())?;
    let worktree = file.worktree.read(cx);
    let note_dir = file.path.parent().unwrap_or(RelPath::empty());
    let path = vault_image_path(src, note_dir, &images_dir)?;
    if !worktree.entry_for_path(&path)?.is_file() {
        return None;
    }
    let project_path = ProjectPath {
        worktree_id: worktree.id(),
        path: path.into(),
    };
    Some((editor.workspace()?, project_path))
}

/// Resolves a wikilink target against the vault's file list: an exact
/// vault-relative path (as written, or with `.md` appended) wins, otherwise
/// the first file anywhere in the vault the target names — Obsidian-style
/// basename linking.
pub(crate) fn resolve_wikilink_target<'a>(
    target: &str,
    files: impl Iterator<Item = &'a RelPath>,
) -> Option<&'a RelPath> {
    let exact = RelPath::new(Path::new(target), PathStyle::Unix)
        .ok()
        .map(Cow::into_owned);
    let with_extension = RelPath::new(Path::new(&format!("{target}.md")), PathStyle::Unix)
        .ok()
        .map(Cow::into_owned);
    let mut extension_match = None;
    let mut name_match = None;
    for path in files {
        if exact.as_deref() == Some(path) {
            return Some(path);
        }
        if extension_match.is_none() && with_extension.as_deref() == Some(path) {
            extension_match = Some(path);
        }
        // An extensionless target denotes a note, so a bare stem only
        // matches `.md` files; any other file stays reachable by writing
        // its full name with the extension (`[[scan.pdf]]`).
        if name_match.is_none()
            && (path.file_name() == Some(target)
                || (path.extension() == Some("md") && path.file_stem() == Some(target)))
        {
            name_match = Some(path);
        }
    }
    extension_match.or(name_match)
}

fn toggle(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() else {
        return;
    };
    addon.enabled = !addon.enabled;
    apply_body_font(editor, cx);
    apply_highlights(editor, cx);
    apply_folds(editor, cx);
    apply_image_blocks(editor, cx);
    apply_heading_blocks(editor, cx);
}

/// Rows a picture's block starts at before its size is known, and the most
/// it may take once it is (V39 §5.1).
const IMAGE_PLACEHOLDER_ROWS: u32 = 6;
const IMAGE_MAX_ROWS: u32 = 20;

/// Rebuilds the image entries from the span plan, keeping a block whose line
/// still shows the same `src`, and marks the tail of every image that points
/// nowhere so its placeholder can say so. Resolution reads the worktree
/// snapshot in memory, the way wikilinks resolve — no disk I/O.
fn refresh_images(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let note = editor.buffer().read(cx).as_singleton().and_then(|buffer| {
        let file = project::File::from_dyn(buffer.read(cx).file())?;
        Some((file.worktree.clone(), file.path.clone()))
    });
    let images_dir = addon.images_dir.clone();

    let sources: Vec<(Anchor, String)> = addon
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::ImageSource)
        .map(|span| {
            let src: String = buffer_snapshot.text_for_range(span.range.clone()).collect();
            (span.range.start, src)
        })
        .collect();

    let mut previous: Vec<ImageEntry> = Vec::new();
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        previous = std::mem::take(&mut addon.images);
    }
    let previous_keys: Vec<(MultiBufferOffset, String)> = previous
        .iter()
        .map(|entry| (entry.line.to_offset(&buffer_snapshot), entry.src.clone()))
        .collect();
    let mut carried: Vec<Option<ImageEntry>> = previous.into_iter().map(Some).collect();

    let images: Vec<ImageEntry> = sources
        .into_iter()
        .map(|(line, src)| {
            let key = (line.to_offset(&buffer_snapshot), src.clone());
            let kept = previous_keys
                .iter()
                .position(|previous| *previous == key)
                .and_then(|index| carried.get_mut(index).and_then(Option::take));
            match kept {
                Some(entry) => entry,
                None => {
                    let resource = note.as_ref().and_then(|(worktree, note_path)| {
                        image_resource(&src, note_path, &images_dir, worktree.read(cx))
                    });
                    ImageEntry {
                        line,
                        src,
                        resource,
                        block: None,
                    }
                }
            }
        })
        .collect();
    // Entries that found no line to live on keep their block only long
    // enough for `apply_image_blocks` to remove it.
    let orphaned: Vec<ImageEntry> = carried
        .into_iter()
        .flatten()
        .filter(|entry| entry.block.is_some())
        .map(|entry| ImageEntry {
            resource: None,
            ..entry
        })
        .collect();

    let missing_rows: Vec<u32> = images
        .iter()
        .filter(|entry| entry.resource.is_none())
        .map(|entry| entry.line.to_point(&buffer_snapshot).row)
        .collect();
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        for span in &mut addon.spans {
            if let SpanKind::ImageTail(_) = span.kind {
                let row = span.range.start.to_point(&buffer_snapshot).row;
                span.kind = SpanKind::ImageTail(!missing_rows.contains(&row));
            }
        }
        addon.images = images.into_iter().chain(orphaned).collect();
    }
}

/// Puts a block under every resolved image line that lacks one and removes
/// the blocks of lines that lost their picture, or every block when markdown
/// source is showing. Blocks are never persisted, so unlike folds (§10.1)
/// there is nothing to heal on reopen.
fn apply_image_blocks(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let enabled = addon.enabled;
    let cache = addon.image_cache.clone();
    let editor_handle = cx.weak_entity();
    let mut to_remove: HashSet<CustomBlockId> = HashSet::default();
    let mut to_insert: Vec<(usize, BlockProperties<Anchor>)> = Vec::new();
    for (index, entry) in addon.images.iter().enumerate() {
        match (&entry.resource, entry.block, enabled) {
            (Some(resource), None, true) => to_insert.push((
                index,
                image_block(
                    entry.line,
                    resource.clone(),
                    editor_handle.clone(),
                    cache.clone(),
                ),
            )),
            (None, Some(id), _) | (Some(_), Some(id), false) => {
                to_remove.insert(id);
            }
            _ => {}
        }
    }
    if to_remove.is_empty() && to_insert.is_empty() {
        return;
    }
    let inserted = editor.insert_blocks(
        to_insert.iter().map(|(_, properties)| properties.clone()),
        None,
        cx,
    );
    if !to_remove.is_empty() {
        editor.remove_blocks(to_remove.clone(), None, cx);
    }
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        for ((index, _), id) in to_insert.into_iter().zip(inserted) {
            if let Some(entry) = addon.images.get_mut(index) {
                entry.block = Some(id);
            }
        }
        for entry in &mut addon.images {
            if entry.block.is_some_and(|id| to_remove.contains(&id)) {
                entry.block = None;
            }
        }
        // An orphaned entry only existed to have its block removed.
        addon
            .images
            .retain(|entry| entry.resource.is_some() || entry.block.is_some());
    }
    cx.notify();
}

fn image_block(
    line: Anchor,
    resource: Resource,
    editor: WeakEntity<Editor>,
    cache: Entity<RetainAllImageCache>,
) -> BlockProperties<Anchor> {
    BlockProperties {
        placement: BlockPlacement::Below(line),
        height: Some(IMAGE_PLACEHOLDER_ROWS),
        style: BlockStyle::Flex,
        priority: 0,
        render: Arc::new(move |block| render_image_block(&resource, &editor, &cache, block)),
    }
}

/// Draws a picture scaled to the text width and at most `IMAGE_MAX_ROWS`
/// tall, aligned with the line's own text. The block's height is whole rows
/// and is only known once the image has decoded, so the first paint asks the
/// editor to resize it; a picture that cannot be decoded takes one row and
/// says so.
fn render_image_block(
    resource: &Resource,
    editor: &WeakEntity<Editor>,
    cache: &Entity<RetainAllImageCache>,
    block: &mut BlockContext,
) -> AnyElement {
    let line_height = block.line_height;
    let anchor_x = block.anchor_x;
    let available = (block.max_width - anchor_x).max(px(1.));
    let current_rows = block.height;
    let block_id = block.block_id;
    let muted = block.app.theme().colors().text_muted;
    let window: &mut Window = block.window;
    let app: &mut App = block.app;
    let loaded = cache.update(app, |cache, cx| cache.load(resource, window, cx));

    let (content, rows): (AnyElement, u32) = match loaded {
        None => (Empty.into_any_element(), current_rows),
        Some(Err(_)) => (
            div()
                .text_color(muted)
                .child("Image could not be shown")
                .into_any_element(),
            1,
        ),
        Some(Ok(image)) => {
            let size = image.size(0);
            let width = px(size.width.0.max(1) as f32);
            let height = px(size.height.0.max(1) as f32);
            let max_height = line_height * IMAGE_MAX_ROWS as f32;
            let scale = (available / width).min(max_height / height).min(1.0);
            let (width, height) = (width * scale, height * scale);
            let rows = ((height / line_height).ceil() as u32).max(1);
            (
                img(ImageSource::Resource(resource.clone()))
                    .image_cache(cache)
                    .w(width)
                    .h(height)
                    .rounded_sm()
                    .into_any_element(),
                rows,
            )
        }
    };

    if rows != current_rows
        && let BlockId::Custom(id) = block_id
    {
        let editor = editor.clone();
        app.defer(move |cx| {
            editor
                .update(cx, |editor, cx| {
                    editor.resize_blocks(HashMap::from_iter([(id, rows)]), None, cx)
                })
                .ok();
        });
    }

    div()
        .h(line_height * current_rows as f32)
        .w_full()
        .pl(anchor_x)
        .flex()
        .items_start()
        .child(content)
        .into_any_element()
}

/// Rebuilds the heading entries from the span plan, keeping the blocks of a
/// heading whose line still shows the same text at the same level.
fn refresh_headings(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let rule_rows: HashSet<u32> = addon
        .spans
        .iter()
        .filter(|span| span.kind == SpanKind::Rule)
        .map(|span| span.range.start.to_point(&buffer_snapshot).row)
        .collect();
    let agent_section = addon
        .agent_section
        .map(|(start, items)| (start.to_offset(&buffer_snapshot), items));
    let found: Vec<(Anchor, u8, String, bool, Option<usize>)> = addon
        .spans
        .iter()
        .filter_map(|span| match span.kind {
            SpanKind::Heading(level @ (1 | 2)) => {
                let text: String = buffer_snapshot.text_for_range(span.range.clone()).collect();
                let row = span.range.start.to_point(&buffer_snapshot).row;
                let after_rule = follows_rule(row, &rule_rows, &buffer_snapshot);
                let start = span.range.start.to_offset(&buffer_snapshot);
                let agent_items = agent_section
                    .filter(|(heading, _)| *heading == start)
                    .map(|(_, items)| items);
                Some((span.range.start, level, text, after_rule, agent_items))
            }
            _ => None,
        })
        .collect();

    let mut previous: Vec<HeadingEntry> = Vec::new();
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        previous = std::mem::take(&mut addon.headings);
    }
    let previous_keys: Vec<(MultiBufferOffset, u8, String, bool, Option<usize>)> = previous
        .iter()
        .map(|entry| {
            (
                entry.start.to_offset(&buffer_snapshot),
                entry.level,
                entry.text.clone(),
                entry.after_rule,
                entry.agent_items,
            )
        })
        .collect();
    let mut carried: Vec<Option<HeadingEntry>> = previous.into_iter().map(Some).collect();
    let headings: Vec<HeadingEntry> = found
        .into_iter()
        .map(|(start, level, text, after_rule, agent_items)| {
            let key = (
                start.to_offset(&buffer_snapshot),
                level,
                text.clone(),
                after_rule,
                agent_items,
            );
            let kept = previous_keys
                .iter()
                .position(|previous| *previous == key)
                .and_then(|index| carried.get_mut(index).and_then(Option::take));
            kept.unwrap_or(HeadingEntry {
                start,
                level,
                text,
                after_rule,
                agent_items,
                live: true,
                block: None,
                spacer: None,
                drawn_on: None,
            })
        })
        .collect();
    // An entry that lost its line keeps its blocks only long enough for
    // `apply_heading_blocks` to remove them.
    let orphaned = carried
        .into_iter()
        .flatten()
        .filter(|entry| entry.block.is_some() || entry.spacer.is_some())
        .map(|entry| HeadingEntry {
            live: false,
            ..entry
        });
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.headings = headings.into_iter().chain(orphaned).collect();
    }
}

/// Which of a heading's two blocks an insertion is for.
#[derive(Clone, Copy)]
enum HeadingBlock {
    Replace,
    Spacer,
}

/// Draws every H1 and H2 the cursor is not on as a replace block, and
/// keeps a one-row spacer above a revealed H1 so its height never changes
/// (V43 §7.2); removes every block when the source is showing. A user fold
/// operation (`unfold_all`, `zR`, a restored fold) sweeps intersecting
/// replace blocks away with the folds, so a block the map no longer holds
/// counts as missing and is drawn again, the way the folds heal (§10.2).
/// Blocks of a heading that moved to another row are drawn again there.
fn apply_heading_blocks(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let enabled = addon.enabled;
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let display_snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
    let still_held = |id: Option<CustomBlockId>| {
        id.filter(|id| {
            display_snapshot
                .block_for_id(BlockId::Custom(*id))
                .is_some()
        })
    };
    let revealed = revealed_rows(editor, &buffer_snapshot);
    let project = editor.project().cloned();
    let workspace = editor.workspace().map(|workspace| workspace.downgrade());
    let mut to_remove: HashSet<CustomBlockId> = HashSet::default();
    let mut to_insert: Vec<(usize, HeadingBlock, u32, BlockProperties<Anchor>)> = Vec::new();
    let mut swept: Vec<(usize, HeadingBlock)> = Vec::new();
    for (index, entry) in addon.headings.iter().enumerate() {
        let row = entry.start.to_point(&buffer_snapshot).row;
        let is_revealed = revealed
            .iter()
            .any(|&(first, last)| row >= first && row <= last);
        let want_block = enabled && entry.live && !is_revealed;
        let want_spacer = enabled && entry.live && is_revealed && entry.rows() > 1;
        let mut block = still_held(entry.block);
        if entry.block.is_some() && block.is_none() {
            swept.push((index, HeadingBlock::Replace));
        }
        let mut spacer = still_held(entry.spacer);
        if entry.spacer.is_some() && spacer.is_none() {
            swept.push((index, HeadingBlock::Spacer));
        }
        if entry.drawn_on != Some(row) {
            to_remove.extend(block.take());
            to_remove.extend(spacer.take());
        }
        let line = line_range(row, &buffer_snapshot);
        match (block, want_block) {
            (Some(id), false) => {
                to_remove.insert(id);
            }
            (None, true) => to_insert.push((
                index,
                HeadingBlock::Replace,
                row,
                heading_block(entry, line.clone(), project.clone(), workspace.clone()),
            )),
            _ => {}
        }
        match (spacer, want_spacer) {
            (Some(id), false) => {
                to_remove.insert(id);
            }
            (None, true) => {
                to_insert.push((index, HeadingBlock::Spacer, row, spacer_block(line.start)))
            }
            _ => {}
        }
    }
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        for (index, which) in swept {
            if let Some(entry) = addon.headings.get_mut(index) {
                match which {
                    HeadingBlock::Replace => entry.block = None,
                    HeadingBlock::Spacer => entry.spacer = None,
                }
            }
        }
    }
    if to_remove.is_empty() && to_insert.is_empty() {
        if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
            addon
                .headings
                .retain(|entry| entry.live || entry.block.is_some() || entry.spacer.is_some());
        }
        return;
    }
    let inserted = editor.insert_blocks(
        to_insert
            .iter()
            .map(|(_, _, _, properties)| properties.clone()),
        None,
        cx,
    );
    if !to_remove.is_empty() {
        editor.remove_blocks(to_remove.clone(), None, cx);
    }
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        for ((index, which, row, _), id) in to_insert.into_iter().zip(inserted) {
            if let Some(entry) = addon.headings.get_mut(index) {
                entry.drawn_on = Some(row);
                match which {
                    HeadingBlock::Replace => entry.block = Some(id),
                    HeadingBlock::Spacer => entry.spacer = Some(id),
                }
            }
        }
        for entry in &mut addon.headings {
            if entry.block.is_some_and(|id| to_remove.contains(&id)) {
                entry.block = None;
            }
            if entry.spacer.is_some_and(|id| to_remove.contains(&id)) {
                entry.spacer = None;
            }
        }
        addon
            .headings
            .retain(|entry| entry.live || entry.block.is_some() || entry.spacer.is_some());
    }
    cx.notify();
}

impl HeadingEntry {
    /// Rows the heading's block takes (V43 §7.2): an H1's first row is
    /// breathing room above the text, and the agents' section's holds its
    /// rule (V58 §4.2), unless a rule just above already gives either.
    fn rows(&self) -> u32 {
        let tall = self.level == 1 || self.agent_items.is_some();
        if tall && !self.after_rule { 2 } else { 1 }
    }
}

/// Whether the line above `row`, past any blank lines, is a `___` rule.
fn follows_rule(row: u32, rule_rows: &HashSet<u32>, buffer_snapshot: &MultiBufferSnapshot) -> bool {
    (0..row)
        .rev()
        .find(|row| !buffer_snapshot.is_line_blank(MultiBufferRow(*row)))
        .is_some_and(|row| rule_rows.contains(&row))
}

/// The text of buffer row `row`, anchored inward so an edit at either end
/// never stretches it over a neighbouring line. A replace block needs a
/// range that spans more than one point or the display map drops it, which
/// a heading line always does.
fn line_range(row: u32, buffer_snapshot: &MultiBufferSnapshot) -> Range<Anchor> {
    let line_end = MultiBufferPoint::new(row, buffer_snapshot.line_len(MultiBufferRow(row)));
    buffer_snapshot.anchor_after(MultiBufferPoint::new(row, 0))
        ..buffer_snapshot.anchor_before(line_end)
}

fn heading_block(
    entry: &HeadingEntry,
    line: Range<Anchor>,
    project: Option<Entity<Project>>,
    workspace: Option<WeakEntity<Workspace>>,
) -> BlockProperties<Anchor> {
    let text = entry.text.clone();
    let level = entry.level;
    let render: Arc<dyn Fn(&mut BlockContext) -> AnyElement + Send + Sync> = match entry.agent_items
    {
        Some(items) => {
            let label = SharedString::from(format!("{} · {items}", text.to_uppercase()));
            let ruled = !entry.after_rule;
            Arc::new(move |block| render_agents_heading_block(&label, ruled, block))
        }
        None => Arc::new(move |block| {
            render_heading_block(&text, level, project.as_ref(), workspace.as_ref(), block)
        }),
    };
    BlockProperties {
        placement: BlockPlacement::Replace(line.start..=line.end),
        height: Some(entry.rows()),
        style: BlockStyle::Flex,
        priority: 0,
        render,
    }
}

/// The empty row above a revealed H1, so the lines below never jump.
fn spacer_block(line: Anchor) -> BlockProperties<Anchor> {
    BlockProperties {
        placement: BlockPlacement::Above(line),
        height: Some(1),
        style: BlockStyle::Flex,
        priority: 0,
        render: Arc::new(|_| Empty.into_any_element()),
    }
}

/// Draws a heading in the heading face at its level's size (§4.2), aligned
/// with the body text and coloured, weighted and slanted by the theme's
/// `title.hN` style — SemiBold for both when the theme says nothing, so an
/// H2 reads as the H1's face a size down. The face is read from settings here rather than
/// captured, so a settings change shows without rebuilding the blocks. The
/// text goes through `markdown_text`, so a link, `**strong**` or `` `code` ``
/// inside a heading looks the same as in a pane row.
fn render_heading_block(
    text: &str,
    level: u8,
    project: Option<&Entity<Project>>,
    workspace: Option<&WeakEntity<Workspace>>,
    block: &mut BlockContext,
) -> AnyElement {
    let line_height = block.line_height;
    let anchor_x = block.anchor_x;
    let rows = block.height;
    let rem_size = block.window.rem_size();
    let buffer_size = block.editor_style.text.font_size.to_pixels(rem_size);
    let scale = if level == 1 { 1.75 } else { 1.3 };
    let app: &mut App = block.app;
    let family = ThockSettings::get_global(app).heading_family();
    let style = heading_style(level, app);
    let italic = style.font_style == Some(FontStyle::Italic);
    let id = ElementId::Name(SharedString::from(format!("thock-heading-{}", text)));
    let content = match (project, workspace) {
        (Some(project), Some(workspace)) => {
            markdown_text::render_markdown_row(id, text, project, workspace, app)
        }
        _ => SharedString::from(text.to_string()).into_any_element(),
    };
    let line = div()
        .h(line_height)
        .flex()
        .items_center()
        .when_some(family, |this, family| this.font_family(family))
        .text_size(buffer_size * scale)
        .line_height(line_height)
        .font_weight(style.font_weight.unwrap_or(FontWeight::SEMIBOLD))
        .when(italic, |this| this.italic())
        .when_some(style.color, |this, color| this.text_color(color))
        .child(content);
    div()
        .h(line_height * rows as f32)
        .w_full()
        .pl(anchor_x)
        .flex()
        .flex_col()
        .justify_end()
        .child(line)
        .into_any_element()
}

/// Draws the agents' section heading as the head of a footer (V58 §4.2): a
/// hairline rule in its first row, unless a `___` just above already draws
/// one, and the heading's words with the item count, small and muted.
fn render_agents_heading_block(
    label: &SharedString,
    ruled: bool,
    block: &mut BlockContext,
) -> AnyElement {
    let line_height = block.line_height;
    let anchor_x = block.anchor_x;
    let rows = block.height;
    let rem_size = block.window.rem_size();
    let buffer_size = block.editor_style.text.font_size.to_pixels(rem_size);
    let colors = block.app.theme().colors();
    let rule = ruled.then(|| {
        div()
            .h(line_height)
            .flex()
            .items_center()
            .child(div().w_full().h(px(1.)).bg(colors.border_variant))
    });
    let line = div()
        .h(line_height)
        .flex()
        .items_center()
        .text_size(buffer_size * 0.75)
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_muted)
        .child(label.clone());
    div()
        .h(line_height * rows as f32)
        .w_full()
        .pl(anchor_x)
        .flex()
        .flex_col()
        .justify_end()
        .children(rule)
        .child(line)
        .into_any_element()
}

/// The picture an image line's `src` names: a remote URL as is, a vault
/// path only when the worktree has a file there.
fn image_resource(
    src: &str,
    note_path: &RelPath,
    images_dir: &str,
    worktree: &worktree::Worktree,
) -> Option<Resource> {
    if src.starts_with("http://") || src.starts_with("https://") {
        return Some(Resource::Uri(SharedUri::from(src.to_string())));
    }
    let note_dir = note_path.parent().unwrap_or(RelPath::empty());
    let path = vault_image_path(src, note_dir, images_dir)?;
    let entry = worktree.entry_for_path(&path)?;
    if !entry.is_file() {
        return None;
    }
    let absolute = worktree.abs_path().join(path.as_std_path());
    Some(Resource::Path(Arc::from(absolute.as_path())))
}

/// Where an image's `src` points inside the vault (V39 §4.3): a leading
/// slash or the images folder's own name means the vault root, anything else
/// is relative to the note. Percent-encoding is undone, `..` is walked, and a
/// path that climbs out of the vault, a remote URL or a `data:` URI is
/// `None`.
pub(crate) fn vault_image_path(
    src: &str,
    note_dir: &RelPath,
    images_dir: &str,
) -> Option<RelPathBuf> {
    if src.contains("://") || src.starts_with("data:") {
        return None;
    }
    let decoded = urlencoding::decode(src)
        .map(Cow::into_owned)
        .unwrap_or_else(|_| src.to_string());
    let (base, rest) = if let Some(rest) = decoded.strip_prefix(['/', '\\']) {
        ("", rest)
    } else if !images_dir.is_empty() && decoded.split(['/', '\\']).next() == Some(images_dir) {
        ("", decoded.as_str())
    } else {
        (note_dir.as_unix_str(), decoded.as_str())
    };
    let mut segments: Vec<&str> = base
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    for segment in rest.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        return None;
    }
    RelPath::new(Path::new(&segments.join("/")), PathStyle::Unix)
        .ok()
        .map(Cow::into_owned)
}

/// Turns the email view on or off for this buffer (V16 §4). Off removes the
/// reply/quote creases and every email fold; back on reimposes the default
/// collapsed state, as if the note were freshly opened.
fn toggle_email_view(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() else {
        return;
    };
    addon.email_enabled = !addon.email_enabled;
    if !addon.email_enabled {
        addon.email = None;
        addon.default_folds_applied = false;
        update_email_creases(editor, cx);
        remove_tagged_folds(editor, email_fold_type_tag(), cx);
    }
    // The fold diff is range-only, and the two modes give the same ranges
    // different placeholders (`## ` is a marker in one, a sender dot in the
    // other) — drop every conceal fold so the reparse re-applies them fresh.
    remove_tagged_folds(editor, fold_type_tag(), cx);
    schedule_reparse(editor, cx);
}

fn remove_tagged_folds(editor: &mut Editor, tag: TypeId, cx: &mut Context<Editor>) {
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let display_snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
    let ranges: Vec<Range<MultiBufferOffset>> = display_snapshot
        .folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len())
        .filter(|fold| fold.placeholder.type_tag == Some(tag))
        .map(|fold| {
            fold.range.start.to_offset(&buffer_snapshot)..fold.range.end.to_offset(&buffer_snapshot)
        })
        .collect();
    if !ranges.is_empty() {
        editor.display_map.update(cx, |map, cx| {
            map.remove_folds_with_type(ranges, tag, cx);
        });
        cx.notify();
    }
}

/// Collapses or expands the reply the cursor is on — header row or anywhere
/// in the body. Goes through the `DisplayMap` directly so a keyboard toggle
/// never enters fold persistence (V16 §5.3).
fn toggle_message(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let Some(email) = &addon.email else {
        return;
    };
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let cursor = editor
        .selections
        .newest_anchor()
        .head()
        .to_point(&buffer_snapshot);
    let Some((body, placeholder)) = email.messages.iter().find_map(|message| {
        let header_row = message.header_start.to_point(&buffer_snapshot).row;
        let end_row = message.body.end.to_point(&buffer_snapshot).row;
        (header_row..=end_row).contains(&cursor.row).then(|| {
            (
                message.body.start.to_offset(&buffer_snapshot)
                    ..message.body.end.to_offset(&buffer_snapshot),
                email_body_placeholder(&message.body, &buffer_snapshot),
            )
        })
    }) else {
        return;
    };
    let Some(placeholder) = placeholder else {
        return;
    };
    let display_snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
    // Match the whole-body fold exactly — a collapsed quote inside an
    // expanded reply is also an email fold in this range and must not read
    // as "the reply is folded".
    let already_folded = display_snapshot
        .folds_in_range(body.start..body.end)
        .any(|fold| {
            fold.placeholder.type_tag == Some(email_fold_type_tag())
                && fold.range.start.to_offset(&buffer_snapshot) == body.start
                && fold.range.end.to_offset(&buffer_snapshot) == body.end
        });
    // Removal sweeps every intersecting email fold, so a collapsed quote
    // inside the reply must be re-folded after the body expands.
    let nested: Vec<Range<MultiBufferOffset>> = display_snapshot
        .folds_in_range(body.start..body.end)
        .filter(|fold| fold.placeholder.type_tag == Some(email_fold_type_tag()))
        .map(|fold| {
            fold.range.start.to_offset(&buffer_snapshot)..fold.range.end.to_offset(&buffer_snapshot)
        })
        .filter(|range| *range != body)
        .collect();
    editor.display_map.update(cx, |map, cx| {
        if already_folded {
            map.remove_folds_with_type(vec![body.clone()], email_fold_type_tag(), cx);
            let requoted: Vec<Crease<MultiBufferOffset>> = nested
                .into_iter()
                .map(|range| Crease::simple(range, quote_placeholder()))
                .collect();
            if !requoted.is_empty() {
                map.fold(requoted, cx);
            }
        } else {
            map.fold(vec![Crease::simple(body, placeholder)], cx);
        }
    });
    cx.notify();
}

/// Moves the cursor to the next or previous message header (V16 §5.5).
fn move_to_message(
    editor: &mut Editor,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let Some(email) = &addon.email else {
        return;
    };
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let cursor_row = editor
        .selections
        .newest_anchor()
        .head()
        .to_point(&buffer_snapshot)
        .row;
    let mut header_rows: Vec<u32> = email
        .messages
        .iter()
        .map(|message| message.header_start.to_point(&buffer_snapshot).row)
        .collect();
    header_rows.sort_unstable();
    let target = if forward {
        header_rows.into_iter().find(|&row| row > cursor_row)
    } else {
        header_rows.into_iter().rev().find(|&row| row < cursor_row)
    };
    let Some(row) = target else {
        return;
    };
    editor.change_selections(Default::default(), window, cx, |selections| {
        let point = MultiBufferPoint::new(row, 0);
        selections.select_ranges([point..point]);
    });
}

/// Reparses the whole buffer on a background task after a short debounce,
/// then re-anchors the span plan and applies it. Replacing the previous task
/// is the debounce — only the last edit in a burst parses.
fn schedule_reparse(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let email_enabled = addon.email_enabled;
    let account = addon.account.clone();
    let reminder_note = addon.reminder_note.clone();
    let agents_heading = addon.agents_heading.clone();
    let today = ReminderClock::global(cx).today();
    let task = cx.spawn(async move |editor, cx| {
        cx.background_executor().timer(REPARSE_DEBOUNCE).await;
        let Ok(snapshot) = editor.read_with(cx, |editor, cx| editor.buffer().read(cx).snapshot(cx))
        else {
            return;
        };
        let (spans, email, agent_section) = cx
            .background_spawn(async move {
                let text = snapshot.text();
                let anchor = |range: &Range<usize>| {
                    snapshot.anchor_after(MultiBufferOffset(range.start))
                        ..snapshot.anchor_before(MultiBufferOffset(range.end))
                };
                let plan = email_enabled
                    .then(|| markdown_syntax::email_plan(&text, account.as_deref()))
                    .flatten();
                let mut agent_section = None;
                let (plain_spans, email) = match plan {
                    Some(plan) => {
                        let email = EmailAnchors {
                            messages: plan
                                .messages
                                .iter()
                                .map(|message| MessageAnchors {
                                    header_start: snapshot
                                        .anchor_after(MultiBufferOffset(message.header_line.start)),
                                    body: anchor(&message.body),
                                })
                                .collect(),
                            quotes: plan.quotes.iter().map(|quote| anchor(quote)).collect(),
                        };
                        (plan.spans, Some(email))
                    }
                    None => {
                        let mut spans = markdown_syntax::conceal_spans(&text);
                        if let Some(note) = &reminder_note {
                            spans.extend(reminder_spans(&text, note, today));
                        }
                        if let Some(section) =
                            markdown_syntax::agent_section(&text, &agents_heading)
                        {
                            agent_section = Some((
                                snapshot.anchor_after(MultiBufferOffset(section.heading)),
                                section.items,
                            ));
                            with_agent_spans(&mut spans, section.spans);
                        }
                        (spans, None)
                    }
                };
                let spans = plain_spans
                    .into_iter()
                    .map(|span| AnchorSpan {
                        range: anchor(&span.range),
                        kind: span.kind,
                    })
                    .collect::<Vec<_>>();
                (spans, email, agent_section)
            })
            .await;
        editor
            .update(cx, |editor, cx| {
                if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
                    addon.spans = spans;
                    addon.email = email;
                    addon.agent_section = agent_section;
                }
                refresh_images(editor, cx);
                refresh_headings(editor, cx);
                update_email_creases(editor, cx);
                apply_highlights(editor, cx);
                apply_folds(editor, cx);
                apply_image_blocks(editor, cx);
                apply_heading_blocks(editor, cx);
                apply_default_email_folds(editor, cx);
            })
            .ok();
    });
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.reparse = task;
    }
}

/// Replaces the addon's creases with the current plan's reply and quote
/// creases. Fold state is unaffected — folds live in the fold map and their
/// anchors survive edits; creases are only the *definitions* the gutter and
/// `fold_at` use (V16 §5.3, A2).
fn update_email_creases(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let old_ids = addon.crease_ids.clone();
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let mut creases: Vec<Crease<Anchor>> = Vec::new();
    if let Some(email) = &addon.email {
        for message in &email.messages {
            if let Some(placeholder) = email_body_placeholder(&message.body, &buffer_snapshot) {
                creases.push(Crease::simple(message.body.clone(), placeholder));
            }
        }
        for quote in &email.quotes {
            creases.push(Crease::simple(quote.clone(), quote_placeholder()));
        }
    }
    let new_ids = editor.display_map.update(cx, |map, cx| {
        map.remove_creases(old_ids, cx);
        map.insert_creases(creases, cx)
    });
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.crease_ids = new_ids;
    }
}

/// Imposes the V16 §5.3/§5.4 default once per open: every reply but the
/// newest collapsed, quoted history collapsed. Applied through the
/// `DisplayMap` so the defaults never enter fold persistence.
fn apply_default_email_folds(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    if addon.default_folds_applied {
        return;
    }
    let Some(email) = &addon.email else {
        return;
    };
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let mut folds: Vec<Crease<MultiBufferOffset>> = Vec::new();
    let newest = email.messages.len().saturating_sub(1);
    for message in email.messages.iter().take(newest) {
        let range = message.body.start.to_offset(&buffer_snapshot)
            ..message.body.end.to_offset(&buffer_snapshot);
        if let Some(placeholder) = email_body_placeholder(&message.body, &buffer_snapshot)
            && range.start < range.end
        {
            folds.push(Crease::simple(range, placeholder));
        }
    }
    for quote in &email.quotes {
        let range = quote.start.to_offset(&buffer_snapshot)..quote.end.to_offset(&buffer_snapshot);
        if range.start < range.end {
            folds.push(Crease::simple(range, quote_placeholder()));
        }
    }
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.default_folds_applied = true;
    }
    if !folds.is_empty() {
        editor.display_map.update(cx, |map, cx| map.fold(folds, cx));
        cx.notify();
    }
}

/// Recomputes the desired fold set (all conceal spans minus those on revealed
/// lines) and diffs it against the folds currently in the display map. Runs
/// on every selection change, so it queries real fold state rather than
/// trusting bookkeeping — a `zR` that wiped our folds heals on the next
/// cursor move (§10.2).
///
/// This must go through the `DisplayMap` directly: `Editor::fold_creases`
/// routes through `folds_did_change`, which persists folds into workspace
/// restoration data (§10.1).
fn apply_folds(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let enabled = addon.enabled;
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);

    let revealed = revealed_rows(editor, &buffer_snapshot);
    let selections = selection_offsets(editor, &buffer_snapshot);
    let mut desired: Vec<(Range<MultiBufferOffset>, SpanKind)> = Vec::new();
    if enabled {
        for span in &addon.spans {
            if !is_folded(&span.kind) {
                continue;
            }
            let start = span.range.start.to_offset(&buffer_snapshot);
            let end = span.range.end.to_offset(&buffer_snapshot);
            if start >= end {
                continue;
            }
            let start_row = span.range.start.to_point(&buffer_snapshot).row;
            let end_point = span.range.end.to_point(&buffer_snapshot);
            // A line-inclusive span (`EmailHidden` folds its newline) ends at
            // the next row's column 0; that row isn't part of the span for
            // the reveal rule.
            let end_row = if end_point.column == 0 && end_point.row > start_row {
                end_point.row - 1
            } else {
                end_point.row
            };
            let is_revealed = revealed
                .iter()
                .any(|&(first, last)| start_row <= last && end_row >= first)
                && !(start_row == end_row
                    && list_prefix_kept(
                        &span.kind,
                        start..end,
                        start_row,
                        &selections,
                        &buffer_snapshot,
                    ));
            if !is_revealed {
                desired.push((start..end, span.kind.clone()));
            }
        }
    }

    let display_snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
    let mut existing: Vec<(Range<MultiBufferOffset>, Option<SharedString>)> = Vec::new();
    let mut restored_impostors: Vec<Range<MultiBufferOffset>> = Vec::new();
    // Built only when a fold that isn't tagged as ours turns up, which is rare.
    let mut concealable: Option<HashSet<Range<MultiBufferOffset>>> = None;
    for fold in display_snapshot.folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len()) {
        let range = fold.range.start.to_offset(&buffer_snapshot)
            ..fold.range.end.to_offset(&buffer_snapshot);
        if fold.placeholder.type_tag == Some(fold_type_tag()) {
            existing.push((range, fold.placeholder.collapsed_text.clone()));
        } else if fold.placeholder.type_tag == Some(email_fold_type_tag()) {
            continue;
        } else if concealable
            .get_or_insert_with(|| concealable_ranges(addon, &buffer_snapshot))
            .contains(&range)
        {
            // A fold restored from the workspace database that exactly
            // matches a conceal span — or an email reply or quote crease
            // (V16 §7) — is one of ours that got swept into fold
            // persistence: purge it before it renders as a literal `⋯`
            // (§10.1). The email default-state pass then re-collapses.
            restored_impostors.push(range);
        }
    }

    let drawn_chips: HashMap<Range<MultiBufferOffset>, SpanKind> = addon
        .drawn_chips
        .iter()
        .map(|(range, kind)| {
            (
                range.start.to_offset(&buffer_snapshot)..range.end.to_offset(&buffer_snapshot),
                kind.clone(),
            )
        })
        .collect();
    let (stale, mut new) = diff_folds(&existing, &desired, &drawn_chips, &restored_impostors);

    // A mouse drag converts its pixel position against the display snapshot of
    // the last paint, and several drag events can be handled between two
    // frames. Adding a fold shortens a display row, so re-concealing mid-drag
    // can leave the in-flight point past the end of the row it lands on.
    // Removing one only lengthens rows, which no stale point can overshoot —
    // so reveal immediately (§5 R3) and hold the re-conceal until the gesture
    // ends, when the closing selection change runs this pass again.
    let deferred = editor.has_pending_selection() && !new.is_empty();
    if deferred {
        new.clear();
    }

    if stale.is_empty() && new.is_empty() && restored_impostors.is_empty() {
        // Nothing to repair, so there is no failed attempt to remember.
        if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
            addon.last_attempt = None;
        }
        return;
    }

    // The same repair coming back means the last one never landed in the
    // fold map — a desired range it won't hold verbatim, say. Retrying can
    // never converge, and every retry notifies the editor this pass observes,
    // so the two spin until the app is wedged. Stand down and leave the folds
    // as they are until something actually changes.
    let attempt = ApplyAttempt {
        stale: stale.clone(),
        new: new.clone(),
        restored_impostors: restored_impostors.clone(),
    };
    if editor
        .addon::<MarkdownConcealAddon>()
        .is_some_and(|addon| addon.last_attempt.as_ref() == Some(&attempt))
    {
        return;
    }

    let editor_handle = cx.weak_entity();
    let creases: Vec<Crease<MultiBufferOffset>> = new
        .into_iter()
        .map(|(range, kind)| {
            let placeholder = match kind {
                SpanKind::Rule => rule_placeholder(editor_handle.clone()),
                SpanKind::Checkbox(checked) => checkbox_placeholder(editor_handle.clone(), checked),
                SpanKind::Bullet => bullet_placeholder(),
                SpanKind::EmailMarker(own) => sender_dot_placeholder(own),
                SpanKind::EmailLink => email_link_placeholder(),
                SpanKind::ImageTail(false) => image_not_found_placeholder(),
                SpanKind::TaskTime { label, done } => task_time_placeholder(label, done),
                SpanKind::Reminder { label, state } => reminder_placeholder(label, state),
                SpanKind::AgentName(host) => agent_name_placeholder(host),
                _ => marker_placeholder(),
            };
            Crease::simple(range, placeholder)
        })
        .collect();

    editor.display_map.update(cx, |map, cx| {
        if !restored_impostors.is_empty() {
            map.unfold_intersecting(restored_impostors, false, cx);
        }
        if !stale.is_empty() {
            map.remove_folds_with_type(stale, fold_type_tag(), cx);
        }
        if !creases.is_empty() {
            map.fold(creases, cx);
        }
    });

    // Did the fold map actually take it? Comparing what it holds now against
    // what was wanted is what makes the next pass a no-op instead of the
    // start of a loop.
    let applied: Vec<(Range<MultiBufferOffset>, Option<SharedString>)> = editor
        .display_map
        .update(cx, |map, cx| map.snapshot(cx))
        .folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len())
        .filter(|fold| fold.placeholder.type_tag == Some(fold_type_tag()))
        .map(|fold| {
            (
                fold.range.start.to_offset(&buffer_snapshot)
                    ..fold.range.end.to_offset(&buffer_snapshot),
                fold.placeholder.collapsed_text.clone(),
            )
        })
        .collect();
    // A deferred pass drew none of the folds it held back.
    let existing_keys = deferred.then(|| fold_keys(&existing));
    let now_drawn: HashMap<Range<MultiBufferOffset>, SpanKind> = desired
        .iter()
        .filter(|want| {
            existing_keys
                .as_ref()
                .is_none_or(|keys| has_fold(keys, want, &drawn_chips))
        })
        .filter(|(_, kind)| is_chip(kind))
        .cloned()
        .collect();
    let applied_keys = fold_keys(&applied);
    let converged = applied.len() == desired.len()
        && desired
            .iter()
            .all(|want| has_fold(&applied_keys, want, &now_drawn));

    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.drawn_chips = now_drawn
            .into_iter()
            .map(|(range, kind)| {
                (
                    buffer_snapshot.anchor_after(range.start)
                        ..buffer_snapshot.anchor_before(range.end),
                    kind,
                )
            })
            .collect();
        // The notify below lands back on this editor's own observer; that
        // pass is our echo, not a user fold operation, so mark it.
        addon.self_applied = true;
        // A deferred pass cannot converge by construction, and remembering it
        // would suppress the identical pass that ends the drag.
        addon.last_attempt = (!converged && !deferred).then_some(attempt);
    }
    cx.notify();
}

/// Splits the folds in the display map from the ones wanted into the stale
/// folds to remove and the wanted folds to add. Restored impostors are purged
/// before the add, so a wanted fold on one of their ranges is added again.
///
/// The diff compares placeholder text as well as range: toggling the email
/// view gives the same `## ` range a different placeholder (marker space vs
/// sender dot), and a range-only diff would keep the stale one. Both sides
/// are hashed because a long note carries thousands of concealed markers and
/// this runs on every cursor move.
fn diff_folds(
    existing: &[(Range<MultiBufferOffset>, Option<SharedString>)],
    desired: &[(Range<MultiBufferOffset>, SpanKind)],
    drawn_chips: &HashMap<Range<MultiBufferOffset>, SpanKind>,
    restored_impostors: &[Range<MultiBufferOffset>],
) -> (
    Vec<Range<MultiBufferOffset>>,
    Vec<(Range<MultiBufferOffset>, SpanKind)>,
) {
    let desired_keys: HashSet<FoldKey> = desired
        .iter()
        .filter_map(|want| wanted_key(want, drawn_chips))
        .collect();
    let stale = existing
        .iter()
        .filter(|(range, text)| {
            !text
                .as_deref()
                .is_some_and(|text| desired_keys.contains(&(range.clone(), text)))
        })
        .map(|(range, _)| range.clone())
        .collect();
    let existing_keys = fold_keys(existing);
    let impostors: HashSet<&Range<MultiBufferOffset>> = restored_impostors.iter().collect();
    let new = desired
        .iter()
        .filter(|want| !has_fold(&existing_keys, want, drawn_chips) || impostors.contains(&want.0))
        .cloned()
        .collect();
    (stale, new)
}

/// A fold as the diff sees it: its range and placeholder text.
type FoldKey<'a> = (Range<MultiBufferOffset>, &'a str);

fn fold_keys(folds: &[(Range<MultiBufferOffset>, Option<SharedString>)]) -> HashSet<FoldKey<'_>> {
    folds
        .iter()
        .filter_map(|(range, text)| Some((range.clone(), text.as_deref()?)))
        .collect()
}

/// The key of the fold `want` asks for: the same range and placeholder text.
/// `None` when `want` is a chip drawn as some other kind, since no fold in
/// the map can be that chip then.
fn wanted_key<'a>(
    want: &'a (Range<MultiBufferOffset>, SpanKind),
    drawn_chips: &HashMap<Range<MultiBufferOffset>, SpanKind>,
) -> Option<FoldKey<'a>> {
    let (range, kind) = want;
    if is_chip(kind) && drawn_chips.get(range) != Some(kind) {
        return None;
    }
    Some((range.clone(), collapsed_text_for(kind)))
}

/// Whether `folds` holds the fold `want` asks for.
fn has_fold(
    folds: &HashSet<FoldKey>,
    want: &(Range<MultiBufferOffset>, SpanKind),
    drawn_chips: &HashMap<Range<MultiBufferOffset>, SpanKind>,
) -> bool {
    wanted_key(want, drawn_chips).is_some_and(|key| folds.contains(&key))
}

/// Whether a kind's placeholder is drawn from more than its label, so the
/// fold diff must remember what each was drawn with.
fn is_chip(kind: &SpanKind) -> bool {
    matches!(kind, SpanKind::Reminder { .. } | SpanKind::TaskTime { .. })
}

/// Every range this addon folds or has folded by default: the concealed
/// spans and the email reply and quote creases.
fn concealable_ranges(
    addon: &MarkdownConcealAddon,
    buffer_snapshot: &MultiBufferSnapshot,
) -> HashSet<Range<MultiBufferOffset>> {
    let offsets = |anchors: &Range<Anchor>| {
        anchors.start.to_offset(buffer_snapshot)..anchors.end.to_offset(buffer_snapshot)
    };
    let spans = addon
        .spans
        .iter()
        .filter(|span| is_folded(&span.kind))
        .map(|span| offsets(&span.range));
    let email = addon.email.iter().flat_map(|email| {
        email
            .messages
            .iter()
            .map(|message| offsets(&message.body))
            .chain(email.quotes.iter().map(offsets))
    });
    spans.chain(email).collect()
}

/// The collapsed text each folded kind's placeholder carries — the fold
/// diff's placeholder key. Must agree with what the placeholder constructors
/// set.
fn collapsed_text_for(kind: &SpanKind) -> &str {
    match kind {
        SpanKind::Reminder { label, .. }
        | SpanKind::TaskTime { label, .. }
        | SpanKind::AgentName(label) => label,
        SpanKind::Checkbox(false) => "☐",
        SpanKind::Checkbox(true) => "☑",
        SpanKind::Bullet => "•",
        SpanKind::EmailMarker(_) => "●",
        SpanKind::EmailLink => "Open in Gmail ↗",
        SpanKind::ImageTail(false) => IMAGE_NOT_FOUND,
        _ => " ",
    }
}

/// What an image line shows after its alt text when no file is behind it
/// (V39 §5.3). The leading space keeps it off the alt text.
const IMAGE_NOT_FOUND: &str = " · not found";

/// Whether a span is concealed behind a fold placeholder rather than merely
/// coloured.
fn is_folded(kind: &SpanKind) -> bool {
    matches!(
        kind,
        SpanKind::Marker
            | SpanKind::Rule
            | SpanKind::Bullet
            | SpanKind::Checkbox(_)
            | SpanKind::EmailHidden
            | SpanKind::EmailLink
            | SpanKind::EmailMarker(_)
            | SpanKind::ImageTail(_)
            | SpanKind::TaskTime { .. }
            | SpanKind::Reminder { .. }
            | SpanKind::AgentName(_)
    )
}

/// The reminder chips of `text`, as fold spans (V45 §8.4): each token, and
/// each carried due on today's mirror lines (§7.1).
fn reminder_spans(text: &str, note: &ReminderNote, today: NaiveDate) -> Vec<ConcealSpan> {
    let mut line_starts = vec![0];
    line_starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
    let note_day = note.config.daily.day_of(&note.path);
    parse_note(text, &note.path, &note.config)
        .into_iter()
        .filter_map(|appearance| {
            let line_start = *line_starts.get(appearance.line)?;
            let line = text[line_start..].split('\n').next()?;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (range, chip) = if appearance.mirror {
                // A past day's mirrors are never reconciled, so its box can't
                // say the reminder is still overdue; the date stays text.
                if note_day != Some(today) {
                    return None;
                }
                carried_due_chip(line, today)?
            } else {
                let token = appearance.reminder.token.as_ref()?;
                // A struck token's `~~` fold on their own, as every struck run's do.
                let mut range = token.range.clone();
                if token.struck {
                    range = range.start + 2..range.end - 2;
                }
                // A token inside a link or an image line would fold across the
                // link's own folds; it stays text.
                if markdown_syntax::image_line(line).is_some()
                    || markdown_syntax::inline_links(line)
                        .iter()
                        .any(|link| link.range.start < range.end && range.start < link.range.end)
                {
                    return None;
                }
                (range, reminder_chip(&appearance.reminder, today)?)
            };
            Some(ConcealSpan {
                range: line_start + range.start..line_start + range.end,
                kind: SpanKind::Reminder {
                    label: chip.label.into(),
                    state: chip.state,
                },
            })
        })
        .collect()
}

/// The chip of a mirror line's carried due, and the range it folds: the due
/// and the separator before it, so the chip follows the words as a token's
/// does.
fn carried_due_chip(line: &str, today: NaiveDate) -> Option<(Range<usize>, ReminderChip)> {
    let chip = carried_chip(&MirrorLine::parse(line)?, today)?;
    // Found by its separators, as a hand-typed due needn't read as `Due` prints
    // it, and from the link back, whose target can itself read as a date.
    let end = line.rfind(" · [[")?;
    let start = line[..end].rfind("· ")?;
    Some((start..end, chip))
}

/// Placeholder for a reminder token: a chip with its label, outlined in the
/// accent while upcoming, filled today, in the warning colour once overdue,
/// muted and struck once closed, and dashed with no day (V45 §8.4).
fn reminder_placeholder(label: Arc<str>, state: ChipState) -> FoldPlaceholder {
    let collapsed_text = SharedString::from(label);
    FoldPlaceholder {
        render: Arc::new({
            let label = collapsed_text.clone();
            move |_, _, cx| {
                let colors = cx.theme().colors();
                let (border, text) = match state {
                    ChipState::Upcoming => (colors.text_accent, colors.text_accent),
                    ChipState::Today => (colors.text_accent, on_accent_color(cx)),
                    ChipState::Overdue => {
                        (cx.theme().status().warning, cx.theme().status().warning)
                    }
                    ChipState::Closed | ChipState::NoDay => (colors.border, colors.text_muted),
                };
                let chip = div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(border)
                    .text_color(text)
                    .when(state == ChipState::Today, |chip| {
                        chip.bg(colors.text_accent)
                    })
                    .when(state == ChipState::NoDay, |chip| chip.border_dashed())
                    .when(state == ChipState::Closed, |chip| {
                        chip.line_through().child(
                            Icon::new(IconName::Check)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(label.clone());
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(chip)
                    .into_any_element()
            }
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(collapsed_text),
    }
}

/// Placeholder for an agent line's `- harness@host · ` (V58 §4.3): the host
/// in a small muted pill, so the line opens on what was done.
fn agent_name_placeholder(host: Arc<str>) -> FoldPlaceholder {
    let collapsed_text = SharedString::from(host);
    FoldPlaceholder {
        render: Arc::new({
            let host = collapsed_text.clone();
            move |_, _, cx| {
                let colors = cx.theme().colors();
                let pill = div()
                    .px_1p5()
                    .mr_1p5()
                    .rounded_full()
                    .border_1()
                    .border_color(colors.border_variant)
                    .text_color(colors.text_muted)
                    .text_xs()
                    .child(host.clone());
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(pill)
                    .into_any_element()
            }
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(collapsed_text),
    }
}

/// Adds the agents' section's spans to the note's. A name fold takes the
/// place of every span inside it, the bullet's among them, since folds must
/// never overlap; the spans are kept in order of where they start.
fn with_agent_spans(spans: &mut Vec<ConcealSpan>, agent_spans: Vec<ConcealSpan>) {
    let names: Vec<Range<usize>> = agent_spans
        .iter()
        .filter(|span| matches!(span.kind, SpanKind::AgentName(_)))
        .map(|span| span.range.clone())
        .collect();
    spans.retain(|span| {
        !names
            .iter()
            .any(|name| span.range.start < name.end && name.start < span.range.end)
    });
    spans.extend(agent_spans);
    spans.sort_by_key(|span| span.range.start);
}

/// Placeholder for a task's time: a pill shaped like a reminder chip, in the
/// body ink so it doesn't read as a reminder, and muted once the task is
/// ticked. Never struck, as strikethrough is a declined event's signal
/// (V43 §7.3).
fn task_time_placeholder(label: Arc<str>, done: bool) -> FoldPlaceholder {
    let collapsed_text = SharedString::from(label);
    FoldPlaceholder {
        render: Arc::new({
            let label = collapsed_text.clone();
            move |_, _, cx| {
                let colors = cx.theme().colors();
                let pill = div()
                    .flex()
                    .items_center()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border)
                    .text_color(if done { colors.text_muted } else { colors.text })
                    .child(label.clone());
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(pill)
                    .into_any_element()
            }
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(collapsed_text),
    }
}

/// Placeholder for the tail of an image line whose picture is missing: a
/// muted note in place of the hidden path, so the line still says what it
/// was meant to show and the source is one cursor move away.
fn image_not_found_placeholder() -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(|_, _, cx| {
            div()
                .h_full()
                .flex()
                .items_center()
                .text_color(cx.theme().colors().text_muted)
                .child(IMAGE_NOT_FOUND)
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(IMAGE_NOT_FOUND.into()),
    }
}

/// The buffer rows currently revealed, as inclusive `(first, last)` pairs:
/// any row a selection's head or tail lies on, or that a selection covers —
/// the union across all cursors, with no "primary" (§5 R1–R3). The pending
/// selection is counted too: while the mouse drags, `disjoint` excludes it
/// (and may be empty), and the lines under the drag must stay revealed.
fn revealed_rows(editor: &Editor, buffer_snapshot: &MultiBufferSnapshot) -> Vec<(u32, u32)> {
    editor
        .selections
        .disjoint_anchors()
        .iter()
        .chain(editor.selections.pending_anchor())
        .map(|selection| {
            let start = selection.start.to_point(buffer_snapshot).row;
            let end = selection.end.to_point(buffer_snapshot).row;
            (start, end)
        })
        .collect()
}

/// Every selection as a buffer offset range, the pending one included.
fn selection_offsets(
    editor: &Editor,
    buffer_snapshot: &MultiBufferSnapshot,
) -> Vec<Range<MultiBufferOffset>> {
    editor
        .selections
        .disjoint_anchors()
        .iter()
        .chain(editor.selections.pending_anchor())
        .map(|selection| {
            selection.start.to_offset(buffer_snapshot)..selection.end.to_offset(buffer_snapshot)
        })
        .collect()
}

/// Whether a span on a revealed `row` stays folded because it is part of the
/// row's list prefix and no selection is inside that prefix (V49 §4.4). A
/// cursor right at the prefix's end is in the text, not the prefix.
fn list_prefix_kept(
    kind: &SpanKind,
    span: Range<MultiBufferOffset>,
    row: u32,
    selections: &[Range<MultiBufferOffset>],
    buffer_snapshot: &MultiBufferSnapshot,
) -> bool {
    if !matches!(
        kind,
        SpanKind::Marker | SpanKind::Bullet | SpanKind::Checkbox(_)
    ) {
        return false;
    }
    let Some(prefix) = markdown_syntax::list_prefix(&row_text(row, buffer_snapshot)) else {
        return false;
    };
    let line_start = MultiBufferPoint::new(row, 0).to_offset(buffer_snapshot);
    let prefix_end = line_start + prefix.end;
    if span.end > prefix_end {
        return false;
    }
    !selections
        .iter()
        .any(|selection| selection.start < prefix_end && selection.end >= line_start)
}

/// For each row from the first through `last_row`, whether it is content —
/// outside fences and front matter — in one pass over just those rows.
fn content_rows(last_row: u32, buffer_snapshot: &MultiBufferSnapshot) -> Vec<bool> {
    let end = MultiBufferPoint::new(last_row, buffer_snapshot.line_len(MultiBufferRow(last_row)));
    let text: String = buffer_snapshot
        .text_for_range(MultiBufferPoint::new(0, 0)..end)
        .collect();
    let mut state = markdown_syntax::BlockState::default();
    text.split('\n').map(|line| state.advance(line)).collect()
}

/// The text of buffer `row`, without its newline.
fn row_text(row: u32, buffer_snapshot: &MultiBufferSnapshot) -> String {
    let start = MultiBufferPoint::new(row, 0);
    let end = MultiBufferPoint::new(row, buffer_snapshot.line_len(MultiBufferRow(row)));
    buffer_snapshot.text_for_range(start..end).collect()
}

/// Ticks or unticks every task on the given rows as one undoable edit,
/// leaving the selections where they are. Rows inside code are skipped.
/// Returns whether any task was toggled.
fn toggle_tasks_on_rows(
    editor: &mut Editor,
    rows: impl IntoIterator<Item = u32>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    if editor.read_only(cx) {
        return false;
    }
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let mut rows: Vec<u32> = rows.into_iter().collect();
    rows.sort_unstable();
    rows.dedup();
    // Task lines first, so `cmd-enter` off a task falls through without
    // reading the note; then one fence pass decides which are in code.
    let tasks: Vec<(u32, Range<usize>, &'static str)> = rows
        .into_iter()
        .filter_map(|row| {
            let (mark, replacement) =
                markdown_syntax::toggle_task_edit(&row_text(row, &buffer_snapshot))?;
            Some((row, mark, replacement))
        })
        .collect();
    let Some(&(last_row, ..)) = tasks.last() else {
        return false;
    };
    let content = content_rows(last_row, &buffer_snapshot);
    let edits: Vec<(Range<MultiBufferOffset>, &'static str)> = tasks
        .into_iter()
        .filter(|(row, ..)| content.get(*row as usize).copied().unwrap_or(false))
        .map(|(row, mark, replacement)| {
            let line_start = MultiBufferPoint::new(row, 0).to_offset(&buffer_snapshot);
            (line_start + mark.start..line_start + mark.end, replacement)
        })
        .collect();
    if edits.is_empty() {
        return false;
    }
    editor.transact(window, cx, |editor, _, cx| {
        editor
            .buffer()
            .update(cx, |buffer, cx| buffer.edit(edits, None, cx));
    });
    true
}

/// `thock::ToggleTask`: every task line any selection covers. A selection
/// that ends at the start of a row doesn't take that row.
fn toggle_tasks_under_selections(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> bool {
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let rows: Vec<u32> = editor
        .selections
        .disjoint_anchors()
        .iter()
        .flat_map(|selection| {
            let start = selection.start.to_point(&buffer_snapshot);
            let end = selection.end.to_point(&buffer_snapshot);
            let last = if end.column == 0 && end.row > start.row {
                end.row - 1
            } else {
                end.row
            };
            start.row..=last
        })
        .collect();
    toggle_tasks_on_rows(editor, rows, window, cx)
}

/// Backspace with a lone cursor right after a bullet's or task's prefix
/// deletes the whole prefix, indentation included (V49 §4.5). Returns
/// whether it did; anywhere else backspace is the editor's own.
fn remove_list_prefix(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) -> bool {
    if !editor
        .addon::<MarkdownConcealAddon>()
        .is_some_and(|addon| addon.enabled)
        || editor.read_only(cx)
        || editor.selections.count() != 1
    {
        return false;
    }
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let selection = editor.selections.newest_anchor();
    let cursor = selection.head().to_offset(&buffer_snapshot);
    if selection.tail().to_offset(&buffer_snapshot) != cursor {
        return false;
    }
    let point = cursor.to_point(&buffer_snapshot);
    let Some(prefix) = markdown_syntax::list_prefix(&row_text(point.row, &buffer_snapshot)) else {
        return false;
    };
    if point.column as usize != prefix.end {
        return false;
    }
    if !content_rows(point.row, &buffer_snapshot)
        .last()
        .copied()
        .unwrap_or(false)
    {
        return false;
    }
    let line_start = MultiBufferPoint::new(point.row, 0).to_offset(&buffer_snapshot);
    editor.transact(window, cx, |editor, _, cx| {
        editor.buffer().update(cx, |buffer, cx| {
            buffer.edit([(line_start..cursor, "")], None, cx)
        });
    });
    true
}

/// The key-value store record of the formatting hint's counters (V49 §5.6).
const SLASH_HINT_KEY: &str = "thock_slash_hint";
const SLASH_HINT_TEXT: &str = "Type / for formatting";
/// Picks after which the menu counts as learned.
const SLASH_HINT_PICKS: u32 = 3;
/// Sightings after which the hint counts as ignored.
const SLASH_HINT_SIGHTINGS: u32 = 10;
/// Inlay ids are per editor and the hint is the only inlay Thock draws, so a
/// fixed id at the far end of the range can't meet a counted one.
const SLASH_HINT_INLAY: usize = usize::MAX;

/// How often the formatting hint has been followed and seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashHintCounts {
    pub picks: u32,
    pub sightings: u32,
}

impl SlashHintCounts {
    fn retired(&self) -> bool {
        self.picks >= SLASH_HINT_PICKS || self.sightings >= SLASH_HINT_SIGHTINGS
    }
}

/// The hint's counters once read from the store. Until then there is no
/// global and no hint, so a retired hint never flashes at startup.
struct SlashHint {
    counts: SlashHintCounts,
    /// The newest write; replacing it drops a superseded one, so the store
    /// ends on the latest counts.
    write: Option<Task<()>>,
}

impl gpui::Global for SlashHint {}

/// Reads the hint's counters from the app's key-value store. A failed read
/// is logged and counts as a fresh start.
pub(crate) fn load_slash_hint(cx: &mut App) {
    let store = KeyValueStore::global(cx);
    cx.spawn(async move |cx| {
        let counts = cx
            .background_spawn(async move { store.read_kvp(SLASH_HINT_KEY) })
            .await
            .context("reading the formatting hint's counters")
            .log_err()
            .flatten()
            .and_then(|value| serde_json::from_str::<SlashHintCounts>(&value).log_err())
            .unwrap_or_default();
        cx.update(|cx| {
            cx.set_global(SlashHint {
                counts,
                write: None,
            })
        });
    })
    .detach();
}

/// The hint's counters, or `None` before they're loaded.
#[cfg(test)]
pub(crate) fn slash_hint_counts(cx: &App) -> Option<SlashHintCounts> {
    cx.try_global::<SlashHint>().map(|hint| hint.counts)
}

/// Counts one pick from the `/` menu.
pub(crate) fn record_slash_pick(cx: &mut App) {
    bump_slash_hint(cx, |counts| counts.picks += 1);
}

fn bump_slash_hint(cx: &mut App, bump: impl FnOnce(&mut SlashHintCounts)) {
    if !cx.has_global::<SlashHint>() {
        return;
    }
    let store = KeyValueStore::global(cx);
    let hint = cx.global_mut::<SlashHint>();
    bump(&mut hint.counts);
    let Some(payload) = serde_json::to_string(&hint.counts).log_err() else {
        return;
    };
    let write = cx.background_spawn(async move {
        if let Err(error) = store.write_kvp(SLASH_HINT_KEY.to_string(), payload).await {
            log::error!("couldn't save the formatting hint's counters: {error}");
        }
    });
    cx.global_mut::<SlashHint>().write = Some(write);
}

/// Draws the formatting hint on the newest cursor's line when that line is
/// empty, conceal is on and the hint hasn't retired; removes it otherwise.
/// Each arrival on a new row counts as a sighting.
fn update_hint(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let shown = addon.hint_row;
    let last_shown = addon.last_hint_row;
    let active = addon.enabled
        && cx
            .try_global::<SlashHint>()
            .is_some_and(|hint| !hint.counts.retired());
    let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
    let selection = editor.selections.newest_anchor();
    let head = selection.head().to_point(&buffer_snapshot);
    let empty_line = selection.start.to_offset(&buffer_snapshot)
        == selection.end.to_offset(&buffer_snapshot)
        && buffer_snapshot.line_len(MultiBufferRow(head.row)) == 0;
    let wanted = (active && empty_line && !editor.read_only(cx)).then_some(head.row);
    if wanted == shown {
        return;
    }
    let inlay = wanted.map(|row| {
        let position = buffer_snapshot.anchor_after(MultiBufferPoint::new(row, 0));
        Inlay::edit_prediction(SLASH_HINT_INLAY, position, SLASH_HINT_TEXT)
    });
    editor.splice_inlays(
        &[InlayId::EditPrediction(SLASH_HINT_INLAY)],
        inlay.into_iter().collect(),
        cx,
    );
    if let Some(addon) = editor.addon_mut::<MarkdownConcealAddon>() {
        addon.hint_row = wanted;
        if wanted.is_some() {
            addon.last_hint_row = wanted;
        }
    }
    if wanted.is_some() && wanted != last_shown {
        bump_slash_hint(cx, |counts| counts.sightings += 1);
    }
}

/// Placeholder for hidden markup: a single-character collapsed text rendered
/// by a zero-width element, so nothing is drawn where the markers were.
///
/// This is the §11.1 fallback, not the zero-length ideal: an empty collapsed
/// text produces a zero-output transform that underflows the tab map's
/// `TabStops` iterator (`chunk_len - 1` on an empty chunk), so each concealed
/// span costs one invisible display column instead (§10.3).
fn marker_placeholder() -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(|_, _, _| Empty.into_any_element()),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(" ".into()),
    }
}

/// Placeholder for a task list's `[ ]` / `[x]`: the checkbox it stands for,
/// a checked one filled with the muted ink (V43 §7.3). A click ticks or unticks
/// the task without moving the cursor, which would reveal the line and pull
/// the box out from under the pointer (V49 §4.1).
fn checkbox_placeholder(editor: WeakEntity<Editor>, checked: bool) -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(move |fold_id, fold_range, cx| {
            let checkbox = task_box(checked, cx);
            let editor = editor.clone();
            div()
                .id(fold_id)
                .h_full()
                .flex()
                .items_center()
                .cursor_pointer()
                .child(checkbox)
                // The editor would otherwise put the cursor under the click.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    editor
                        .update(cx, |editor, cx| {
                            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
                            let row = fold_range.start.to_point(&buffer_snapshot).row;
                            toggle_tasks_on_rows(editor, [row], window, cx);
                        })
                        .ok();
                })
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(if checked { "☑" } else { "☐" }.into()),
    }
}

/// Placeholder for a list item's `-`, `*` or `+`: the bullet the marker
/// stands for, muted so the item's own text leads. One column of source
/// becomes one glyph, so nothing further along the line moves.
fn bullet_placeholder() -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(|_, _, cx| {
            div()
                .h_full()
                .flex()
                .items_center()
                .text_color(cx.theme().colors().text_muted)
                .child("•")
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some("•".into()),
    }
}

/// Placeholder for a `___` line: a drawn horizontal rule. The collapsed text
/// must be non-empty for the rendered element to survive to layout, which
/// costs one display column on a line that is otherwise entirely folded.
fn rule_placeholder(editor: WeakEntity<Editor>) -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(move |_, _, cx| {
            // The placeholder render never sees the layout's max width, so
            // the rule is sized from the editor's last known bounds — close
            // enough to edge-to-edge without overflowing into a horizontal
            // scroll.
            let width = editor
                .upgrade()
                .and_then(|editor| {
                    editor
                        .read(cx)
                        .last_bounds()
                        .map(|bounds| bounds.size.width)
                })
                .map(|width| width * 0.9)
                .unwrap_or(px(480.));
            div()
                .w(width)
                .h_full()
                .flex()
                .items_center()
                .child(div().w_full().h(px(1.)).bg(cx.theme().colors().border))
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some(" ".into()),
    }
}

/// Placeholder for a message header's `## ` marker: a small sender dot in
/// the sender's colour — the conversation-spine glyph (V16 §5.2).
fn sender_dot_placeholder(own: bool) -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(move |_, _, cx| {
            div()
                .h_full()
                .flex()
                .items_center()
                .child(div().size(px(7.)).rounded_full().bg(sender_color(own, cx)))
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some("●".into()),
    }
}

/// Placeholder for the envelope's `link:` line: an "Open in Gmail" label in
/// the link colour instead of the raw URL (V16 §5.1).
fn email_link_placeholder() -> FoldPlaceholder {
    FoldPlaceholder {
        render: Arc::new(|_, _, cx| {
            div()
                .h_full()
                .flex()
                .items_center()
                .text_color(markdown_text::link_color(cx))
                .child("Open in Gmail ↗")
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(fold_type_tag()),
        gutter_toggle: false,
        collapsed_text: Some("Open in Gmail ↗".into()),
    }
}

/// Placeholder for a collapsed reply body: a muted `⋯ N lines` pill at the
/// end of the header row (V16 §5.3). `None` when the body has no rows to
/// hide.
fn email_body_placeholder(
    body: &Range<Anchor>,
    buffer_snapshot: &MultiBufferSnapshot,
) -> Option<FoldPlaceholder> {
    let rows = body
        .end
        .to_point(buffer_snapshot)
        .row
        .saturating_sub(body.start.to_point(buffer_snapshot).row);
    if rows == 0 {
        return None;
    }
    let label = SharedString::from(format!(
        "⋯ {rows} {}",
        if rows == 1 { "line" } else { "lines" }
    ));
    Some(email_fold_placeholder(label))
}

/// Placeholder for collapsed quoted history (V16 §5.4).
fn quote_placeholder() -> FoldPlaceholder {
    email_fold_placeholder("⋯ quoted history".into())
}

/// The shared shape of the email view's user-toggleable folds: muted label,
/// email tag, and a gutter toggle so a collapsed reply advertises itself.
fn email_fold_placeholder(label: SharedString) -> FoldPlaceholder {
    let collapsed = label.clone();
    FoldPlaceholder {
        render: Arc::new(move |_, _, cx| {
            div()
                .h_full()
                .flex()
                .items_center()
                .text_color(cx.theme().colors().text_muted)
                .child(label.clone())
                .into_any_element()
        }),
        constrain_width: false,
        merge_adjacent: false,
        type_tag: Some(email_fold_type_tag()),
        gutter_toggle: true,
        collapsed_text: Some(collapsed),
    }
}

fn sender_color(own: bool, cx: &App) -> Hsla {
    if own {
        cx.theme().status().created
    } else {
        cx.theme().colors().text_accent
    }
}

/// The number of highlight slots: the quote tint, three heading colours,
/// bold and italic, inline code, two link slots, the strikethrough, the
/// email view's sender/own pair, the muted chrome (email dates and quotes,
/// tags), the journal time, the done task's ink, and the hidden slot.
pub(crate) const HIGHLIGHT_SLOTS: usize = 16;

/// A later slot's style merges over an earlier one's, so the order below is
/// priority order: the quote tint sits under everything else a quoted line
/// may hold, and the link colours sit over the heading levels, so a link
/// label inside a heading still reads as a link.
const QUOTE_SLOT: usize = 0;
/// Heading levels 1–3 take this slot and the two after it.
const HEADING_SLOT: usize = 1;
const BOLD_SLOT: usize = 4;
const ITALIC_SLOT: usize = 5;
const CODE_SLOT: usize = 6;
const WIKILINK_SLOT: usize = 7;
const LINK_SLOT: usize = 8;
/// The slot strikethrough spans take. Late so its style merges over the
/// colour slots, and it carries no colour of its own — a struck link keeps
/// its link colour and gains the line.
const STRIKETHROUGH_SLOT: usize = 9;

const EMAIL_SENDER_SLOT: usize = 10;
const EMAIL_OWN_SENDER_SLOT: usize = 11;
/// Muted chrome: the email view's dates and quotes, and `#tags` (V59 §5.2).
const MUTED_SLOT: usize = 12;
/// A journal entry's time, in the accent (V43 §7.3).
const JOURNAL_TIME_SLOT: usize = 13;
/// A ticked task's text, in the muted ink. Over every colour slot, so a
/// finished task's links recede with it.
const DONE_TASK_SLOT: usize = 14;
/// Text painted in the editor's own background colour: present, one column
/// wide, and unseen. Only an image line's `!` takes it, which cannot fold
/// because the editor drops a block whose row begins inside a fold.
const HIDDEN_SLOT: usize = 15;

/// The highlight slot for a styled span, or `None` for one that folds away
/// rather than taking a colour.
fn highlight_slot(kind: &SpanKind) -> Option<usize> {
    match kind {
        SpanKind::Quote => Some(QUOTE_SLOT),
        // Levels 4–6 reuse level 3 — three signals are enough to read
        // structure at a glance (§7.1).
        SpanKind::Heading(level) => Some(HEADING_SLOT + (*level).clamp(1, 3) as usize - 1),
        SpanKind::Bold => Some(BOLD_SLOT),
        SpanKind::Italic => Some(ITALIC_SLOT),
        SpanKind::Code => Some(CODE_SLOT),
        // A picture in the vault is an internal reference, like a wikilink.
        SpanKind::WikilinkLabel | SpanKind::ImageAlt => Some(WIKILINK_SLOT),
        SpanKind::LinkLabel => Some(LINK_SLOT),
        SpanKind::Strikethrough => Some(STRIKETHROUGH_SLOT),
        SpanKind::EmailSender(false) => Some(EMAIL_SENDER_SLOT),
        SpanKind::EmailSender(true) => Some(EMAIL_OWN_SENDER_SLOT),
        SpanKind::EmailDate | SpanKind::EmailQuote | SpanKind::Tag => Some(MUTED_SLOT),
        SpanKind::ImageBang => Some(HIDDEN_SLOT),
        SpanKind::JournalTime => Some(JOURNAL_TIME_SLOT),
        SpanKind::DoneTask | SpanKind::AgentNote => Some(DONE_TASK_SLOT),
        SpanKind::Marker
        | SpanKind::Rule
        | SpanKind::Bullet
        | SpanKind::Checkbox(_)
        | SpanKind::EmailHidden
        | SpanKind::EmailLink
        | SpanKind::EmailMarker(_)
        | SpanKind::ImageTail(_)
        | SpanKind::ImageSource
        | SpanKind::TaskTime { .. }
        | SpanKind::Reminder { .. }
        | SpanKind::AgentName(_) => None,
    }
}

/// The style of a heading level: the theme's `title.hN` syntax style when it
/// defines one — colour, weight and slant (V43 §5.3) — otherwise the
/// player-palette colour the headings have always taken, so One Dark and One
/// Light look as they did.
pub(crate) fn heading_style(level: u8, cx: &App) -> HighlightStyle {
    let level = level.clamp(1, 3);
    let themed = cx
        .theme()
        .syntax()
        .style_for_name(&format!("title.h{level}"))
        .filter(|style| style.color.is_some());
    match themed {
        Some(style) => HighlightStyle {
            color: style.color,
            font_weight: style.font_weight,
            font_style: style.font_style,
            ..Default::default()
        },
        None => HighlightStyle {
            color: Some(slot_color(HEADING_SLOT + level as usize - 1, cx)),
            ..Default::default()
        },
    }
}

fn slot_style(slot: usize, cx: &App) -> HighlightStyle {
    match slot {
        HEADING_SLOT..BOLD_SLOT => heading_style((slot - HEADING_SLOT + 1) as u8, cx),
        STRIKETHROUGH_SLOT => HighlightStyle {
            strikethrough: Some(StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
            ..Default::default()
        },
        // Weight and slant only, no colour: whatever the theme paints
        // `**bold**` stays, and emphasis over a link keeps the link colour.
        BOLD_SLOT => HighlightStyle {
            font_weight: Some(gpui::FontWeight::BOLD),
            ..Default::default()
        },
        ITALIC_SLOT => HighlightStyle {
            font_style: Some(gpui::FontStyle::Italic),
            ..Default::default()
        },
        _ => {
            let font_weight = matches!(
                slot,
                EMAIL_SENDER_SLOT | EMAIL_OWN_SENDER_SLOT | JOURNAL_TIME_SLOT
            )
            .then_some(gpui::FontWeight::SEMIBOLD);
            HighlightStyle {
                color: Some(slot_color(slot, cx)),
                font_weight,
                ..Default::default()
            }
        }
    }
}

fn slot_color(slot: usize, cx: &App) -> Hsla {
    let colors = cx.theme().colors();
    match slot {
        QUOTE_SLOT => colors.text_muted,
        CODE_SLOT => markdown_text::code_color(cx),
        WIKILINK_SLOT | LINK_SLOT => markdown_text::link_color(cx),
        EMAIL_SENDER_SLOT => sender_color(false, cx),
        EMAIL_OWN_SENDER_SLOT => sender_color(true, cx),
        MUTED_SLOT | DONE_TASK_SLOT => colors.text_muted,
        HIDDEN_SLOT => colors.editor_background,
        JOURNAL_TIME_SLOT => colors.text_accent,
        _ => {
            let players = &cx.theme().players().0;
            // Slot 0 of the player palette is the local-user colour; heading
            // levels take the stable slots after it, the same bet the Day
            // Planner makes (§7.1, A4).
            players
                .get(1..)
                .filter(|palette| !palette.is_empty())
                .and_then(|palette| palette.get((slot - HEADING_SLOT) % palette.len()))
                .map(|player| player.cursor)
                .unwrap_or(colors.text_accent)
        }
    }
}

/// Reapplies all colour highlights from the current span plan. Colours are
/// independent of reveal — a heading on the cursor's line stays coloured
/// while showing its `#` (§8.2).
fn apply_highlights(editor: &mut Editor, cx: &mut Context<Editor>) {
    let Some(addon) = editor.addon::<MarkdownConcealAddon>() else {
        return;
    };
    let mut by_slot: [Vec<Range<Anchor>>; HIGHLIGHT_SLOTS] = Default::default();
    if addon.enabled {
        for span in &addon.spans {
            if let Some(slot) = highlight_slot(&span.kind) {
                by_slot[slot].push(span.range.clone());
            }
        }
    }
    for (slot, ranges) in by_slot.into_iter().enumerate() {
        editor.clear_highlights(HighlightKey::ThockMarkdownConceal(slot), cx);
        if !ranges.is_empty() {
            let style = slot_style(slot, cx);
            editor.highlight_text(HighlightKey::ThockMarkdownConceal(slot), ranges, style, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BODY_FONT_BUFFER, HEADING_FONT_BODY};
    use editor::DisplayPoint;
    use editor::display_map::{DisplayRow, FoldId};
    use editor::test::editor_test_context::EditorTestContext;
    use fs::FakeFs;
    use gpui::BorrowAppContext as _;
    use gpui::{
        Entity, Modifiers, MouseButton, TestAppContext, VisualContext as _, VisualTestContext,
    };
    use multi_buffer::{MultiBufferPoint, MultiBufferRow};
    use project::Project;
    use serde_json::json;
    use std::path::Path;
    use text::Bias;

    const NOTE: &str = "# Title\nsee [[wiki]] and [docs](https://a.example)\n___\nplain tail\n";

    /// Wednesday 21 October 2026 at 14:05, the V45 spec's clock.
    fn pinned_now() -> chrono::NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, 21)
            .unwrap()
            .and_hms_opt(14, 5, 0)
            .unwrap()
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
            crate::reminders::TestClock::install(pinned_now(), cx);
        });
    }

    async fn setup(cx: &mut TestAppContext, text: &str) -> (Entity<Editor>, VisualTestContext) {
        setup_with(cx, text, test_settings()).await
    }

    async fn setup_with(
        cx: &mut TestAppContext,
        text: &str,
        settings: ConcealSettings,
    ) -> (Entity<Editor>, VisualTestContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", json!({ "note.md": text })).await;
        let project = Project::test(fs, [Path::new("/vault")], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/note.md", cx)
            })
            .await
            .unwrap();
        let window = cx
            .add_window(|window, cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let editor = window.root(&mut cx).unwrap();
        editor.update_in(&mut cx, |editor, _, cx| install(editor, settings, cx));
        settle(&mut cx);
        (editor, cx)
    }

    fn test_settings() -> ConcealSettings {
        ConcealSettings {
            conceal: true,
            email_view: true,
            account: Some("diego.exodo@gmail.com".to_string()),
            images_dir: "images".to_string(),
            reminder_note: Some(ReminderNote {
                path: "note.md".to_string(),
                config: ReminderConfig::default(),
                vault_root: PathBuf::from("/vault"),
            }),
        }
    }

    /// Lets the reparse debounce elapse and all effects flush.
    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(REPARSE_DEBOUNCE * 2);
        cx.run_until_parked();
    }

    fn display_text(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
        editor.update(cx, |editor, cx| editor.display_text(cx))
    }

    fn move_cursor_to(editor: &Entity<Editor>, row: u32, cx: &mut VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(row, 0)..MultiBufferPoint::new(row, 0)]);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn conceals_markup_when_the_cursor_is_elsewhere(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee  wiki  and  docs \n \nplain tail\n"
        );
    }

    #[gpui::test]
    async fn the_cursors_line_shows_its_source(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n# Title\nsee  wiki  and  docs \n \nplain tail\n"
        );
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee [[wiki]] and [docs](https://a.example)\n \nplain tail\n"
        );
    }

    #[gpui::test]
    async fn conceal_folds_do_not_pin_a_gutter_toggle(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);

        let snapshot = editor.update_in(&mut cx, |editor, window, cx| editor.snapshot(window, cx));
        let toggle = cx.update(|window, cx| {
            snapshot.render_crease_toggle(MultiBufferRow(0), false, editor.clone(), window, cx)
        });
        assert!(
            toggle.is_none(),
            "a row folded only by conceal must keep the gutter's hover behaviour"
        );

        move_cursor_to(&editor, 1, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            let range = MultiBufferPoint::new(3, 0)..MultiBufferPoint::new(3, 5);
            editor.fold_creases(
                vec![Crease::simple(range, FoldPlaceholder::default())],
                false,
                window,
                cx,
            );
        });
        let snapshot = editor.update_in(&mut cx, |editor, window, cx| editor.snapshot(window, cx));
        let toggle = cx.update(|window, cx| {
            snapshot.render_crease_toggle(MultiBufferRow(3), false, editor.clone(), window, cx)
        });
        assert!(
            toggle.is_some(),
            "a fold the user made still advertises itself in the gutter"
        );
    }

    #[gpui::test]
    async fn a_multi_line_selection_reveals_every_covered_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(0, 0)..MultiBufferPoint::new(2, 0)]);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n# Title\nsee [[wiki]] and [docs](https://a.example)\n___\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn a_pending_mouse_drag_reveals_the_lines_it_covers(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        let mut cx = EditorTestContext::for_editor_in(editor.clone(), &mut cx).await;
        cx.run_until_parked();

        // Mouse down without a mouse up leaves only a pending selection —
        // `disjoint` excludes it — and the line under it must reveal (§5 R1).
        // Display rows 0 and 1 are the H1's block; the wikilink line is row 2.
        let start = cx.pixel_position_for(DisplayPoint::new(DisplayRow(2), 0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.update_editor(|editor, _, _| {
            assert!(editor.selections.pending_anchor().is_some());
        });
        assert_eq!(
            cx.display_text(),
            "\n\nsee [[wiki]] and [docs](https://a.example)\n \nplain tail\n"
        );

        // Dragging extends the pending selection; every covered line must
        // reveal while the drag is still in flight (§5 R3).
        let end = cx.pixel_position_for(DisplayPoint::new(DisplayRow(3), 0));
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        assert_eq!(
            cx.display_text(),
            "\n\nsee [[wiki]] and [docs](https://a.example)\n___\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn a_drag_never_re_conceals_the_line_it_leaves(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        let mut cx = EditorTestContext::for_editor_in(editor.clone(), &mut cx).await;
        cx.run_until_parked();

        // Drag from the rule line (display row 3, under the H1's two block
        // rows) up to the wikilink line, then back down. The wikilink line
        // leaves the pending selection, but re-concealing it mid-drag would
        // shorten a row the in-flight drag position was measured against.
        let start = cx.pixel_position_for(DisplayPoint::new(DisplayRow(3), 0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        let up = cx.pixel_position_for(DisplayPoint::new(DisplayRow(2), 0));
        cx.simulate_mouse_move(up, MouseButton::Left, Modifiers::none());
        assert_eq!(
            cx.display_text(),
            "\n\nsee [[wiki]] and [docs](https://a.example)\n___\nplain tail\n"
        );

        cx.simulate_mouse_move(start, MouseButton::Left, Modifiers::none());
        assert_eq!(
            cx.display_text(),
            "\n\nsee [[wiki]] and [docs](https://a.example)\n___\nplain tail\n",
            "the wikilink line must stay revealed while the drag is in flight"
        );

        // Ending the gesture re-conceals what the selection no longer covers.
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.display_text(),
            "\n\nsee  wiki  and  docs \n___\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn checkboxes_and_comments_conceal_and_reveal(cx: &mut TestAppContext) {
        let note = "- [ ] open <!--id:7-->\n- [x] done\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ open  \n ☑ done\nplain tail\n",
            "a task's bullet folds away; the box is marker enough"
        );

        // The cursor's line shows the source it stands for, comment included.
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "- [ ] open <!--id:7-->\n ☑ done\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn a_journal_time_takes_its_colour_and_a_task_time_folds_into_a_pill(
        cx: &mut TestAppContext,
    ) {
        let note = "20:29 · I'm tired\n- [ ] 09:00 - 11:00 Misc\n- [x] 15:00 Call\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 3, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "20:29 · I'm tired\n ☐ 09:00–11:00 Misc\n ☑ 15:00 Call\nplain tail\n"
        );
        let highlighted = |editor: &mut Editor, slot: usize, cx: &mut Context<Editor>| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(slot), cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| {
                            let start = range.start.to_offset(&buffer_snapshot);
                            let end = range.end.to_offset(&buffer_snapshot);
                            note[start.0..end.0].to_string()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        editor.update_in(&mut cx, |editor, _, cx| {
            assert_eq!(highlighted(editor, JOURNAL_TIME_SLOT, cx), vec!["20:29"]);
        });
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "20:29 · I'm tired\n- [ ] 09:00 - 11:00 Misc\n ☑ 15:00 Call\nplain tail\n",
            "the cursor's line shows its source"
        );
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), note);
    }

    #[gpui::test]
    async fn a_tag_takes_the_muted_slot(cx: &mut TestAppContext) {
        let note = "Two glasses of wine #health/alcohol\n## Health #notatag\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 2, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            let muted: Vec<String> = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(MUTED_SLOT), cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| {
                            let start = range.start.to_offset(&buffer_snapshot);
                            let end = range.end.to_offset(&buffer_snapshot);
                            note[start.0..end.0].to_string()
                        })
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(muted, vec!["#health/alcohol"]);
        });
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), note);
    }

    #[gpui::test]
    async fn the_body_face_applies_while_concealed(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        let body_family = |cx: &mut VisualTestContext| {
            editor.read_with(cx, |editor, cx| {
                let applied = editor
                    .text_style_refinement()
                    .and_then(|refinement| refinement.font_family.clone());
                assert_eq!(
                    applied,
                    body_font(editor, cx),
                    "the refinement on the editor matches the face in effect"
                );
                applied
            })
        };
        assert_eq!(body_family(&mut cx), Some("IBM Plex Sans".into()));
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(
            body_family(&mut cx),
            None,
            "the source shows in the editor's own font"
        );
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(body_family(&mut cx), Some("IBM Plex Sans".into()));

        let set_body_font = |cx: &mut VisualTestContext, family: &str| {
            let family = family.to_string();
            cx.update(|_, cx| {
                cx.update_global::<SettingsStore, _>(|store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings.thock.get_or_insert_default().body_font = Some(family);
                    });
                });
            });
            cx.run_until_parked();
        };
        set_body_font(&mut cx, BODY_FONT_BUFFER);
        assert_eq!(
            body_family(&mut cx),
            None,
            "\"buffer\" keeps the editor's font, applied live from settings"
        );
        set_body_font(&mut cx, "Lilex");
        assert_eq!(body_family(&mut cx), Some("Lilex".into()));
        assert_eq!(
            cx.update(|_, cx| ThockSettings::get_global(cx).heading_family()),
            Some("Petrona".into()),
            "the heading face is independent of the body face"
        );
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.thock.get_or_insert_default().heading_font =
                        Some(HEADING_FONT_BODY.to_string());
                });
            });
        });
        assert_eq!(
            cx.update(|_, cx| ThockSettings::get_global(cx).heading_family()),
            Some("Lilex".into()),
            "\"body\" follows the body face"
        );
    }

    #[gpui::test]
    async fn a_proportional_face_wraps_at_the_editor_width_without_a_guide(
        cx: &mut TestAppContext,
    ) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    let defaults = &mut settings.project.all_languages.defaults;
                    defaults.soft_wrap = Some(language_settings::SoftWrap::Bounded);
                    defaults.preferred_line_length = Some(100);
                    defaults.show_wrap_guides = Some(true);
                });
            });
        });
        cx.run_until_parked();
        let wrapping = |cx: &mut VisualTestContext| {
            editor.read_with(cx, |editor, cx| {
                (
                    format!("{:?}", editor.soft_wrap_mode(cx)),
                    editor.wrap_guides(cx).to_vec(),
                )
            })
        };
        assert_eq!(
            wrapping(&mut cx),
            ("EditorWidth".to_string(), vec![]),
            "the bounded setting and its guide are set aside while the body face is on"
        );
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(
            wrapping(&mut cx),
            ("Bounded(100)".to_string(), vec![(100, true)]),
            "the source view wraps the way the user asked"
        );
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(wrapping(&mut cx), ("EditorWidth".to_string(), vec![]));
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.thock.get_or_insert_default().body_font =
                        Some(BODY_FONT_BUFFER.to_string());
                });
            });
        });
        cx.run_until_parked();
        assert_eq!(
            wrapping(&mut cx),
            ("Bounded(100)".to_string(), vec![(100, true)]),
            "the editor's own mono font keeps column wrapping"
        );
    }

    #[gpui::test]
    async fn a_soft_wrap_toggle_survives_unrelated_settings_changes(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        let soft_wrap = |cx: &mut VisualTestContext| {
            editor.read_with(cx, |editor, cx| format!("{:?}", editor.soft_wrap_mode(cx)))
        };
        let change_settings =
            |cx: &mut VisualTestContext, update: fn(&mut settings::SettingsContent)| {
                cx.update(|_, cx| {
                    cx.update_global::<SettingsStore, _>(|store, cx| {
                        store.update_user_settings(cx, update);
                    });
                });
                cx.run_until_parked();
            };
        change_settings(&mut cx, |settings| {
            settings.project.all_languages.defaults.soft_wrap =
                Some(language_settings::SoftWrap::None);
        });
        assert_eq!(soft_wrap(&mut cx), "EditorWidth");

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.toggle_soft_wrap(&editor::actions::ToggleSoftWrap, window, cx)
        });
        assert_eq!(soft_wrap(&mut cx), "None", "the user turned wrapping off");
        change_settings(&mut cx, |settings| {
            settings.thock.get_or_insert_default().body_font = Some("Lilex".to_string());
        });
        assert_eq!(
            soft_wrap(&mut cx),
            "None",
            "a settings change that keeps the body face on leaves the toggle alone"
        );
        assert_eq!(
            editor.read_with(&cx, |editor, cx| body_font(editor, cx)),
            Some("Lilex".into()),
            "the new face still applies"
        );

        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(
            soft_wrap(&mut cx),
            "None",
            "the source view falls back to the settings"
        );
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        assert_eq!(
            soft_wrap(&mut cx),
            "EditorWidth",
            "concealing again wraps at the editor width"
        );
    }

    #[gpui::test]
    async fn strikethrough_delimiters_conceal_and_reveal(cx: &mut TestAppContext) {
        let note = "- [ ] ~~dropped~~ task\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐  dropped  task\nplain tail\n"
        );

        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), note);
    }

    #[gpui::test]
    async fn inline_styles_conceal_and_reveal(cx: &mut TestAppContext) {
        let note = "- a **bold** and *soft* line\n> quoted `code` here\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "• a  bold  and  soft  line\n> quoted  code  here\nplain tail\n"
        );

        // The cursor's line shows every delimiter it stands for (§5 R1).
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "- a **bold** and *soft* line\n> quoted  code  here\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn emphasis_takes_weight_and_slant_but_no_colour(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "**loud** and *soft*\n").await;
        editor.update_in(&mut cx, |editor, _, cx| {
            let (bold, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(BOLD_SLOT), cx)
                .expect("the bold run is highlighted");
            assert_eq!(ranges.len(), 1);
            assert_eq!(bold.font_weight, Some(gpui::FontWeight::BOLD));
            // Colourless, so emphasis over a link keeps the link's colour.
            assert_eq!(bold.color, None);
        });
        editor.update_in(&mut cx, |editor, _, cx| {
            let (italic, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(ITALIC_SLOT), cx)
                .expect("the italic run is highlighted");
            assert_eq!(ranges.len(), 1);
            assert_eq!(italic.font_style, Some(gpui::FontStyle::Italic));
            assert_eq!(italic.color, None);
        });
    }

    #[gpui::test]
    async fn a_quoted_line_is_tinted_under_its_own_markup(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "> see [[wiki]]\n").await;
        editor.update_in(&mut cx, |editor, _, cx| {
            let muted = cx.theme().colors().text_muted;
            let (quote, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(QUOTE_SLOT), cx)
                .expect("the quoted line is tinted");
            assert_eq!(ranges.len(), 1);
            assert_eq!(quote.color, Some(muted));
        });
        // The wikilink on the same line keeps its own, later, colour slot.
        editor.update_in(&mut cx, |editor, _, cx| {
            let (_, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(WIKILINK_SLOT), cx)
                .expect("the link inside the quote is still a link");
            assert_eq!(ranges.len(), 1);
        });
    }

    #[gpui::test]
    async fn a_ticked_task_recedes_and_an_open_one_does_not(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(
            cx,
            "- [x] shipped\n- [ ] still open\n- [x] 10:00 - 11:00 Done call\n- [ ] 12:00 Lunch\n",
        )
        .await;
        editor.update_in(&mut cx, |editor, _, cx| {
            let muted = cx.theme().colors().text_muted;
            let (done, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(DONE_TASK_SLOT), cx)
                .expect("the ticked task is highlighted");
            assert_eq!(ranges.len(), 2, "only the ticked lines");
            assert_eq!(done.color, Some(muted));
            assert_eq!(done.font_weight, None, "at the text's own weight");
        });
        let drawn_times = editor.update(&mut cx, |editor, _| {
            let mut times: Vec<SpanKind> = editor
                .addon::<MarkdownConcealAddon>()
                .unwrap()
                .drawn_chips
                .iter()
                .map(|(_, kind)| kind.clone())
                .collect();
            times.sort_by_key(|kind| format!("{kind:?}"));
            times
        });
        assert_eq!(
            drawn_times,
            [
                SpanKind::TaskTime {
                    label: "10:00–11:00".into(),
                    done: true
                },
                SpanKind::TaskTime {
                    label: "12:00".into(),
                    done: false
                },
            ],
            "the ticked task's pill is drawn muted, the open one's is not"
        );
    }

    #[gpui::test]
    async fn a_time_pill_redraws_when_its_task_is_ticked(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] 09:00 Standup\nplain tail\n").await;
        move_cursor_to(&editor, 1, &mut cx);
        let pill_folds = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
            editor.update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .display_map
                    .update(cx, |map, cx| map.snapshot(cx))
                    .folds_in_range(MultiBufferOffset(0)..snapshot.len())
                    .filter(|fold| fold.placeholder.collapsed_text.as_deref() == Some("09:00"))
                    .map(|fold| fold.id)
                    .collect::<Vec<_>>()
            })
        };
        let before = pill_folds(&editor, &mut cx);
        assert_eq!(before.len(), 1);

        editor.update(&mut cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                buffer.edit(
                    [(MultiBufferOffset(3)..MultiBufferOffset(4), "x")],
                    None,
                    cx,
                )
            });
        });
        settle(&mut cx);
        let after = pill_folds(&editor, &mut cx);
        assert_eq!(after.len(), 1);
        assert_ne!(after, before, "the pill is drawn again, muted");
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☑ 09:00 Standup\nplain tail\n"
        );
    }

    #[gpui::test]
    async fn typing_above_timed_tasks_keeps_their_pills(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(
            cx,
            "notes\n- [ ] 09:00 Standup\n- [ ] 10:00 - 11:00 Focus\n- [ ] Dentist (@17:00)\n",
        )
        .await;
        move_cursor_to(&editor, 0, &mut cx);
        let chip_folds = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
            editor.update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .display_map
                    .update(cx, |map, cx| map.snapshot(cx))
                    .folds_in_range(MultiBufferOffset(0)..snapshot.len())
                    .filter(|fold| {
                        fold.placeholder
                            .collapsed_text
                            .as_deref()
                            .is_some_and(|text| text.contains(':') || text.starts_with("Today"))
                    })
                    .map(|fold| fold.id)
                    .collect::<Vec<_>>()
            })
        };
        let before = chip_folds(&editor, &mut cx);
        assert_eq!(before.len(), 3, "two time pills and a reminder chip");

        cx.simulate_input("more ");
        settle(&mut cx);
        assert_eq!(
            chip_folds(&editor, &mut cx),
            before,
            "an edit above the chips shifts them without drawing them again"
        );
    }

    #[gpui::test]
    async fn struck_text_is_highlighted_without_a_colour_of_its_own(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "~~gone [[wiki]]~~\n").await;
        editor.update_in(&mut cx, |editor, _, cx| {
            let (style, ranges) = editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(STRIKETHROUGH_SLOT), cx)
                .expect("the struck run is highlighted");
            assert_eq!(ranges.len(), 1);
            assert!(style.strikethrough.is_some());
            // A struck link keeps its link colour (§7.1).
            assert_eq!(style.color, None);
        });
    }

    #[gpui::test]
    async fn toggling_source_restores_checkboxes_and_comments(cx: &mut TestAppContext) {
        let note = "- [x] done <!--id:7-->\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), " ☑ done  \nplain tail\n");

        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(display_text(&editor, &mut cx), note);
    }

    const IMAGE_NOTE: &str = "intro\n![whiteboard](/images/whiteboard.png)\nplain tail\n";

    /// Like `setup`, with a picture in the vault's images folder.
    async fn setup_with_image(
        cx: &mut TestAppContext,
        text: &str,
    ) -> (Entity<Editor>, VisualTestContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            json!({
                "note.md": text,
                "daily": { "2026-10-10.md": text },
                "images": { "whiteboard.png": "png bytes" },
            }),
        )
        .await;
        let project = Project::test(fs, [Path::new("/vault")], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/daily/2026-10-10.md", cx)
            })
            .await
            .unwrap();
        let window = cx
            .add_window(|window, cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let editor = window.root(&mut cx).unwrap();
        editor.update_in(&mut cx, |editor, _, cx| {
            install(editor, test_settings(), cx)
        });
        settle(&mut cx);
        (editor, cx)
    }

    fn image_block_count(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            let rows = snapshot.max_point().row().0 + 1;
            snapshot
                .blocks_in_range(DisplayRow(0)..DisplayRow(rows))
                .filter(|(_, block)| matches!(block, editor::display_map::Block::Custom(_)))
                .count()
        })
    }

    #[gpui::test]
    async fn an_image_line_shows_its_alt_over_a_picture_block(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(cx, IMAGE_NOTE).await;
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        let text = display_text(&editor, &mut cx);
        assert!(text.contains(" whiteboard "), "{text:?}");
        assert!(!text.contains("!["), "{text:?}");
        assert!(!text.contains("not found"), "{text:?}");
    }

    #[gpui::test]
    async fn the_picture_stays_while_the_cursor_reveals_the_image_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(cx, IMAGE_NOTE).await;
        move_cursor_to(&editor, 1, &mut cx);
        let text = display_text(&editor, &mut cx);
        assert!(
            text.contains("![whiteboard](/images/whiteboard.png)"),
            "{text:?}"
        );
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 1);
    }

    #[gpui::test]
    async fn a_relative_source_resolves_from_the_notes_folder(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(
            cx,
            "![up](../images/whiteboard.png)\n![here](whiteboard.png)\n",
        )
        .await;
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        let text = display_text(&editor, &mut cx);
        assert!(text.contains(" up "), "{text:?}");
        assert!(text.contains(" here · not found"), "{text:?}");
    }

    #[gpui::test]
    async fn a_missing_picture_says_so_and_takes_no_block(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(cx, "![alt](/images/nope.png)\ntail\n").await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 0);
        let text = display_text(&editor, &mut cx);
        assert!(text.contains(" alt · not found"), "{text:?}");
        move_cursor_to(&editor, 0, &mut cx);
        let text = display_text(&editor, &mut cx);
        assert!(text.contains("![alt](/images/nope.png)"), "{text:?}");
    }

    #[gpui::test]
    async fn breaking_the_image_line_removes_its_block(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(cx, IMAGE_NOTE).await;
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        editor.update(&mut cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                let end_of_image_line = MultiBufferPoint::new(1, 37);
                buffer.edit([(end_of_image_line..end_of_image_line, " tail")], None, cx);
            });
        });
        settle(&mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 0);
        editor.update(&mut cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                let tail = MultiBufferPoint::new(1, 37)..MultiBufferPoint::new(1, 42);
                buffer.edit([(tail, "")], None, cx);
            });
        });
        settle(&mut cx);
        assert_eq!(image_block_count(&editor, &mut cx), 1);
    }

    #[gpui::test]
    async fn toggling_source_hides_and_restores_image_blocks(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_with_image(cx, IMAGE_NOTE).await;
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(image_block_count(&editor, &mut cx), 0);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(image_block_count(&editor, &mut cx), 1);
        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.buffer().read(cx).snapshot(cx).text(), IMAGE_NOTE);
        });
    }

    #[test]
    fn image_sources_resolve_from_the_root_or_the_note() {
        let daily = RelPath::new(Path::new("daily"), PathStyle::Unix).unwrap();
        let resolve = |src: &str| {
            vault_image_path(src, &daily, "images").map(|path| path.as_unix_str().to_string())
        };
        assert_eq!(resolve("/images/a.png").as_deref(), Some("images/a.png"));
        assert_eq!(resolve("images/a.png").as_deref(), Some("images/a.png"));
        assert_eq!(resolve("../images/a.png").as_deref(), Some("images/a.png"));
        assert_eq!(resolve("./a.png").as_deref(), Some("daily/a.png"));
        assert_eq!(resolve("a.png").as_deref(), Some("daily/a.png"));
        assert_eq!(
            resolve("/images/a%20b.png").as_deref(),
            Some("images/a b.png")
        );
        assert_eq!(resolve("../../escape.png"), None);
        assert_eq!(resolve("https://a.example/cover.png"), None);
        assert_eq!(resolve("data:image/png;base64,AAAA"), None);
        assert_eq!(resolve("/"), None);
        let root = RelPath::empty();
        assert_eq!(
            vault_image_path("pictures/a.png", root, "pictures")
                .map(|path| path.as_unix_str().to_string())
                .as_deref(),
            Some("pictures/a.png")
        );
    }

    #[gpui::test]
    async fn the_buffer_is_never_modified(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        move_cursor_to(&editor, 0, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.buffer().read(cx).snapshot(cx).text(), NOTE);
            assert!(!editor.buffer().read(cx).read(cx).is_dirty());
        });
    }

    #[gpui::test]
    async fn toggling_shows_and_hides_the_source(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(display_text(&editor, &mut cx), NOTE);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee  wiki  and  docs \n \nplain tail\n"
        );
    }

    #[gpui::test]
    async fn editing_reconceals_after_the_debounce(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let end = MultiBufferPoint::new(4, 0);
                selections.select_ranges([end..end]);
            });
            editor.insert("## Two\nmore\n", window, cx);
        });
        settle(&mut cx);
        move_cursor_to(&editor, 5, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee  wiki  and  docs \n \nplain tail\n\nmore\n"
        );
    }

    #[gpui::test]
    async fn display_points_map_through_concealed_markers(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            // "see [[wiki]]" displays as "see  wiki " — the `[[` fold costs
            // one invisible column (§10.3) — so buffer column 6 (the `w`) is
            // display column 5, two rows down because the H1's block takes
            // two rows.
            let display = snapshot.point_to_display_point(MultiBufferPoint::new(1, 6), Bias::Left);
            assert_eq!(display.row().0, 2);
            assert_eq!(display.column(), 5);
            let display = snapshot.point_to_display_point(MultiBufferPoint::new(1, 9), Bias::Left);
            assert_eq!(display.column(), 8);
            let buffer_point = snapshot.display_point_to_point(display, Bias::Left);
            assert_eq!(buffer_point, text::Point::new(1, 9));
        });
    }

    #[gpui::test]
    async fn soft_wrap_survives_concealed_folds(cx: &mut TestAppContext) {
        let long = "# A heading long enough to wrap several times when the wrap width is small [[with a wikilink]]\nplain\n";
        let (editor, mut cx) = setup(cx, long).await;
        move_cursor_to(&editor, 1, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            editor
                .display_map
                .update(cx, |map, cx| map.set_wrap_width(Some(px(160.)), cx));
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            assert!(!snapshot.text().contains("[["));
        });
    }

    #[gpui::test]
    async fn restored_folds_matching_spans_are_purged(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        // Simulate a fold restored from the workspace database: same range as
        // the heading marker, default placeholder, no type tag (§10.1).
        editor.update_in(&mut cx, |editor, _, cx| {
            let placeholder = editor.default_fold_placeholder(cx);
            editor.display_map.update(cx, |map, cx| {
                map.fold(
                    vec![Crease::simple(
                        MultiBufferOffset(0)..MultiBufferOffset(2),
                        placeholder,
                    )],
                    cx,
                );
            });
        });
        move_cursor_to(&editor, 2, &mut cx);
        move_cursor_to(&editor, 3, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee  wiki  and  docs \n \nplain tail\n"
        );
        editor.update_in(&mut cx, |editor, _, cx| {
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            let untagged = snapshot
                .folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len())
                .filter(|fold| fold.placeholder.type_tag != Some(fold_type_tag()))
                .count();
            assert_eq!(untagged, 0);
        });
    }

    fn long_note(lines: usize) -> String {
        (0..lines)
            .map(|row| format!("- [ ] **item {row}** and `code`\n"))
            .collect()
    }

    fn fold_ids(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> HashSet<FoldId> {
        editor.update(cx, |editor, cx| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .display_map
                .update(cx, |map, cx| map.snapshot(cx))
                .folds_in_range(MultiBufferOffset(0)..buffer_snapshot.len())
                .map(|fold| fold.id)
                .collect()
        })
    }

    #[gpui::test]
    async fn a_long_note_reveals_only_the_cursor_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, &long_note(2000)).await;
        for row in [0, 1999, 1000] {
            move_cursor_to(&editor, row, &mut cx);
            let text = display_text(&editor, &mut cx);
            let raw_rows: Vec<usize> = text
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains("**"))
                .map(|(index, _)| index)
                .collect();
            assert_eq!(raw_rows, [row as usize], "cursor on row {row}");
        }
    }

    /// Rebuilding folds the cursor didn't touch costs the fold map work on
    /// every cursor move in proportion to the note, not to the move.
    #[gpui::test]
    async fn a_cursor_move_refolds_only_the_lines_it_leaves_and_enters(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, &long_note(2000)).await;
        move_cursor_to(&editor, 0, &mut cx);
        let before = fold_ids(&editor, &mut cx);
        // Each line folds its bullet, checkbox, and two pairs of delimiters.
        const FOLDS_PER_LINE: usize = 6;
        assert_eq!(before.len(), 1999 * FOLDS_PER_LINE);

        move_cursor_to(&editor, 1000, &mut cx);
        let after = fold_ids(&editor, &mut cx);
        let removed = before.difference(&after).count();
        let added = after.difference(&before).count();
        assert_eq!(removed, FOLDS_PER_LINE, "only row 1000's folds should go");
        assert_eq!(added, FOLDS_PER_LINE, "only row 0's folds should come back");

        editor.update(&mut cx, |editor, cx| apply_folds(editor, cx));
        cx.run_until_parked();
        assert_eq!(
            fold_ids(&editor, &mut cx),
            after,
            "a pass with nothing to change touches no fold"
        );
    }

    /// The fold diff runs at least twice per cursor move, so it has to stay
    /// linear in the number of concealed markers. A ratio of two sizes is
    /// measured rather than a duration, so the bound holds on any machine:
    /// 8x the markers costs about 8x when linear and 64x when quadratic.
    #[test]
    fn the_fold_diff_scales_linearly_with_the_markers() {
        fn fastest_diff(markers: usize) -> std::time::Duration {
            let desired: Vec<(Range<MultiBufferOffset>, SpanKind)> = (0..markers)
                .map(|index| {
                    let start = MultiBufferOffset(index * 10);
                    (start..MultiBufferOffset(index * 10 + 2), SpanKind::Marker)
                })
                .collect();
            // One marker revealed and one stale, so both sides have work.
            let existing: Vec<(Range<MultiBufferOffset>, Option<SharedString>)> = desired
                .iter()
                .skip(1)
                .map(|(range, _)| (range.clone(), Some(" ".into())))
                .chain([(MultiBufferOffset(3)..MultiBufferOffset(5), Some(" ".into()))])
                .collect();
            (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let (stale, new) = diff_folds(&existing, &desired, &HashMap::default(), &[]);
                    let elapsed = start.elapsed();
                    assert_eq!((stale.len(), new.len()), (1, 1));
                    elapsed
                })
                .min()
                .unwrap_or_default()
        }

        const SMALL: usize = 2_000;
        const LARGE: usize = SMALL * 8;
        let small = fastest_diff(SMALL);
        let large = fastest_diff(LARGE);
        let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-6);
        assert!(
            ratio < 24.0,
            "{LARGE} markers took {large:?}, {ratio:.1}x the {small:?} of {SMALL}"
        );
    }

    /// Untagged folds, the user's own or ones restored from the workspace
    /// database, stay in the fold map when they match no span. Every cursor
    /// move checks each of them against the spans, so that check has to stay
    /// linear in the note too.
    #[gpui::test]
    async fn restored_folds_keep_a_cursor_move_linear(cx: &mut TestAppContext) {
        const SMALL: usize = 25;
        const LARGE: usize = SMALL * 8;
        let (editor, mut cx) = setup(cx, "").await;
        let mut fastest_pass = |lines: usize| {
            editor.update_in(&mut cx, |editor, window, cx| {
                editor.set_text(long_note(lines), window, cx);
                let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
                let placeholder = editor.default_fold_placeholder(cx);
                let restored = buffer_snapshot
                    .text()
                    .match_indices(" and ")
                    .map(|(offset, _)| {
                        let range = MultiBufferOffset(offset + 1)..MultiBufferOffset(offset + 4);
                        Crease::simple(range, placeholder.clone())
                    })
                    .collect();
                editor
                    .display_map
                    .update(cx, |map, cx| map.fold(restored, cx));
            });
            settle(&mut cx);
            move_cursor_to(&editor, 0, &mut cx);
            (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    editor.update(&mut cx, |editor, cx| apply_folds(editor, cx));
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let small = fastest_pass(SMALL);
        let large = fastest_pass(LARGE);
        let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-6);
        assert!(
            ratio < 24.0,
            "{LARGE} lines took {large:?}, {ratio:.1}x the {small:?} of {SMALL}"
        );
        let untouched = display_text(&editor, &mut cx)
            .lines()
            .skip(1)
            .all(|line| line.contains("⋯") && !line.contains("**"));
        assert!(
            untouched,
            "restored folds stay and every other line conceals"
        );
    }

    #[gpui::test]
    async fn a_wiped_fold_set_heals_on_the_next_cursor_move(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        // `unfold_all` and vim's `zR` remove every fold, ours included
        // (§10.2).
        editor.update_in(&mut cx, |editor, _, cx| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor.display_map.update(cx, |map, cx| {
                map.unfold_intersecting([MultiBufferOffset(0)..buffer_snapshot.len()], true, cx);
            });
        });
        assert_eq!(
            display_text(&editor, &mut cx),
            NOTE,
            "the unfold sweeps the folds and the heading block alike"
        );
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n# Title\nsee  wiki  and  docs \n \nplain tail\n"
        );
    }

    /// The self-observe at `install` feeds `apply_folds` its own notify, so a
    /// pass that never reaches a fixed point would re-enter itself forever
    /// and pin the main thread inside `flush_effects`. A settled editor must
    /// carry no outstanding repair.
    #[gpui::test]
    async fn a_settled_pass_leaves_no_outstanding_repair(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update(&mut cx, |editor, _| {
            let addon = editor.addon::<MarkdownConcealAddon>().unwrap();
            assert!(
                addon.last_attempt.is_none(),
                "a converged apply should leave nothing to retry"
            );
        });
    }

    /// The heal the self-observe exists for still has to work: a fold wipe
    /// plus a plain editor notify must re-conceal, and must then settle
    /// rather than bouncing between notify and apply.
    #[gpui::test]
    async fn a_wiped_fold_set_heals_on_a_notify_and_settles(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor.display_map.update(cx, |map, cx| {
                map.unfold_intersecting([MultiBufferOffset(0)..buffer_snapshot.len()], true, cx);
            });
        });
        assert_eq!(display_text(&editor, &mut cx), NOTE);

        editor.update(&mut cx, |_, cx| cx.notify());
        cx.run_until_parked();

        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nsee  wiki  and  docs \n \nplain tail\n"
        );
        editor.update(&mut cx, |editor, _| {
            assert!(
                editor
                    .addon::<MarkdownConcealAddon>()
                    .unwrap()
                    .last_attempt
                    .is_none()
            );
        });
    }

    /// Deleting lines is the shape that used to wedge the app: the edit
    /// shifts every anchor below it while the re-parse is still debounced, so
    /// the intervening passes run against stale spans. It has to settle.
    #[gpui::test]
    async fn deleting_lines_settles_instead_of_spinning(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        move_cursor_to(&editor, 3, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(1, 0)..MultiBufferPoint::new(2, 0)]);
            });
            editor.insert("", window, cx);
        });
        settle(&mut cx);

        // The cursor is left on the `___` line, which the reveal rule shows
        // as source; everything else re-conceals against the new offsets.
        assert_eq!(display_text(&editor, &mut cx), "\n\n___\nplain tail\n");
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), "\n# Title\n \nplain tail\n");
        editor.update(&mut cx, |editor, _| {
            assert!(
                editor
                    .addon::<MarkdownConcealAddon>()
                    .unwrap()
                    .last_attempt
                    .is_none()
            );
        });
    }

    const EMAIL_NOTE: &str = "---\n\
        source:   gmail\n\
        capture:  8f3c\n\
        captured: 2026-08-28T09:12:44-07:00\n\
        title:    Renewal quote\n\
        from:     Marta Reyes <marta@acmeinsure.com>\n\
        link:     https://mail.google.com/mail/u/d/#all/198f\n\
        ---\n\
        \n\
        # Renewal quote\n\
        \n\
        ## Marta Reyes <marta@acmeinsure.com> — 2026-08-26 14:02\n\
        \n\
        Hi Diego,\n\
        \n\
        ## Diego Tavares <diego.exodo@gmail.com> — 2026-08-27 08:41\n\
        \n\
        On Wed, Marta wrote:\n\
        > quoted one\n\
        > quoted two\n\
        \n\
        Sure.\n";

    /// The V16 default open state: machinery folded into the envelope, the
    /// older reply collapsed to its header row, quoted history collapsed,
    /// the newest reply readable.
    const EMAIL_DISPLAY: &str = "     from:     Marta Reyes <marta@acmeinsure.com>\n\
        Open in Gmail ↗\n\
        \u{20}\n\
        \n\
        \n\
        \n\
        ●Marta Reyes <marta@acmeinsure.com> — 2026-08-26 14:02⋯ 3 lines\n\
        ●Diego Tavares <diego.exodo@gmail.com> — 2026-08-27 08:41\n\
        \n\
        ⋯ quoted history\n\
        \n\
        Sure.\n";

    #[gpui::test]
    async fn an_email_note_opens_as_envelope_and_spine(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 21, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), EMAIL_DISPLAY);
    }

    #[gpui::test]
    async fn a_message_header_reveals_its_source_without_expanding_the_reply(
        cx: &mut TestAppContext,
    ) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 11, &mut cx);
        let display = display_text(&editor, &mut cx);
        // The cursor's line shows its raw source (§5 R1)…
        assert!(
            display.contains("## Marta Reyes <marta@acmeinsure.com> — 2026-08-26 14:02"),
            "{display}"
        );
        // …but the reply stays collapsed: email folds are not conceal folds.
        assert!(display.contains("⋯ 3 lines"), "{display}");
        assert!(!display.contains("Hi Diego,"), "{display}");
    }

    #[gpui::test]
    async fn toggle_message_collapses_and_expands_from_header_or_body(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        // Cursor in the newest reply's body: collapse it.
        move_cursor_to(&editor, 21, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_message(editor, cx));
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("⋯ 6 lines"), "{display}");
        assert!(!display.contains("Sure."), "{display}");

        // Toggle from the header row: expand again — the quote inside keeps
        // its own collapsed state.
        move_cursor_to(&editor, 15, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_message(editor, cx));
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("Sure."), "{display}");
        assert!(display.contains("⋯ quoted history"), "{display}");

        // The older reply expands the same way.
        move_cursor_to(&editor, 11, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_message(editor, cx));
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("Hi Diego,"), "{display}");
    }

    #[gpui::test]
    async fn gutter_folding_uses_the_reply_crease(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 21, &mut cx);
        // A gutter click routes through `unfold_at` / `fold_at` (V16 §5.3).
        // Unfolding the collapsed reply also sweeps the row's conceal folds —
        // the BufferFoldToggled heal must restore them without a cursor move.
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.unfold_at(MultiBufferRow(11), window, cx)
        });
        cx.run_until_parked();
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("Hi Diego,"), "{display}");
        assert!(
            display.contains("●Marta"),
            "conceal folds must heal: {display}"
        );

        // Folding again finds the inserted crease and its placeholder.
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.fold_at(MultiBufferRow(11), window, cx)
        });
        cx.run_until_parked();
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("⋯ 3 lines"), "{display}");
        assert!(!display.contains("Hi Diego,"), "{display}");
    }

    #[gpui::test]
    async fn message_motions_step_between_headers(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 0, &mut cx);
        let cursor_row = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
            editor.update(cx, |editor, cx| {
                let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .selections
                    .newest_anchor()
                    .head()
                    .to_point(&buffer_snapshot)
                    .row
            })
        };
        editor.update_in(&mut cx, |editor, window, cx| {
            move_to_message(editor, true, window, cx)
        });
        assert_eq!(cursor_row(&editor, &mut cx), 11);
        editor.update_in(&mut cx, |editor, window, cx| {
            move_to_message(editor, true, window, cx)
        });
        assert_eq!(cursor_row(&editor, &mut cx), 15);
        editor.update_in(&mut cx, |editor, window, cx| {
            move_to_message(editor, true, window, cx)
        });
        assert_eq!(cursor_row(&editor, &mut cx), 15, "no header past the last");
        editor.update_in(&mut cx, |editor, window, cx| {
            move_to_message(editor, false, window, cx)
        });
        assert_eq!(cursor_row(&editor, &mut cx), 11);
    }

    #[gpui::test]
    async fn toggling_email_view_off_restores_plain_conceal(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 21, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_email_view(editor, cx));
        settle(&mut cx);
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("source:   gmail"), "{display}");
        assert!(display.contains("Hi Diego,"), "{display}");
        assert!(!display.contains('⋯'), "{display}");
        assert!(!display.contains('●'), "{display}");

        // Back on: the default collapsed state reimposes, as freshly opened.
        editor.update_in(&mut cx, |editor, _, cx| toggle_email_view(editor, cx));
        settle(&mut cx);
        assert_eq!(display_text(&editor, &mut cx), EMAIL_DISPLAY);
    }

    #[gpui::test]
    async fn an_email_note_is_never_modified_by_the_view(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, EMAIL_NOTE).await;
        move_cursor_to(&editor, 21, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_message(editor, cx));
        move_cursor_to(&editor, 11, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle_message(editor, cx));
        editor.update_in(&mut cx, |editor, _, cx| toggle_email_view(editor, cx));
        settle(&mut cx);
        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.buffer().read(cx).snapshot(cx).text(), EMAIL_NOTE);
            assert!(!editor.buffer().read(cx).read(cx).is_dirty());
        });
    }

    #[test]
    fn wikilink_targets_resolve_by_exact_path_then_stem() {
        let files = [
            "daily/2026-08-19.md",
            "projects/thock.md",
            "projects/thock",
            "inbox/other.md",
        ];
        let resolve = |target: &str| {
            let paths: Vec<&RelPath> = files
                .iter()
                .map(|path| RelPath::from_unix_str(path).unwrap())
                .collect();
            resolve_wikilink_target(target, paths.into_iter()).map(RelPath::as_unix_str)
        };
        assert_eq!(resolve("projects/thock.md"), Some("projects/thock.md"));
        assert_eq!(resolve("daily/2026-08-19"), Some("daily/2026-08-19.md"));
        // An extensionless exact path wins over appending `.md`.
        assert_eq!(resolve("projects/thock"), Some("projects/thock"));
        // Basename linking finds a file anywhere in the vault.
        assert_eq!(resolve("other"), Some("inbox/other.md"));
        assert_eq!(resolve("missing"), None);
        assert_eq!(resolve("../escape"), None);
    }

    #[test]
    fn stem_matching_only_resolves_to_notes() {
        let files = ["data/report.pdf", "notes/report.md"];
        let resolve = |target: &str| {
            let paths: Vec<&RelPath> = files
                .iter()
                .map(|path| RelPath::from_unix_str(path).unwrap())
                .collect();
            resolve_wikilink_target(target, paths.into_iter()).map(RelPath::as_unix_str)
        };
        // An extensionless target denotes a note: the earlier `.pdf` with the
        // same stem must not shadow the `.md` file.
        assert_eq!(resolve("report"), Some("notes/report.md"));
        // Non-md files stay reachable by writing the extension.
        assert_eq!(resolve("report.pdf"), Some("data/report.pdf"));
    }

    /// Opens `note.md` from a FakeFs vault inside a real `Workspace`, with
    /// the addon installed, so `GoToDefinition` can be dispatched through the
    /// window exactly as `g d` would be.
    async fn setup_workspace(
        cx: &mut TestAppContext,
        note: &str,
    ) -> (Entity<Workspace>, Entity<Editor>, VisualTestContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/vault",
            json!({
                "note.md": note,
                "sub": { "other.md": "# Other\n" },
                "images": { "pic.png": "png bytes" },
            }),
        )
        .await;
        let project = Project::test(fs, [Path::new("/vault")], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let mut cx = cx.clone();
        let project_path = project
            .read_with(&mut cx, |project, cx| {
                project.find_project_path("/vault/note.md", cx)
            })
            .unwrap();
        let editor = workspace
            .update_in(&mut cx, |workspace, window, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        editor.update_in(&mut cx, |editor, _, cx| {
            install(editor, test_settings(), cx)
        });
        cx.focus(&editor);
        settle(&mut cx);
        (workspace, editor, cx)
    }

    fn active_item_path(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
        workspace.update(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.project_path(cx))
                .map(|project_path| project_path.path.as_unix_str().to_string())
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    async fn go_to_definition_on_a_wikilink_opens_the_linked_note(cx: &mut TestAppContext) {
        let (workspace, editor, mut cx) = setup_workspace(cx, "see [[other]] here\n").await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_link = MultiBufferPoint::new(0, 7);
                selections.select_ranges([on_link..on_link]);
            });
        });
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "sub/other.md");
    }

    #[gpui::test]
    async fn go_to_definition_off_a_wikilink_falls_through(cx: &mut TestAppContext) {
        let (workspace, editor, mut cx) = setup_workspace(cx, "see [[other]] here\n").await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_plain_text = MultiBufferPoint::new(0, 16);
                selections.select_ranges([on_plain_text..on_plain_text]);
            });
        });
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "note.md");
    }

    #[gpui::test]
    async fn go_to_definition_on_an_unresolved_wikilink_does_nothing(cx: &mut TestAppContext) {
        // Swallowed, not propagated — and no file is created.
        let (workspace, editor, mut cx) = setup_workspace(cx, "see [[missing]] here\n").await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_link = MultiBufferPoint::new(0, 7);
                selections.select_ranges([on_link..on_link]);
            });
        });
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "note.md");
    }

    #[gpui::test]
    async fn go_to_definition_on_an_image_line_opens_the_picture(cx: &mut TestAppContext) {
        let (workspace, editor, mut cx) =
            setup_workspace(cx, "![pic](/images/pic.png)\n![gone](/images/gone.png)\n").await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_image = MultiBufferPoint::new(0, 3);
                selections.select_ranges([on_image..on_image]);
            });
        });
        cx.run_until_parked();
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "images/pic.png");

        // A picture that isn't there opens nothing and creates nothing.
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.activate_item(&editor, true, true, window, cx);
        });
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_missing = MultiBufferPoint::new(1, 3);
                selections.select_ranges([on_missing..on_missing]);
            });
        });
        cx.run_until_parked();
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "note.md");
    }

    #[gpui::test]
    async fn go_to_definition_works_with_conceal_toggled_off(cx: &mut TestAppContext) {
        let (workspace, editor, mut cx) = setup_workspace(cx, "see [[other]] here\n").await;
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let on_link = MultiBufferPoint::new(0, 7);
                selections.select_ranges([on_link..on_link]);
            });
        });
        cx.run_until_parked();
        cx.dispatch_action(GoToDefinition::default());
        cx.run_until_parked();
        assert_eq!(active_item_path(&workspace, &mut cx), "sub/other.md");
    }

    #[gpui::test]
    async fn headings_and_link_labels_are_coloured(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, NOTE).await;
        let highlighted = |editor: &mut Editor, slot: usize, cx: &mut Context<Editor>| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(slot), cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| {
                            let start = range.start.to_offset(&buffer_snapshot);
                            let end = range.end.to_offset(&buffer_snapshot);
                            NOTE[start.0..end.0].to_string()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        editor.update_in(&mut cx, |editor, _, cx| {
            assert_eq!(highlighted(editor, WIKILINK_SLOT, cx), vec!["wiki"]);
            assert_eq!(highlighted(editor, LINK_SLOT, cx), vec!["docs"]);
            let link_color = |slot: usize, cx: &mut Context<Editor>| {
                editor
                    .text_highlights(HighlightKey::ThockMarkdownConceal(slot), cx)
                    .and_then(|(style, _)| style.color)
            };
            assert_eq!(
                link_color(WIKILINK_SLOT, cx),
                link_color(LINK_SLOT, cx),
                "both link syntaxes take one colour"
            );
            assert_eq!(highlighted(editor, HEADING_SLOT, cx), vec!["Title"]);
            toggle(editor, cx);
            assert!(highlighted(editor, WIKILINK_SLOT, cx).is_empty());
            assert!(highlighted(editor, HEADING_SLOT, cx).is_empty());
        });
    }

    const HEADED: &str = "# Day planner\n- [ ] Workout\n## Calendar\n- [x] 09:00 - 17:00 Focus time\n### Reminder\nplain tail\n";

    /// Every custom block in display order as `(replaces its line, rows)`.
    fn custom_blocks(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<(bool, u32)> {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            let rows = snapshot.max_point().row().0 + 1;
            snapshot
                .blocks_in_range(DisplayRow(0)..DisplayRow(rows))
                .filter_map(|(_, block)| match block {
                    editor::display_map::Block::Custom(custom) => Some((
                        matches!(custom.placement, BlockPlacement::Replace(_)),
                        custom.height.unwrap_or(0),
                    )),
                    _ => None,
                })
                .collect()
        })
    }

    fn display_rows(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> u32 {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            snapshot.max_point().row().0 + 1
        })
    }

    const AGENTS: &str = "Plan\n\n## From your agents\n\n- claude-code@robin · Shipped #184.\n- codex@robin · Fixed it.\n";

    fn muted_ranges(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(DONE_TASK_SLOT), cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| snapshot.text_for_range(range.clone()).collect())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    async fn the_agents_section_is_drawn_as_a_footer(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, AGENTS).await;
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(true, 2)],
            "a rule row over the label row"
        );
        let text = display_text(&editor, &mut cx);
        assert!(
            text.ends_with("\nrobinShipped #184.\nrobinFixed it.\n"),
            "each name folds into its host: {text:?}"
        );
        assert_eq!(
            muted_ranges(&editor, &mut cx),
            ["Shipped #184.", "Fixed it."]
        );
        let label = editor.read_with(&cx, |editor, _| {
            let addon = editor.addon::<MarkdownConcealAddon>().unwrap();
            addon
                .headings
                .iter()
                .map(|entry| entry.agent_items)
                .collect::<Vec<_>>()
        });
        assert_eq!(label, vec![Some(2)]);
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), AGENTS);
    }

    #[gpui::test]
    async fn an_agent_line_under_the_cursor_shows_its_source(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, AGENTS).await;
        move_cursor_to(&editor, 4, &mut cx);
        let text = display_text(&editor, &mut cx);
        assert!(
            text.ends_with("\n- claude-code@robin · Shipped #184.\nrobinFixed it.\n"),
            "{text:?}"
        );
        let rows = display_rows(&editor, &mut cx);
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(false, 1)],
            "the revealed heading keeps its height under a spacer"
        );
        assert_eq!(display_rows(&editor, &mut cx), rows);
    }

    #[gpui::test]
    async fn an_agents_heading_under_a_rule_draws_no_rule_of_its_own(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(
            cx,
            "Plan\n\n___\n\n## From your agents\n- a@robin · Done.\n",
        )
        .await;
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 1)]);
    }

    #[gpui::test]
    async fn the_agents_section_follows_a_renamed_heading(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(
            cx,
            "## From your agents\n- a@robin · Old.\n\n## Agentes\n- a@robin · New.\n",
        )
        .await;
        move_cursor_to(&editor, 2, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| {
            set_agents_heading(editor, "Agentes".to_string(), cx)
        });
        settle(&mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(true, 1), (true, 2)],
            "the old heading is an ordinary H2 again"
        );
        let text = display_text(&editor, &mut cx);
        assert!(text.contains("\n• a@robin · Old.\n"), "{text:?}");
        assert!(text.ends_with("\nrobinNew.\n"), "{text:?}");
        assert_eq!(muted_ranges(&editor, &mut cx), ["New."]);
    }

    #[gpui::test]
    async fn a_hand_typed_agent_line_keeps_its_bullet_and_recedes(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "## From your agents\n- a note of my own\n").await;
        move_cursor_to(&editor, 0, &mut cx);
        move_cursor_to(&editor, 2, &mut cx);
        let text = display_text(&editor, &mut cx);
        assert!(text.contains("• a note of my own"), "{text:?}");
        assert_eq!(muted_ranges(&editor, &mut cx), ["- a note of my own"]);
    }

    #[gpui::test]
    async fn h1_and_h2_are_drawn_as_blocks_of_two_and_one_rows(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 5, &mut cx);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2), (true, 1)]);
        // Six lines and the empty last row, plus the H1's extra row.
        assert_eq!(display_rows(&editor, &mut cx), 8);
        let text = display_text(&editor, &mut cx);
        assert!(
            text.contains(" Reminder"),
            "an H3 stays a coloured line: {text:?}"
        );
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), HEADED);
    }

    #[gpui::test]
    async fn an_h1_under_a_rule_takes_no_breathing_row(cx: &mut TestAppContext) {
        const RULED: &str = "Journal entry\n\n___\n\n# Day planner\n- [ ] Workout\n";
        let (editor, mut cx) = setup(cx, RULED).await;
        move_cursor_to(&editor, 5, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(true, 1)],
            "the rule already sets the section apart"
        );
        // Six lines and the empty last row, with no extra row for the H1.
        assert_eq!(display_rows(&editor, &mut cx), 7);

        move_cursor_to(&editor, 4, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![],
            "revealed, it needs no spacer to keep its height"
        );
        assert_eq!(display_rows(&editor, &mut cx), 7);
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), RULED);
    }

    #[gpui::test]
    async fn revealing_a_heading_keeps_the_row_count(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 5, &mut cx);
        let rows = display_rows(&editor, &mut cx);

        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(false, 1), (true, 1)],
            "the H1 gives way to its source under a one-row spacer"
        );
        assert_eq!(display_rows(&editor, &mut cx), rows);
        assert!(
            display_text(&editor, &mut cx).starts_with("\n# Day planner\n"),
            "the source line shows under the spacer: {:?}",
            display_text(&editor, &mut cx)
        );

        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2)]);
        assert_eq!(display_rows(&editor, &mut cx), rows);

        move_cursor_to(&editor, 5, &mut cx);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2), (true, 1)]);
        assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), HEADED);
    }

    #[gpui::test]
    async fn source_mode_removes_the_heading_blocks(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 5, &mut cx);
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(custom_blocks(&editor, &mut cx), vec![]);
        assert!(display_text(&editor, &mut cx).starts_with("# Day planner\n"));
        editor.update_in(&mut cx, |editor, _, cx| toggle(editor, cx));
        cx.run_until_parked();
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2), (true, 1)]);
    }

    #[gpui::test]
    async fn editing_a_heading_redraws_its_block(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 0, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let end = MultiBufferPoint::new(0, 13);
                selections.select_ranges([end..end]);
            });
            editor.insert(" now", window, cx);
        });
        settle(&mut cx);
        move_cursor_to(&editor, 5, &mut cx);
        let texts = editor.read_with(&cx, |editor, _| {
            editor
                .addon::<MarkdownConcealAddon>()
                .map(|addon| {
                    addon
                        .headings
                        .iter()
                        .map(|entry| (entry.text.clone(), entry.block.is_some()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        assert_eq!(
            texts,
            vec![
                ("Day planner now".to_string(), true),
                ("Calendar".to_string(), true)
            ]
        );
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2), (true, 1)]);
    }

    fn cursor_row(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> u32 {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .selections
                .newest_anchor()
                .head()
                .to_point(&snapshot)
                .row
        })
    }

    #[gpui::test]
    async fn enter_after_a_new_heading_keeps_the_next_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "\nplain tail\n").await;
        move_cursor_to(&editor, 0, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.insert("# Title", window, cx)
        });
        settle(&mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.newline(&editor::actions::Newline, window, cx);
            editor.insert("next", window, cx);
        });
        cx.run_until_parked();
        assert!(
            display_text(&editor, &mut cx).contains("\nnext\n"),
            "the line under the heading shows: {:?}",
            display_text(&editor, &mut cx)
        );
        settle(&mut cx);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2)]);
        assert_eq!(
            display_text(&editor, &mut cx),
            "\n\nnext\nplain tail\n",
            "the heading is a block and the line under it shows"
        );
    }

    #[gpui::test]
    async fn enter_before_a_heading_keeps_its_source_on_the_cursors_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 0, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.newline(&editor::actions::Newline, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(cursor_row(&editor, &mut cx), 1);
        assert!(
            display_text(&editor, &mut cx).starts_with("\n\n# Day planner\n"),
            "the blank line, the spacer and the source: {:?}",
            display_text(&editor, &mut cx)
        );
        settle(&mut cx);
        move_cursor_to(&editor, 6, &mut cx);
        assert_eq!(
            custom_blocks(&editor, &mut cx),
            vec![(true, 2), (true, 1)],
            "both headings are blocks again once the cursor leaves"
        );
    }

    #[gpui::test]
    async fn moving_down_off_a_heading_keeps_the_cursor_visible(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, HEADED).await;
        move_cursor_to(&editor, 0, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.move_down(&zed_actions::editor::MoveDown, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(cursor_row(&editor, &mut cx), 1);
        assert_eq!(custom_blocks(&editor, &mut cx), vec![(true, 2), (true, 1)]);
        assert!(display_text(&editor, &mut cx).starts_with("\n\n- [ ] Workout\n"));

        move_cursor_to(&editor, 2, &mut cx);
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.move_down(&zed_actions::editor::MoveDown, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(cursor_row(&editor, &mut cx), 3);
    }

    #[gpui::test]
    async fn heading_colours_come_from_the_theme_when_it_defines_them(cx: &mut TestAppContext) {
        let (_editor, mut cx) = setup(cx, NOTE).await;
        cx.update(|_, cx| {
            // The base theme defines no `title.h1`, so the player slot stands.
            let player = cx.theme().players().0[1].cursor;
            let style = heading_style(1, cx);
            assert_eq!(style.color, Some(player));
            assert_eq!(style.font_weight, None);
            assert_eq!(heading_style(2, cx).font_style, None);
        });
        cx.update(|_, cx| {
            crate::thock_theme::activate_for_tests(crate::thock_theme::THOCK_DARK, cx)
        });
        cx.update(|_, cx| {
            let colors = cx.theme().colors();
            let h1 = heading_style(1, cx);
            assert_eq!(h1.color, Some(colors.text));
            assert_eq!(h1.font_weight, Some(gpui::FontWeight::SEMIBOLD));
            let h2 = heading_style(2, cx);
            assert_eq!(h2.color, Some(colors.text));
            assert_eq!(h2.font_weight, Some(gpui::FontWeight::SEMIBOLD));
            assert_eq!(h2.font_style, None);
            assert_eq!(heading_style(3, cx).color, Some(colors.text_muted));
        });
    }

    const REMINDERS: &str = "- [ ] Renew passport (@2026-11-02)\n\
                             - [ ] Call (@2026-10-22 10:00)\n\
                             - [ ] Standup (@2026-10-21 14:30)\n\
                             - [ ] Bins (@2026-10-19 18:00)\n\
                             - [x] Paid (@2026-10-19)\n\
                             Sent ~~(@2026-10-19)~~ already\n\
                             - [ ] Dentist (@17:00)\n\
                             - [ ] Taxes (@2027-12-02 9:30)\n\
                             plain tail\n";

    fn chip_states(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<ChipState> {
        editor.update(cx, |editor, _| {
            editor
                .addon::<MarkdownConcealAddon>()
                .unwrap()
                .spans
                .iter()
                .filter_map(|span| match span.kind {
                    SpanKind::Reminder { state, .. } => Some(state),
                    _ => None,
                })
                .collect()
        })
    }

    #[gpui::test]
    async fn each_reminder_state_folds_to_its_label(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, REMINDERS).await;
        move_cursor_to(&editor, 8, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ Renew passport Mon 2 Nov\n\
             \x20☐ Call Tomorrow 10:00\n\
             \x20☐ Standup Today 14:30\n\
             \x20☐ Bins Mon 19 Oct 18:00 · overdue\n\
             \x20☑ Paid Mon 19 Oct\n\
             Sent  Mon 19 Oct  already\n\
             \x20☐ Dentist 17:00 · which day?\n\
             \x20☐ Taxes Thu 2 Dec 2027 09:30\n\
             plain tail\n"
        );
        assert_eq!(
            chip_states(&editor, &mut cx),
            [
                ChipState::Upcoming,
                ChipState::Upcoming,
                ChipState::Today,
                ChipState::Overdue,
                ChipState::Closed,
                ChipState::Closed,
                ChipState::NoDay,
                ChipState::Upcoming,
            ]
        );
    }

    #[gpui::test]
    async fn a_reminders_line_shows_its_source_under_the_cursor(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] Call (@2026-10-22 10:00)\nplain tail\n").await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ Call Tomorrow 10:00\nplain tail\n"
        );
        move_cursor_to(&editor, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "- [ ] Call (@2026-10-22 10:00)\nplain tail\n"
        );
        editor.update(&mut cx, |editor, cx| {
            assert_eq!(
                editor.buffer().read(cx).snapshot(cx).text(),
                "- [ ] Call (@2026-10-22 10:00)\nplain tail\n"
            );
            assert!(!editor.buffer().read(cx).read(cx).is_dirty());
        });
    }

    #[gpui::test]
    async fn a_time_only_token_in_a_daily_note_rings_on_its_day(cx: &mut TestAppContext) {
        let settings = ConcealSettings {
            reminder_note: Some(ReminderNote {
                path: "daily/2026-10-21.md".to_string(),
                config: ReminderConfig::default(),
                vault_root: PathBuf::from("/vault"),
            }),
            ..test_settings()
        };
        let (editor, mut cx) =
            setup_with(cx, "- [ ] Dentist (@17:00)\nplain tail\n", settings).await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ Dentist Today 17:00\nplain tail\n"
        );
        assert_eq!(chip_states(&editor, &mut cx), [ChipState::Today]);
    }

    #[gpui::test]
    async fn a_carried_due_on_a_mirror_line_draws_as_a_chip(cx: &mut TestAppContext) {
        let note = "## Day planner\n\
                    ### Reminders\n\
                    - [ ] Bins · 2026-10-19 18:00 · [[reminders]] <!--rem:111111111111-->\n\
                    - [ ] Dated · 2026-10-20 · [[daily/2026-10-20]] <!--rem:222222222222-->\n\
                    - [x] Paid · 2026-10-19 · [[reminders]] <!--rem:333333333333-->\n\
                    - [ ] Typed · 2026-10-19 9:00 · [[reminders]] <!--rem:444444444444-->\n\
                    - [ ] Not · 2026-10-19 · a mirror\n\
                    plain tail\n";
        let settings = ConcealSettings {
            reminder_note: Some(ReminderNote {
                path: "daily/2026-10-21.md".to_string(),
                config: ReminderConfig::default(),
                vault_root: PathBuf::from("/vault"),
            }),
            ..test_settings()
        };
        let (editor, mut cx) = setup_with(cx, note, settings).await;
        move_cursor_to(&editor, 7, &mut cx);
        let display = display_text(&editor, &mut cx);
        assert!(
            display.contains("Bins Mon 19 Oct 18:00 · overdue · "),
            "{display}"
        );
        assert!(
            display.contains("Dated Yesterday · overdue · "),
            "{display}"
        );
        assert!(display.contains("Paid Mon 19 Oct · "), "{display}");
        assert!(
            display.contains("Typed Mon 19 Oct 09:00 · overdue · "),
            "{display}"
        );
        assert!(display.contains("Not · 2026-10-19 · a mirror"), "{display}");
        assert_eq!(
            chip_states(&editor, &mut cx),
            [
                ChipState::Overdue,
                ChipState::Overdue,
                ChipState::Closed,
                ChipState::Overdue
            ]
        );
        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.buffer().read(cx).snapshot(cx).text(), note);
        });
    }

    #[gpui::test]
    async fn a_past_days_carried_due_stays_text(cx: &mut TestAppContext) {
        let note = "## Day planner\n\
                    ### Reminders\n\
                    - [ ] Bins · 2026-10-19 · [[reminders]] <!--rem:111111111111-->\n\
                    plain tail\n";
        let settings = ConcealSettings {
            reminder_note: Some(ReminderNote {
                path: "daily/2026-10-20.md".to_string(),
                config: ReminderConfig::default(),
                vault_root: PathBuf::from("/vault"),
            }),
            ..test_settings()
        };
        let (editor, mut cx) = setup_with(cx, note, settings).await;
        move_cursor_to(&editor, 3, &mut cx);
        let display = display_text(&editor, &mut cx);
        assert!(display.contains("Bins · 2026-10-19 · "), "{display}");
        assert!(chip_states(&editor, &mut cx).is_empty());
    }

    #[gpui::test]
    async fn chips_relabel_when_the_day_turns(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] Call (@2026-10-22 10:00)\nplain tail\n").await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ Call Tomorrow 10:00\nplain tail\n"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(10 * 60 * 60));
        settle(&mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☐ Call Today 10:00\nplain tail\n"
        );
        assert_eq!(chip_states(&editor, &mut cx), [ChipState::Today]);
    }

    #[gpui::test]
    async fn a_chip_redraws_when_its_state_changes_under_the_same_label(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] Water (@2026-10-21)\nplain tail\n").await;
        move_cursor_to(&editor, 1, &mut cx);
        let chip_folds = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
            editor.update(cx, |editor, cx| {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .display_map
                    .update(cx, |map, cx| map.snapshot(cx))
                    .folds_in_range(MultiBufferOffset(0)..snapshot.len())
                    .filter(|fold| fold.placeholder.collapsed_text.as_deref() == Some("Today"))
                    .map(|fold| fold.id)
                    .collect::<Vec<_>>()
            })
        };
        let before = chip_folds(&editor, &mut cx);
        assert_eq!(before.len(), 1);
        assert_eq!(chip_states(&editor, &mut cx), [ChipState::Today]);

        editor.update(&mut cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                buffer.edit(
                    [(MultiBufferOffset(3)..MultiBufferOffset(4), "x")],
                    None,
                    cx,
                )
            });
        });
        settle(&mut cx);
        assert_eq!(chip_states(&editor, &mut cx), [ChipState::Closed]);
        let after = chip_folds(&editor, &mut cx);
        assert_eq!(after.len(), 1);
        assert_ne!(after, before, "the chip is drawn again as closed");
        editor.update(&mut cx, |editor, _| {
            let addon = editor.addon::<MarkdownConcealAddon>().unwrap();
            assert_eq!(
                addon
                    .drawn_chips
                    .iter()
                    .map(|(_, kind)| kind.clone())
                    .collect::<Vec<_>>(),
                [SpanKind::Reminder {
                    label: "Today".into(),
                    state: ChipState::Closed
                }]
            );
        });
    }

    #[gpui::test]
    async fn a_note_outside_reminder_scope_draws_no_chip(cx: &mut TestAppContext) {
        let settings = ConcealSettings {
            reminder_note: None,
            ..test_settings()
        };
        let (editor, mut cx) =
            setup_with(cx, "- [ ] Call (@2026-10-22 10:00)\nplain tail\n", settings).await;
        move_cursor_to(&editor, 1, &mut cx);
        assert_eq!(chip_states(&editor, &mut cx), []);
    }

    #[gpui::test]
    async fn a_token_in_code_or_on_a_calendar_line_stays_text(cx: &mut TestAppContext) {
        let note =
            "`(@2026-10-22)`\n- [ ] 10:00 - 10:30 Sync (@09:50) <!--gcal:abc-->\nplain tail\n";
        let (editor, mut cx) = setup(cx, note).await;
        move_cursor_to(&editor, 2, &mut cx);
        assert_eq!(chip_states(&editor, &mut cx), []);
    }

    /// `setup`, focused and with the shipped Linux keymap bound, so a
    /// keystroke resolves the way it does in the app.
    async fn setup_keyboard(
        cx: &mut TestAppContext,
        text: &str,
    ) -> (Entity<Editor>, VisualTestContext) {
        let (editor, mut cx) = setup(cx, text).await;
        cx.update(|_, cx| {
            let key_bindings = match settings::KeymapFile::load(
                include_str!("../../../assets/keymaps/default-linux.json"),
                cx,
            ) {
                settings::KeymapFileLoadResult::Success { key_bindings }
                | settings::KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => {
                    key_bindings
                }
                settings::KeymapFileLoadResult::JsonParseFailure { error } => {
                    panic!("bad keymap: {error}")
                }
            };
            cx.bind_keys(key_bindings);
        });
        cx.focus(&editor);
        settle(&mut cx);
        (editor, cx)
    }

    fn place_cursor(editor: &Entity<Editor>, row: u32, column: u32, cx: &mut VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                let point = MultiBufferPoint::new(row, column);
                selections.select_ranges([point..point]);
            });
        });
        settle(cx);
    }

    fn buffer_text(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
        editor.update(cx, |editor, cx| editor.text(cx))
    }

    fn cursor_point(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> MultiBufferPoint {
        editor.update(cx, |editor, cx| {
            let buffer_snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .selections
                .newest_anchor()
                .head()
                .to_point(&buffer_snapshot)
        })
    }

    #[gpui::test]
    async fn clicking_the_box_ticks_the_task_in_place(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] buy milk\nother\n").await;
        place_cursor(&editor, 1, 2, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), " ☐ buy milk\nother\n");
        let mut test_cx = EditorTestContext::for_editor_in(editor.clone(), &mut cx).await;
        test_cx.run_until_parked();

        // Display column 1 is where the folded `- ` ends and the box begins.
        let box_position = test_cx.pixel_position_for(DisplayPoint::new(DisplayRow(0), 1))
            + gpui::point(px(4.), px(4.));
        test_cx.simulate_mouse_down(box_position, MouseButton::Left, Modifiers::none());
        test_cx.simulate_mouse_up(box_position, MouseButton::Left, Modifiers::none());
        settle(&mut cx);

        assert_eq!(buffer_text(&editor, &mut cx), "- [x] buy milk\nother\n");
        assert_eq!(cursor_point(&editor, &mut cx), MultiBufferPoint::new(1, 2));
        assert_eq!(display_text(&editor, &mut cx), " ☑ buy milk\nother\n");

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.undo(&Default::default(), window, cx)
        });
        settle(&mut cx);
        assert_eq!(buffer_text(&editor, &mut cx), "- [ ] buy milk\nother\n");
    }

    #[gpui::test]
    async fn ctrl_enter_ticks_the_task_under_the_cursor(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_keyboard(cx, "- [ ] buy milk\n- [X] bread\n").await;
        place_cursor(&editor, 0, 9, &mut cx);
        cx.simulate_keystrokes("ctrl-enter");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [x] buy milk\n- [X] bread\n"
        );
        assert_eq!(cursor_point(&editor, &mut cx), MultiBufferPoint::new(0, 9));

        place_cursor(&editor, 1, 8, &mut cx);
        cx.simulate_keystrokes("ctrl-enter");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [x] buy milk\n- [ ] bread\n"
        );
    }

    #[gpui::test]
    async fn ctrl_enter_ticks_every_task_a_selection_covers(cx: &mut TestAppContext) {
        let note = "- [ ] one\nnot a task\n- [x] two\n```\n- [ ] code\n```\n- [ ] after\n";
        let (editor, mut cx) = setup_keyboard(cx, note).await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(0, 3)..MultiBufferPoint::new(6, 0)]);
            });
        });
        cx.simulate_keystrokes("ctrl-enter");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [x] one\nnot a task\n- [ ] two\n```\n- [ ] code\n```\n- [ ] after\n",
            "tasks in code and on the row a selection ends at the start of stay put"
        );

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.undo(&Default::default(), window, cx)
        });
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            note,
            "one undo restores both"
        );
    }

    #[gpui::test]
    async fn ctrl_enter_off_a_task_opens_a_line_below(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_keyboard(cx, "plain line\nnext\n").await;
        place_cursor(&editor, 0, 3, &mut cx);
        cx.simulate_keystrokes("ctrl-enter");
        settle(&mut cx);
        assert_eq!(buffer_text(&editor, &mut cx), "plain line\n\nnext\n");
        assert_eq!(cursor_point(&editor, &mut cx), MultiBufferPoint::new(1, 0));
    }

    #[gpui::test]
    async fn the_prefix_stays_drawn_while_the_cursor_is_in_the_text(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_keyboard(cx, "- [x] buy **milk**\n- bread\nother\n").await;
        place_cursor(&editor, 0, 9, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☑ buy **milk**\n• bread\nother\n",
            "the rest of the line reveals as before"
        );

        place_cursor(&editor, 0, 6, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☑ buy **milk**\n• bread\nother\n",
            "the text's start is not inside the prefix"
        );

        place_cursor(&editor, 1, 7, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☑ buy  milk \n• bread\nother\n"
        );

        cx.simulate_keystrokes("home");
        settle(&mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            " ☑ buy  milk \n- bread\nother\n",
            "home enters the prefix"
        );

        place_cursor(&editor, 0, 6, &mut cx);
        cx.simulate_keystrokes("left");
        settle(&mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "- [x] buy **milk**\n• bread\nother\n",
            "left from the text's start enters the prefix"
        );
    }

    #[gpui::test]
    async fn a_selection_over_the_prefix_reveals_it(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "- [ ] buy milk\nother\n").await;
        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(0, 4)..MultiBufferPoint::new(0, 9)]);
            });
        });
        settle(&mut cx);
        assert_eq!(display_text(&editor, &mut cx), "- [ ] buy milk\nother\n");
    }

    #[gpui::test]
    async fn a_fresh_task_line_keeps_its_box_drawn(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup_keyboard(cx, "- [ ] buy milk").await;
        place_cursor(&editor, 0, 14, &mut cx);
        cx.simulate_keystrokes("enter");
        // The Markdown language continues the list on Enter; the test buffer
        // has no language, so type the continuation it would have written.
        cx.simulate_input("- [ ] ");
        settle(&mut cx);
        assert_eq!(buffer_text(&editor, &mut cx), "- [ ] buy milk\n- [ ] ");
        assert_eq!(display_text(&editor, &mut cx), " ☐ buy milk\n ☐ ");
    }

    #[gpui::test]
    async fn backspace_at_the_text_start_drops_the_prefix(cx: &mut TestAppContext) {
        let note = "- [ ] buy milk\n  - note\nplain\n";
        let (editor, mut cx) = setup_keyboard(cx, note).await;
        place_cursor(&editor, 0, 6, &mut cx);
        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(buffer_text(&editor, &mut cx), "buy milk\n  - note\nplain\n");
        assert_eq!(cursor_point(&editor, &mut cx), MultiBufferPoint::new(0, 0));

        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "buy milk\n  - note\nplain\n",
            "at the start of the note there is nothing left to join"
        );

        place_cursor(&editor, 1, 4, &mut cx);
        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(buffer_text(&editor, &mut cx), "buy milk\nnote\nplain\n");

        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "buy milknote\nplain\n",
            "the next backspace joins the lines"
        );
    }

    #[gpui::test]
    async fn backspace_elsewhere_is_unchanged(cx: &mut TestAppContext) {
        let note = "- [ ] buy milk\n```\n- code\n```\n";
        let (editor, mut cx) = setup_keyboard(cx, note).await;
        place_cursor(&editor, 0, 9, &mut cx);
        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [ ] bu milk\n```\n- code\n```\n"
        );

        place_cursor(&editor, 2, 2, &mut cx);
        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [ ] bu milk\n```\n-code\n```\n",
            "a list in code is text"
        );

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections
                    .select_ranges([MultiBufferPoint::new(0, 5)..MultiBufferPoint::new(0, 6)]);
            });
        });
        cx.simulate_keystrokes("backspace");
        settle(&mut cx);
        assert_eq!(
            buffer_text(&editor, &mut cx),
            "- [ ]bu milk\n```\n-code\n```\n",
            "a selection deletes just itself"
        );
    }

    /// Installs a fresh key-value store and loads the formatting hint's
    /// counters from it, after writing `stored` there when given.
    fn load_hint(stored: Option<SlashHintCounts>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| cx.set_global(db::AppDatabase::test_new()));
        if let Some(stored) = stored {
            let store = cx.update(|_, cx| KeyValueStore::global(cx));
            let payload = serde_json::to_string(&stored).unwrap();
            gpui::block_on(store.write_kvp(SLASH_HINT_KEY.to_string(), payload)).unwrap();
        }
        cx.update(|_, cx| load_slash_hint(cx));
        cx.run_until_parked();
    }

    fn stored_hint(cx: &mut VisualTestContext) -> Option<SlashHintCounts> {
        cx.run_until_parked();
        let store = cx.update(|_, cx| KeyValueStore::global(cx));
        store
            .read_kvp(SLASH_HINT_KEY)
            .unwrap()
            .map(|value| serde_json::from_str(&value).unwrap())
    }

    #[gpui::test]
    async fn the_hint_draws_on_an_empty_line(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "first\n\nthird\n").await;
        load_hint(None, &mut cx);
        place_cursor(&editor, 1, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "first\nType / for formatting\nthird\n"
        );
        assert_eq!(buffer_text(&editor, &mut cx), "first\n\nthird\n");
        assert_eq!(
            stored_hint(&mut cx),
            Some(SlashHintCounts {
                picks: 0,
                sightings: 1
            })
        );

        editor.update_in(&mut cx, |editor, window, cx| editor.insert("x", window, cx));
        settle(&mut cx);
        assert_eq!(display_text(&editor, &mut cx), "first\nx\nthird\n");

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.backspace(&Default::default(), window, cx)
        });
        settle(&mut cx);
        place_cursor(&editor, 0, 0, &mut cx);
        place_cursor(&editor, 1, 0, &mut cx);
        assert_eq!(
            stored_hint(&mut cx).map(|counts| counts.sightings),
            Some(1),
            "coming back to the same line is not a new sighting"
        );
    }

    #[gpui::test]
    async fn the_hint_retires_after_ten_sightings(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "\nmiddle\n\n").await;
        load_hint(
            Some(SlashHintCounts {
                picks: 0,
                sightings: 8,
            }),
            &mut cx,
        );
        place_cursor(&editor, 2, 0, &mut cx);
        place_cursor(&editor, 0, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "Type / for formatting\nmiddle\n\n",
            "the tenth sighting still draws"
        );
        place_cursor(&editor, 2, 0, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), "\nmiddle\n\n");
        assert_eq!(
            stored_hint(&mut cx),
            Some(SlashHintCounts {
                picks: 0,
                sightings: 10
            })
        );
    }

    #[gpui::test]
    async fn the_hint_retires_after_three_picks(cx: &mut TestAppContext) {
        let (editor, mut cx) = setup(cx, "\nmiddle\n").await;
        load_hint(
            Some(SlashHintCounts {
                picks: 2,
                sightings: 0,
            }),
            &mut cx,
        );
        place_cursor(&editor, 0, 0, &mut cx);
        assert_eq!(
            display_text(&editor, &mut cx),
            "Type / for formatting\nmiddle\n"
        );
        cx.update(|_, cx| record_slash_pick(cx));
        place_cursor(&editor, 1, 0, &mut cx);
        place_cursor(&editor, 0, 0, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), "\nmiddle\n");
        assert_eq!(
            stored_hint(&mut cx),
            Some(SlashHintCounts {
                picks: 3,
                sightings: 1
            })
        );
    }

    #[gpui::test]
    async fn no_hint_with_conceal_off(cx: &mut TestAppContext) {
        let settings = ConcealSettings {
            conceal: false,
            ..test_settings()
        };
        let (editor, mut cx) = setup_with(cx, "first\n\n", settings).await;
        load_hint(None, &mut cx);
        place_cursor(&editor, 1, 0, &mut cx);
        assert_eq!(display_text(&editor, &mut cx), "first\n\n");
    }
}
