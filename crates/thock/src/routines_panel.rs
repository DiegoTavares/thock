//! The Routines panel (V7 spec §7.4): the generic navigation panel. Each
//! enabled Routine contributes one section — quick links, skills — rendered
//! from its on-disk `routine.toml`. The panel also hosts discovery ("In this
//! vault"), activation, removal, and the New Routine entry points.
//!
//! This is the evolution of the V1 Timeline panel; its dock identity
//! (persisted keys, activation priority) is deliberately unchanged.

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, Utc};
use fs::Fs;
use gpui::{
    Action, App, AsyncWindowContext, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, KeyContext, Pixels, PromptLevel, SharedString, Subscription, Task,
    WeakEntity, Window, actions, px,
};
use menu::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::Project;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::Arc;
use ui::prelude::*;
use ui::{
    Button, Divider, Icon, IconButton, IconSize, KeyBinding, Label, ListItem, Tooltip, rems_from_px,
};
use util::ResultExt as _;
use workspace::dock::{DockPosition, Panel, PanelEvent};
use workspace::notifications::NotificationId;
use workspace::{OpenOptions, OpenVisible, Toast, Workspace};

use crate::agent_panel::RunSkill;
use crate::bridge_service::{
    self, BridgeService, BridgeState, ClientView, ConnectOtherAgent, ShowAgentDetails,
};
use crate::chat_panel::ChatPanel;
use crate::getting_started;
use crate::notes::{EnsureNoteOutcome, NoteKind, TimelineEntry, ensure_note};
use crate::routine_collections::{
    CollectionEntry, CollectionItems, CollectionView, load_collection,
};
use crate::routines::{
    self, DiscoveredRoutine, LinkKind, RoutineLink, RoutineLoad, RoutineManifest, RoutineSkill,
};
use crate::thock_theme::UNFOCUSED_SELECTION_OPACITY;
use crate::vault::{OnboardingState, Vault, VaultStatus, scaffold_vault};
use crate::vault_role::{self, NotHere};
use crate::web_pane::{self, LinkRoute, WebPaneView};

// The pre-V7 key, kept verbatim so the dock's persisted layout survives the
// panel's rename.
const ROUTINES_PANEL_KEY: &str = "ThockTimelinePanel";

actions!(
    thock,
    [
        /// Toggles focus on the Thock routines panel.
        ToggleFocus,
        /// Opens today's daily note, creating it if needed.
        OpenToday,
        /// Opens yesterday's daily note, creating it if needed.
        OpenYesterday,
        /// Opens tomorrow's daily note, creating it if needed.
        OpenTomorrow,
        /// Opens this week's weekly note, creating it if needed.
        OpenThisWeek,
        /// Opens last week's weekly note, creating it if needed.
        OpenLastWeek,
        /// Creates a new Routine with your agent (the New Routine ritual).
        NewRoutine,
        /// Opens the selected ritual's instructions so you can read or change them.
        ViewSkill,
        /// Hides the selected group of extra notes or setup steps.
        CollapseGroup,
        /// Shows what the selected group of extra notes or setup steps holds.
        ExpandGroup,
        /// Opens the introduction to Thock in your browser.
        OpenGuide,
        /// Opens the customize guide — themes, text size, and keyboard shortcuts.
        OpenCustomize,
        /// Hides the Getting started list from the routines panel.
        HideGettingStarted
    ]
);

/// Opens a Routine quick link by the stable ids declared in `routine.toml`,
/// for user keybindings (V7 §7.5), e.g.
/// `["thock::OpenLink", { "routine": "timeline", "link": "today" }]`.
#[derive(Clone, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = thock)]
#[serde(deny_unknown_fields)]
pub struct OpenLink {
    pub routine: String,
    pub link: String,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<RoutinesPanel>(window, cx);
        });
        register_open_action::<OpenToday>(workspace, TimelineEntry::Today);
        register_open_action::<OpenYesterday>(workspace, TimelineEntry::Yesterday);
        register_open_action::<OpenTomorrow>(workspace, TimelineEntry::Tomorrow);
        register_open_action::<OpenThisWeek>(workspace, TimelineEntry::ThisWeek);
        register_open_action::<OpenLastWeek>(workspace, TimelineEntry::LastWeek);
        workspace.register_action(|workspace, action: &OpenLink, window, cx| {
            if let Some(panel) = workspace.panel::<RoutinesPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.open_link_by_id(action.routine.clone(), action.link.clone(), window, cx);
                });
            }
        });
        workspace.register_action(|workspace, _: &NewRoutine, window, cx| {
            crate::agent_panel::AgentPanel::launch_in_workspace(
                workspace,
                new_routine_launch_request(),
                window,
                cx,
            );
        });
        workspace.register_action(|workspace, _: &OpenGuide, _window, cx| {
            if let Some(panel) = workspace.panel::<RoutinesPanel>(cx) {
                panel.update(cx, |panel, cx| panel.open_guide(cx));
            }
        });
        workspace.register_action(|workspace, _: &OpenCustomize, window, cx| {
            if let Some(panel) = workspace.panel::<RoutinesPanel>(cx) {
                panel.update(cx, |panel, cx| panel.open_customize(window, cx));
            }
        });
        workspace.register_action(|workspace, _: &HideGettingStarted, _window, cx| {
            if let Some(panel) = workspace.panel::<RoutinesPanel>(cx) {
                panel.update(cx, |panel, cx| panel.hide_getting_started(cx));
            }
        });
    })
    .detach();
}

fn register_open_action<A: Action>(workspace: &mut Workspace, entry: TimelineEntry) {
    workspace.register_action(move |workspace, _: &A, window, cx| {
        if let Some(panel) = workspace.panel::<RoutinesPanel>(cx) {
            panel.update(cx, |panel, cx| panel.open_note(entry, window, cx));
        }
    });
}

/// Opens the note of `kind` for `date` in `workspace`, creating it from the
/// vault's template when it is missing. A missing template still yields a
/// note and a toast; a failure surfaces as a workspace error.
pub(crate) fn open_vault_note(
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    vault: Vault,
    kind: NoteKind,
    date: NaiveDate,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let time = Local::now().time();
    let ensure_note =
        cx.background_spawn(async move { ensure_note(&fs, &vault, kind, date, time).await });
    window.spawn(cx, async move |cx| match ensure_note.await {
        Ok((path, outcome)) => {
            if outcome != EnsureNoteOutcome::AlreadyExisted {
                workspace
                    .update(cx, |workspace, cx| {
                        crate::notes::announce_note(workspace.project(), &path, cx)
                    })
                    .log_err();
            }
            if outcome == EnsureNoteOutcome::CreatedWithoutTemplate {
                workspace
                    .update(cx, |workspace, cx| {
                        struct TemplateMissingToast;
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<TemplateMissingToast>(),
                                "The note template is missing, so an empty note was created.",
                            )
                            .autohide(),
                            cx,
                        );
                    })
                    .log_err();
            }
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        path,
                        OpenOptions {
                            visible: Some(OpenVisible::All),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                })?
                .await?;
            Ok(())
        }
        Err(error) => {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_error(format!("Couldn't open the note: {error}"), cx);
                })
                .log_err();
            Err(error)
        }
    })
}

fn new_routine_launch_request() -> crate::agent_panel::LaunchRequest {
    crate::agent_panel::LaunchRequest {
        title: "New Routine".to_string(),
        kickoff: Some(crate::agent::run_skill_kickoff(
            routines::NEW_ROUTINE_SKILL_PATH,
        )),
        tier: crate::agent::ModelTier::Default,
    }
}

/// The Routine `icon` field's named subset of `IconName` (V7 decision 10).
/// Unknown names and `None` fall back to `Blocks`. `ROUTINES.md` documents
/// the list.
/// An icon a manifest can ask for. Most are `IconName` variants, but a few
/// useful glyphs (the browser link's `html`) only exist in the file-type icon
/// set, which has no enum variant — hence the asset-path arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowIcon {
    Named(IconName),
    Path(&'static str),
}

impl RowIcon {
    fn build(self) -> Icon {
        match self {
            Self::Named(name) => Icon::new(name),
            Self::Path(path) => Icon::from_path(path),
        }
    }
}

/// Resolves a manifest `icon = "…"` name. Aliases cover the names that don't
/// match an `IconName` one-for-one; everything else is looked up as a
/// snake_case `IconName`, so a Routine author can reach the whole icon set
/// without the app maintaining a whitelist. Unknown names resolve to `None`
/// so the caller can fall back to its own default.
fn manifest_icon(name: &str) -> Option<RowIcon> {
    match name {
        "todo" => Some(RowIcon::Named(IconName::ListTodo)),
        "html" => Some(RowIcon::Path("icons/file_icons/html.svg")),
        other => IconName::from_str(other).ok().map(RowIcon::Named),
    }
}

fn routine_icon(name: Option<&str>) -> RowIcon {
    name.and_then(manifest_icon)
        .unwrap_or(RowIcon::Named(IconName::Blocks))
}

/// A browser link opens a Routine's generated site, a dashboard, so it
/// takes a grid rather than a code glyph.
const DASHBOARD_ICON: &str = "icons/thock/dashboard.svg";

/// A quick link's icon: the manifest's override, else a default that reflects
/// where the link goes — a note, some other file, or out to the browser.
fn link_icon(link: &RoutineLink) -> RowIcon {
    link.icon
        .as_deref()
        .and_then(manifest_icon)
        .unwrap_or_else(|| match link.kind {
            LinkKind::Browser => RowIcon::Path(DASHBOARD_ICON),
            LinkKind::Editor | LinkKind::Preview if link.action.is_some() => {
                RowIcon::Named(IconName::ArrowRight)
            }
            LinkKind::Editor | LinkKind::Preview => {
                if link.open.ends_with(".md") {
                    RowIcon::Named(IconName::Notepad)
                } else {
                    RowIcon::Named(IconName::FileCode)
                }
            }
        })
}

/// A ritual's default glyph: a bolt drawn with the note glyphs' 1.2pt
/// stroke and extent, so the verbs sit at the same weight as the notes.
const RITUAL_ICON: &str = "icons/thock/bolt.svg";

/// A skill's icon: the manifest's override, else a glyph that says what the
/// row *does*. Rituals get the bolt, a run glyph that is not a triangle, so
/// a verb never reads like a collapsed disclosure or one of the note rows
/// above it; setup steps get the settings glyph.
fn skill_icon(skill: &RoutineSkill) -> RowIcon {
    skill
        .icon
        .as_deref()
        .and_then(manifest_icon)
        .unwrap_or(if skill.kind.is_setup() {
            RowIcon::Named(IconName::Settings)
        } else {
            RowIcon::Path(RITUAL_ICON)
        })
}

/// A skill row's glyph, in muted ink like every other row's. A ritual's
/// turns accent while the row is selected or hovered, so the rail's colour
/// is where the keys or the pointer are, not on every verb at once.
fn ritual_glyph(icon: RowIcon, ritual: bool, selected: bool) -> AnyElement {
    let glyph = |color| icon.build().size(IconSize::XSmall).color(color);
    if !ritual {
        return glyph(Color::Muted).into_any_element();
    }
    if selected {
        return glyph(Color::Accent).into_any_element();
    }
    div()
        .relative()
        .child(glyph(Color::Muted))
        .child(
            div()
                .absolute()
                .inset_0()
                .opacity(0.)
                .group_hover("list_item", |this| this.opacity(1.))
                .child(glyph(Color::Accent)),
        )
        .into_any_element()
}

fn disclosure_icon(expanded: bool) -> IconName {
    if expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    }
}

/// The glyph a group row leads with: its disclosure chevron, except the
/// Setup group, which runs setup steps and says so with their glyph.
fn group_lead_icon(key: &str, expanded: bool) -> IconName {
    if key == SETUP_GROUP {
        IconName::Settings
    } else {
        disclosure_icon(expanded)
    }
}

/// Zone captions. They separate a Routine's destinations from its verbs, and
/// only appear when a section actually holds both.
const NOTES_CAPTION: &str = "Notes";
const RITUALS_CAPTION: &str = "Rituals";
/// The implicit group every `kind = "setup"` skill lands in.
const SETUP_GROUP: &str = "Setup";

/// Groups are keyed per Routine; the separator is a character no manifest
/// label can contain.
fn group_key(routine_id: &str, label: &str) -> String {
    format!("{routine_id}\u{1}{label}")
}

/// Group keys for collection rows. The prefix is a character no manifest
/// label can contain, so a collection or one of its field values can never
/// share a disclosure state with a `[[link]]` group of the same name.
fn collection_group_key(collection_id: &str) -> String {
    format!("\u{2}{collection_id}")
}

fn collection_subgroup_key(collection_id: &str, label: &str) -> String {
    format!("\u{2}{collection_id}\u{2}{label}")
}

/// The pseudo section id the Getting started rows use in nav keys; not a
/// Routine, so it can never collide with one (routine ids are directory
/// names, and this one contains no files).
const GETTING_STARTED_SECTION_ID: &str = "\u{1}getting-started";

/// The first-run checklist's four steps (V18 §5.4), in render order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GettingStartedStep {
    Introduction,
    Customize,
    Agent,
    Tour,
}

impl GettingStartedStep {
    const ALL: [Self; 4] = [Self::Introduction, Self::Customize, Self::Agent, Self::Tour];

    fn key(self) -> &'static str {
        match self {
            Self::Introduction => "introduction",
            Self::Customize => "customize",
            Self::Agent => "agent",
            Self::Tour => "tour",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Introduction => "Read the introduction",
            Self::Customize => "Customize",
            Self::Agent => "Connect your agent",
            Self::Tour => "Take the tour",
        }
    }

    fn done(self, steps: getting_started::Steps) -> bool {
        match self {
            Self::Introduction => steps.introduction,
            Self::Customize => steps.customize,
            Self::Agent => steps.agent,
            Self::Tour => steps.tour,
        }
    }
}

/// What a row *is*, independent of where it currently sits. Opening or
/// closing a group renumbers everything below it, so the cursor is re-found
/// by this rather than left on a stale index.
fn row_key(row: &NavRow) -> String {
    match &row.kind {
        NavRowKind::Link(link) => nav_key(&row.routine_id, "link", &link.id),
        NavRowKind::Skill(skill) => nav_key(&row.routine_id, "skill", &skill.id),
        NavRowKind::Group(key) => nav_key(&row.routine_id, "group", key),
        NavRowKind::Entry(entry) => nav_key(&row.routine_id, "entry", &entry.link_id),
        NavRowKind::GettingStarted(step) => nav_key(&row.routine_id, "step", step.key()),
        NavRowKind::BridgeStatus => nav_key(&row.routine_id, "bridge", "status"),
        NavRowKind::BridgeClient(name) => nav_key(&row.routine_id, "client", name),
    }
}

fn nav_key(routine_id: &str, tag: &str, id: &str) -> String {
    format!("{routine_id}\u{1}{tag}\u{1}{id}")
}

/// Where the cursor belongs once the row list has changed shape: back on the
/// row it was on, or — when that row went away with the group that held it —
/// on the group's own row.
fn reanchor_selection(rows: &[NavRow], anchor: &str, group_row: &str) -> Option<usize> {
    rows.iter()
        .position(|row| row_key(row) == anchor)
        .or_else(|| rows.iter().position(|row| row_key(row) == group_row))
}

/// A Routine section in display order (V11 §4): the destinations it wants in
/// reach, then the groups holding the ones it doesn't, then its rituals, then
/// the collapsed Setup row. Captions appear only when a section holds both
/// places and verbs — with nothing to separate they would be decoration.
/// Collections sit with the places, after the link groups; an empty one
/// (no notes in its folder yet) takes no row.
/// The Agents Routine's server as its section shows it (V55 §11).
#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeSummary {
    state: BridgeState,
    clients: Vec<ClientView>,
}

impl BridgeSummary {
    fn of(service: &BridgeService) -> Self {
        Self {
            state: service.state().clone(),
            clients: service.clients(),
        }
    }
}

/// The group row that lists the paired machines.
const CONNECTED_AGENTS_GROUP: &str = "Connected agents";

fn section_items(
    manifest: &RoutineManifest,
    expanded_groups: &HashSet<String>,
    collections: &[CollectionView],
    bridge: Option<&BridgeSummary>,
) -> Vec<SectionItem> {
    fn item(kind: SectionItemKind) -> SectionItem {
        SectionItem {
            group: None,
            depth: 0,
            kind,
        }
    }
    fn group(key: String, label: SharedString, expanded: bool) -> SectionItemKind {
        SectionItemKind::Group {
            key: key.into(),
            label,
            expanded,
        }
    }
    let is_expanded = |key: &str| expanded_groups.contains(&group_key(manifest.id.as_str(), key));
    let collections: Vec<&CollectionView> = collections
        .iter()
        .filter(|collection| !collection.is_empty())
        .collect();

    let mut items = Vec::new();
    let (rituals, setup_skills): (Vec<&RoutineSkill>, Vec<&RoutineSkill>) = manifest
        .skills
        .iter()
        .partition(|skill| !skill.kind.is_setup());
    let captioned =
        (!manifest.links.is_empty() || !collections.is_empty()) && !manifest.skills.is_empty();

    // The server's status row sits above the Routine's links, and the paired
    // machines behind a collapsed row, so the rail says what the desk is
    // doing before it says where to go.
    if manifest.id == bridge_service::AGENTS_ROUTINE_ID
        && let Some(bridge) = bridge
    {
        items.push(item(SectionItemKind::BridgeStatus(
            bridge.state.label(bridge.clients.len()).into(),
        )));
        if !bridge.clients.is_empty() {
            let expanded = is_expanded(CONNECTED_AGENTS_GROUP);
            items.push(item(group(
                CONNECTED_AGENTS_GROUP.to_string(),
                CONNECTED_AGENTS_GROUP.into(),
                expanded,
            )));
            if expanded {
                items.extend(bridge.clients.iter().map(|client| SectionItem {
                    group: Some(CONNECTED_AGENTS_GROUP.into()),
                    depth: 1,
                    kind: SectionItemKind::BridgeClient(client.clone()),
                }));
            }
        }
    }
    if captioned {
        items.push(item(SectionItemKind::Caption(NOTES_CAPTION.into())));
    }
    for link in manifest.links.iter().filter(|link| link.group.is_none()) {
        items.push(item(SectionItemKind::Link(link.clone())));
    }
    let mut labels: Vec<&str> = Vec::new();
    for label in manifest
        .links
        .iter()
        .filter_map(|link| link.group.as_deref())
    {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    for label in labels {
        let members = manifest
            .links
            .iter()
            .filter(|link| link.group.as_deref() == Some(label));
        let expanded = is_expanded(label);
        let key: SharedString = label.to_string().into();
        items.push(item(group(label.to_string(), key.clone(), expanded)));
        if expanded {
            items.extend(members.map(|link| SectionItem {
                group: Some(key.clone()),
                depth: 1,
                kind: SectionItemKind::Link(link.clone()),
            }));
        }
    }
    for collection in collections {
        let key = collection_group_key(&collection.id);
        let expanded = is_expanded(&key);
        items.push(item(group(
            key.clone(),
            collection.name.clone().into(),
            expanded,
        )));
        if !expanded {
            continue;
        }
        let key: SharedString = key.into();
        match &collection.items {
            CollectionItems::Flat(entries) => {
                items.extend(entries.iter().map(|entry| SectionItem {
                    group: Some(key.clone()),
                    depth: 1,
                    kind: SectionItemKind::Entry(entry.clone()),
                }));
            }
            CollectionItems::Grouped(groups) => {
                for subgroup in groups {
                    let subkey = collection_subgroup_key(&collection.id, &subgroup.label);
                    let sub_expanded = is_expanded(&subkey);
                    items.push(SectionItem {
                        group: Some(key.clone()),
                        depth: 1,
                        kind: group(subkey.clone(), subgroup.label.clone().into(), sub_expanded),
                    });
                    if sub_expanded {
                        let subkey: SharedString = subkey.into();
                        items.extend(subgroup.entries.iter().map(|entry| SectionItem {
                            group: Some(subkey.clone()),
                            depth: 2,
                            kind: SectionItemKind::Entry(entry.clone()),
                        }));
                    }
                }
            }
        }
    }

    if captioned && !rituals.is_empty() {
        items.push(item(SectionItemKind::Caption(RITUALS_CAPTION.into())));
    }
    for skill in rituals {
        items.push(item(SectionItemKind::Skill(skill.clone())));
    }
    if !setup_skills.is_empty() {
        let expanded = is_expanded(SETUP_GROUP);
        items.push(item(group(
            SETUP_GROUP.to_string(),
            SETUP_GROUP.into(),
            expanded,
        )));
        if expanded {
            items.extend(setup_skills.into_iter().map(|skill| SectionItem {
                group: Some(SETUP_GROUP.into()),
                depth: 1,
                kind: SectionItemKind::Skill(skill.clone()),
            }));
        }
    }
    items
}

/// A zone caption. Not a row: it takes no selection and can't be collapsed,
/// which is the whole reason it replaced the old "Skills" folder entry. Its
/// muted face and the indent of the rows under it are what group them. It
/// takes the Backlog's group-caption style, so both panes share one caption.
fn render_caption(label: SharedString, cx: &App) -> AnyElement {
    let caption = SharedString::from(label.to_uppercase());
    div()
        .debug_selector(move || format!("thock-rail-caption-{label}"))
        .pl(px(14.))
        .pt_2()
        .pb_1()
        .text_size(rems(0.75))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().colors().text_muted)
        .child(caption)
        .into_any_element()
}

/// Shows the routines panel (opening the left dock) and the Desk (the right
/// dock) when the workspace is a vault. Called once at startup after all
/// panels are registered, so the navigation rail — not the file tree — is
/// what a vault opens on.
pub fn show_panel_if_vault(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let is_vault = workspace
        .visible_worktrees(cx)
        .next()
        .is_some_and(|worktree| {
            matches!(
                Vault::detect(&worktree.read(cx).abs_path()),
                VaultStatus::Valid(_)
            )
        });
    if is_vault {
        workspace.open_panel::<RoutinesPanel>(window, cx);
        workspace.open_panel::<crate::desk_panel::DeskPanel>(window, cx);
    }
}

/// One keyboard-navigable row of the panel: a Routine's link, skill, or the
/// disclosure row standing in for a collapsed group. The flat list
/// generalizes the old fixed Timeline cursor (V7 §7.4).
enum NavRowKind {
    Link(RoutineLink),
    Skill(RoutineSkill),
    /// A disclosure row, by its group key.
    Group(SharedString),
    /// A note listed by a `[[collection]]`.
    Entry(CollectionEntry),
    GettingStarted(GettingStartedStep),
    /// The Agents Routine's status row; `enter` opens *Connect an agent*.
    BridgeStatus,
    /// A paired machine, by name; `enter` opens its details.
    BridgeClient(String),
}

struct NavRow {
    routine_id: String,
    /// The key of the expanded group the row lives inside, so `left` on a
    /// member can close the group it came from.
    group: Option<SharedString>,
    kind: NavRowKind,
}

/// The keyboard row for a section item; captions have none.
fn nav_row(routine_id: &str, item: SectionItem) -> Option<NavRow> {
    let kind = match item.kind {
        SectionItemKind::Caption(_) => return None,
        SectionItemKind::Link(link) => NavRowKind::Link(link),
        SectionItemKind::Skill(skill) => NavRowKind::Skill(skill),
        SectionItemKind::Entry(entry) => NavRowKind::Entry(entry),
        SectionItemKind::Group { key, .. } => NavRowKind::Group(key),
        SectionItemKind::BridgeStatus(_) => NavRowKind::BridgeStatus,
        SectionItemKind::BridgeClient(client) => NavRowKind::BridgeClient(client.name),
    };
    Some(NavRow {
        routine_id: routine_id.to_string(),
        group: item.group,
        kind,
    })
}

/// One rendered entry of a Routine section, in display order. Captions are
/// not selectable, so the keyboard row list is this list minus its captions
/// — deriving both from a single walk is what keeps the rendered order and
/// the cursor indices from drifting apart.
struct SectionItem {
    /// The key of the collapsible group the item sits inside, if any.
    group: Option<SharedString>,
    /// Nesting below the section's top level, for indentation.
    depth: usize,
    kind: SectionItemKind,
}

enum SectionItemKind {
    Caption(SharedString),
    Link(RoutineLink),
    Skill(RoutineSkill),
    Entry(CollectionEntry),
    /// `key` identifies the group in `expanded_groups`; `label` is what
    /// the row shows. They differ only for collections.
    Group {
        key: SharedString,
        label: SharedString,
        expanded: bool,
    },
    /// The agents bridge's state, as words.
    BridgeStatus(SharedString),
    BridgeClient(ClientView),
}

/// What this computer keeps up to date in the vault's folder when it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upkeep {
    /// Every file the app ships.
    Files,
    /// In a copy, only the links that don't travel.
    Links,
}

pub struct RoutinesPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    vault_status: VaultStatus,
    /// Content fingerprint of `routines/*/routine.toml` and the pending
    /// ready markers; folded into the refresh snapshot so a new or edited
    /// definition re-renders without a registry write (V7 §9 trap 2).
    fingerprint: Vec<(String, String)>,
    /// What was last begun for the vault as it is configured now.
    upkeep: Option<Upkeep>,
    /// Keyboard cursor over the flat row list. `None` means the highlight
    /// follows whichever link matches the active editor item.
    selected_index: Option<usize>,
    /// Whether focus was inside the panel at the last render, which decides
    /// how strongly the selected row is drawn.
    focused: bool,
    /// Enabled Routines in registry order — live manifests or visible error
    /// entries, reloaded whenever the refresh snapshot changes.
    routines: Vec<RoutineLoad>,
    /// Valid-or-broken `routine.toml` findings in the vault that aren't
    /// registered yet — the picker's "In this vault" group.
    discovered: Vec<DiscoveredRoutine>,
    /// Catalog Routines without an enabled registry entry.
    addable_catalog: Vec<RoutineManifest>,
    /// Vault-relative paths whose newer shipped version waits under
    /// `.thock/pending/` for the Update Rituals ritual (V29); drives the
    /// "Updates available" row. Folded into the refresh fingerprint.
    pending_updates: Vec<String>,
    /// Sections start expanded; this tracks the ones the user collapsed.
    collapsed_routines: HashSet<String>,
    /// Groups (demoted links, setup steps, collections) start collapsed;
    /// this tracks the ones the user opened, keyed by `group_key`.
    expanded_groups: HashSet<String>,
    /// Loaded `[[collection]]` rows per Routine id, in manifest order.
    collections: HashMap<String, Vec<CollectionView>>,
    /// The in-flight collection reload. Replacing it cancels the previous
    /// one, which is right: every reload reads the whole folder set.
    collections_task: Option<Task<()>>,
    show_add_routines: bool,
    /// Ready markers already offered with a toast this session, so a marker
    /// awaiting activation doesn't re-toast on every refresh.
    ready_toasted: HashSet<String>,
    /// The first-run Getting started checklist (V18 §5.4), `None` while
    /// inactive. Re-derived off the UI thread whenever the refresh snapshot
    /// or the agent connection changes.
    getting_started: Option<getting_started::Steps>,
    position: DockPosition,
    /// Whether an onboarding marker/expiry check is mid-flight. Checks are
    /// serialized (never cancelled): a cancelled check could persist a state
    /// transition and die before its one-shot effect (the tour, the expiry
    /// re-prompt) fires, silently eating it. Serializing also keeps this
    /// panel's registry read-modify-writes from racing each other.
    onboarding_check_running: bool,
    /// A check was requested while one was running; run one more when it
    /// finishes so the latest filesystem state is always observed.
    onboarding_recheck: bool,
    /// The chat, for the running dot on a ritual's row (V44 §5.13).
    chat: Option<Entity<ChatPanel>>,
    /// The agents bridge's state, for the Agents section's rows; refreshed
    /// whenever the service changes.
    bridge_summary: Option<BridgeSummary>,
    _subscriptions: Vec<Subscription>,
}

/// A not-yet-onboarded Routine whose marker/expiry needs checking (V5 §7.4).
struct OnboardingCandidate {
    routine_id: String,
    routine_name: String,
    /// Vault-relative explainer doc — the capabilities tour.
    doc: String,
    /// Vault-relative onboarding skill file.
    onboarding_file: String,
    state: Option<OnboardingState>,
    installed_at: Option<DateTime<Utc>>,
}

impl RoutinesPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            RoutinesPanel::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let workspace_entity = cx.entity();
        let chat = ChatPanel::in_workspace(workspace);
        let bridge = bridge_service::service_for_project(&project, cx);
        cx.new(|cx| {
            // A ritual's row shows a dot while its session runs (V44 §5.13).
            let chat_subscription = chat
                .as_ref()
                .map(|chat| cx.observe(chat, |_, _, cx| cx.notify()));
            let bridge_subscription = bridge.as_ref().map(|bridge| {
                cx.observe(bridge, |this: &mut Self, bridge, cx| {
                    this.bridge_summary = Some(BridgeSummary::of(bridge.read(cx)));
                    cx.notify();
                })
            });
            let bridge_summary = bridge
                .as_ref()
                .map(|bridge| BridgeSummary::of(bridge.read(cx)));
            let project_subscription =
                cx.subscribe_in(&project, window, |this: &mut Self, _, event, window, cx| {
                    if matches!(
                        event,
                        project::Event::WorktreeAdded(_)
                            | project::Event::WorktreeRemoved(_)
                            | project::Event::WorktreeUpdatedEntries(..)
                    ) {
                        this.refresh_vault_status(cx);
                        // The marker dir lives inside the worktree, so entry
                        // updates double as the onboarding file-watch.
                        this.schedule_onboarding_check(window, cx);
                    }
                    if let project::Event::WorktreeUpdatedEntries(_, changes) = event
                        && this.touches_collection(
                            changes.iter().map(|(path, _, _)| path.as_unix_str()),
                        )
                    {
                        this.reload_collections(cx);
                    }
                });
            // On active-item changes, drop the keyboard cursor so the
            // highlight goes back to following the open note.
            let workspace_subscription = cx.subscribe(
                &workspace_entity,
                |this: &mut Self, _, event: &workspace::Event, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged) {
                        this.selected_index = None;
                        cx.notify();
                    }
                },
            );
            // The connect flow saving a global default writes outside the
            // vault, so no worktree event fires — the epoch global is how
            // the checklist's "Connect your agent" row learns about it.
            let connection_subscription =
                cx.observe_global::<crate::agent_panel::ConnectionEpoch>(|this: &mut Self, cx| {
                    this.refresh_getting_started(cx);
                });
            let focus_handle = cx.focus_handle();
            let mut this = Self {
                workspace: weak_workspace,
                project,
                focus_handle: focus_handle.clone(),
                vault_status: VaultStatus::NotAVault,
                fingerprint: Vec::new(),
                upkeep: None,
                selected_index: None,
                focused: false,
                routines: Vec::new(),
                discovered: Vec::new(),
                addable_catalog: Vec::new(),
                pending_updates: Vec::new(),
                collapsed_routines: HashSet::new(),
                expanded_groups: HashSet::new(),
                collections: HashMap::new(),
                collections_task: None,
                show_add_routines: false,
                ready_toasted: HashSet::new(),
                getting_started: None,
                position: DockPosition::Left,
                onboarding_check_running: false,
                onboarding_recheck: false,
                chat,
                bridge_summary,
                _subscriptions: vec![
                    project_subscription,
                    workspace_subscription,
                    connection_subscription,
                    // The selected row's strength follows focus.
                    cx.on_focus_in(&focus_handle, window, |_, _, cx| cx.notify()),
                    cx.on_focus_out(&focus_handle, window, |_, _, _, cx| cx.notify()),
                ]
                .into_iter()
                .chain(chat_subscription)
                .chain(bridge_subscription)
                .collect(),
            };
            vault_role::observe(&this.project, cx, Self::reconcile_routines);
            this.refresh_vault_status(cx);
            // Startup check: a marker written while the app was closed still
            // completes onboarding "on next focus" (V5 §7.4).
            this.schedule_onboarding_check(window, cx);
            this
        })
    }

    fn workspace_root(&self, cx: &App) -> Option<PathBuf> {
        let worktree = self.project.read(cx).visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_path_buf())
    }

    fn refresh_vault_status(&mut self, cx: &mut Context<Self>) {
        let status = match self.workspace_root(cx) {
            Some(root) => Vault::detect(&root),
            None => VaultStatus::NotAVault,
        };
        let fingerprint = match &status {
            VaultStatus::Valid(vault) => routines::refresh_fingerprint(&vault.root),
            _ => Vec::new(),
        };
        let status_changed = status != self.vault_status;
        if status_changed || fingerprint != self.fingerprint {
            self.vault_status = status;
            self.fingerprint = fingerprint;
            self.refresh_routines();
            self.reload_collections(cx);
            if status_changed {
                self.upkeep = None;
                self.reconcile_routines(cx);
            }
            self.offer_ready_routines(cx);
            self.refresh_getting_started(cx);
            cx.notify();
        }
    }

    /// Re-derives the Getting started checklist off the UI thread: the step
    /// markers are cheap, but resolving the agent command reads the global
    /// settings file. Once every step is done the checklist dismisses itself
    /// and the section disappears for good (V18 §5.4).
    fn refresh_getting_started(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            if self.getting_started.take().is_some() {
                cx.notify();
            }
            return;
        };
        let vault = vault.clone();
        let derive = cx.background_spawn(async move {
            let connected = crate::agent::resolved_command(Some(&vault)).is_some();
            match getting_started::state(&vault.root, connected) {
                Some(steps) if steps.all_done() => {
                    getting_started::dismiss(&vault.root);
                    None
                }
                state => state,
            }
        });
        cx.spawn(async move |this, cx| {
            let state = derive.await;
            this.update(cx, |this, cx| {
                if this.getting_started != state {
                    this.getting_started = state;
                    cx.notify();
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// `thock::OpenGuide` and the checklist's first row: the introduction is
    /// a vault-local HTML page, opened like any browser link. Opening it is
    /// what completes the step — evidence, not a click on a checkbox.
    fn open_guide(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let root = vault.root.clone();
        cx.open_with_system(&root.join(getting_started::GUIDE_PATH));
        let mark = cx
            .background_spawn(async move { crate::getting_started::mark_introduction_read(&root) });
        cx.spawn(async move |this, cx| {
            mark.await?;
            this.update(cx, |this, cx| this.refresh_getting_started(cx))
        })
        .detach_and_log_err(cx);
    }

    /// `thock::OpenCustomize` and the checklist's second row: the customize
    /// page (themes, text size, shortcuts) opened as a rendered preview,
    /// with the live theme selector popped on top — so "dark isn't the only
    /// look" is *shown*, not described. Opening it is what completes the
    /// step.
    fn open_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let root = vault.root.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            crate::open_abs_path_as_preview(
                workspace,
                root.join(getting_started::CUSTOMIZE_PATH),
                cx,
            )
            .await?;
            // The page's first section narrates the picker now hovering over
            // it; arrowing through themes live is the whole lesson.
            cx.update(|window, cx| {
                window.dispatch_action(
                    zed_actions::theme_selector::Toggle::default().boxed_clone(),
                    cx,
                );
            })?;
            let mark =
                cx.background_spawn(async move { getting_started::mark_customize_read(&root) });
            mark.await?;
            this.update(cx, |this, cx| this.refresh_getting_started(cx))
        })
        .detach_and_log_err(cx);
    }

    /// `thock::HideGettingStarted`: puts the checklist away early. The step
    /// markers stay, so nothing is forgotten — only the section goes.
    fn hide_getting_started(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let root = vault.root.clone();
        let dismiss = cx.background_spawn(async move {
            getting_started::dismiss(&root);
        });
        cx.spawn(async move |this, cx| {
            dismiss.await;
            this.update(cx, |this, cx| this.refresh_getting_started(cx))
        })
        .detach_and_log_err(cx);
    }

    fn run_getting_started_step(
        &mut self,
        step: GettingStartedStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            GettingStartedStep::Introduction => self.open_guide(cx),
            GettingStartedStep::Customize => self.open_customize(window, cx),
            GettingStartedStep::Agent => {
                window.dispatch_action(crate::agent_panel::ConnectAgent.boxed_clone(), cx);
            }
            GettingStartedStep::Tour => self.run_skill(
                "Welcome Tour".to_string(),
                getting_started::WELCOME_TOUR_SKILL_PATH.to_string(),
                crate::agent::ModelTier::Default,
                window,
                cx,
            ),
        }
    }

    /// Runs the reconcile pass (pre-V7 migration, core files, catalog
    /// re-materialization) in the background whenever a vault is
    /// (re)detected, so a vault opened after an app update self-heals any
    /// newly shipped files that a plain open would otherwise never create.
    /// Idempotent and never clobbers user edits.
    ///
    /// The shipped files of a copy come from its owner, whose Thock may ship
    /// others: made here too, each would become a second version (V65 §9.1).
    fn reconcile_routines(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let upkeep = match vault_role::not_here(&self.project, cx) {
            None => Upkeep::Files,
            Some(NotHere::RunsOn(_)) => Upkeep::Links,
            // Called again when the role is known or changes.
            Some(NotHere::NotKnownYet | NotHere::AnotherThock | NotHere::HandingOver) => return,
        };
        if self.upkeep.replace(upkeep) == Some(upkeep) {
            return;
        }
        let vault = vault.clone();
        let reconcile = cx.background_spawn(async move {
            match upkeep {
                Upkeep::Files => routines::reconcile_vault(&vault),
                Upkeep::Links => routines::link_instructions_in_copy(&vault.root),
            }
        });
        cx.spawn(async move |this, cx| {
            reconcile.await?;
            this.update(cx, |this, cx| {
                this.refresh_vault_status(cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// Reloads the panel's Routine state: enabled sections from the
    /// registry, discovered-but-unregistered definitions, and the still-
    /// addable catalog entries.
    fn refresh_routines(&mut self) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            self.routines = Vec::new();
            self.discovered = Vec::new();
            self.addable_catalog = Vec::new();
            self.pending_updates = Vec::new();
            return;
        };
        self.routines = routines::enabled_routines(vault);
        self.pending_updates = routines::pending_updates(&vault.root);
        let registered: HashSet<&str> = vault
            .config
            .routines
            .installed
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        self.discovered = routines::discover_routines(&vault.root)
            .into_iter()
            .filter(|discovered| !registered.contains(discovered.id.as_str()))
            .collect();
        self.addable_catalog = match routines::catalog() {
            Ok(catalog) => catalog
                .into_iter()
                .map(|routine| routine.manifest)
                .filter(|manifest| {
                    !vault
                        .config
                        .routines
                        .installed
                        .iter()
                        .any(|entry| entry.enabled && entry.id == manifest.id)
                })
                .collect(),
            Err(error) => {
                log::error!("Thock: couldn't load the Routines catalog: {error:?}");
                Vec::new()
            }
        };
    }

    /// Toasts that go out from synchronous call paths. Deferred because some
    /// callers (workspace action handlers) hold the workspace lease —
    /// updating the workspace inline would double-lease and panic.
    fn show_error_deferred(&self, message: String, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| workspace.show_error(message, cx))
                .log_err();
        });
    }

    fn show_toast_deferred(&self, id: NotificationId, message: String, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(Toast::new(id, message).autohide(), cx);
                })
                .log_err();
        });
    }

    fn open_note(&mut self, entry: TimelineEntry, window: &mut Window, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            // Only reachable via the `thock:` commands; the panel itself
            // renders no entries outside a valid vault.
            struct NotAVaultToast;
            self.show_toast_deferred(
                NotificationId::unique::<NotAVaultToast>(),
                "This workspace isn't a Thock vault.".to_string(),
                cx,
            );
            return;
        };
        let Some((kind, date)) = entry.resolve(Local::now().date_naive()) else {
            return;
        };
        let fs = self.project.read(cx).fs().clone();
        open_vault_note(
            self.workspace.clone(),
            fs,
            vault.clone(),
            kind,
            date,
            window,
            cx,
        )
        .detach_and_log_err(cx);
    }

    fn create_vault_here(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace_root(cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        let scaffold = cx.background_spawn(async move { scaffold_vault(&root) });
        cx.spawn(async move |this, cx| match scaffold.await {
            Ok(()) => this.update(cx, |this, cx| this.refresh_vault_status(cx)),
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(format!("Couldn't create the vault: {error}"), cx);
                    })
                    .log_err();
                Err(error)
            }
        })
        .detach_and_log_err(cx);
    }

    fn vault_root(&self) -> Option<PathBuf> {
        match &self.vault_status {
            VaultStatus::Valid(vault) => Some(vault.root.clone()),
            _ => None,
        }
    }

    /// Opens a Routine-shipped markdown file (explainer doc or skill) in
    /// viewing mode. A missing file gets a toast offering to re-materialize
    /// the Routine's files.
    fn open_routine_file(
        &mut self,
        relative_path: String,
        routine_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let path = match routines::vault_file_path(&root, &relative_path) {
            Ok(path) => path,
            Err(error) => {
                self.show_error_deferred(format!("Couldn't open the file: {error}"), cx);
                return;
            }
        };
        if !path.is_file() {
            self.show_missing_file_toast(relative_path, routine_id, cx);
            return;
        }
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let open_result = crate::open_abs_path_as_preview(workspace.clone(), path, cx).await;
            if let Err(error) = &open_result {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(format!("Couldn't open the file: {error}"), cx);
                    })
                    .log_err();
            }
            open_result
        })
        .detach_and_log_err(cx);
    }

    /// Opens a quick link: resolve its date templates, create the target if
    /// the link says so, then dispatch on its declared kind (V7 §7.4).
    fn open_link(
        &mut self,
        routine_id: String,
        link: RoutineLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        if let Some(action) = &link.action {
            // A view, not a file (V41 §10): the workspace's handler runs it.
            match cx.build_action(action, None) {
                Ok(action) => {
                    let workspace = self.workspace.clone();
                    window.defer(cx, move |window, cx| {
                        if let Some(workspace) = workspace.upgrade() {
                            workspace.read(cx).focus_handle(cx).dispatch_action(
                                action.as_ref(),
                                window,
                                cx,
                            );
                        }
                    });
                }
                Err(error) => {
                    self.show_error_deferred(format!("Couldn't run {}: {error}", link.name), cx);
                }
            }
            return;
        }
        if link.kind == LinkKind::Browser && web_pane::is_web_url(&link.open) {
            cx.open_url(&link.open);
            return;
        }
        let vault = vault.clone();
        let vault_root = vault.root.clone();
        let now = Local::now();
        let resolved = match routines::resolve_link(&vault, &link.open, now.date_naive()) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.show_error_deferred(format!("Couldn't open {}: {error}", link.name), cx);
                return;
            }
        };
        let time = now.time();
        let workspace = self.workspace.clone();
        let ensure = cx.background_spawn({
            let resolved = resolved.clone();
            let create = link.create;
            let fs = self.project.read(cx).fs().clone();
            async move { routines::ensure_link_target(&fs, &vault, create, &resolved, time).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match ensure.await {
                Ok(path) => path,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(format!("Couldn't open the link: {error}"), cx);
                        })
                        .log_err();
                    return Err(error);
                }
            };
            if !path.is_file() {
                this.update(cx, |this, cx| {
                    this.show_missing_file_toast(resolved.relative_path, routine_id, cx);
                })?;
                return Ok(());
            }
            if link.create && resolved.note.is_some() {
                this.update(cx, |this, cx| {
                    crate::notes::announce_note(&this.project, &path, cx)
                })?;
            }
            match link.kind {
                LinkKind::Editor => {
                    workspace
                        .update_in(cx, |workspace, window, cx| {
                            workspace.open_abs_path(
                                path,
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
                LinkKind::Preview => {
                    crate::open_abs_path_as_preview(workspace.clone(), path, cx).await?;
                }
                LinkKind::Browser => {
                    workspace.update_in(cx, |workspace, window, cx| {
                        let target = path.to_string_lossy().into_owned();
                        match web_pane::route(&target, &vault_root, web_pane::is_supported(cx)) {
                            LinkRoute::WebPane => WebPaneView::open(
                                workspace,
                                path,
                                Some(link.name.clone().into()),
                                window,
                                cx,
                            ),
                            LinkRoute::SystemBrowser => cx.open_with_system(&path),
                        }
                    })?;
                }
            }
            Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// `thock::OpenLink { routine, link }`: dispatch by the stable ids
    /// in `routine.toml`. Unknown or disabled ids get a non-blocking toast,
    /// never a panic (V7 §7.5).
    fn open_link_by_id(
        &mut self,
        routine_id: String,
        link_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = self.routines.iter().find_map(|load| match load {
            RoutineLoad::Loaded(manifest) if manifest.id == routine_id => manifest
                .links
                .iter()
                .find(|link| link.id == link_id)
                .cloned(),
            _ => None,
        });
        if link.is_none()
            && let Some(entry) = self.collection_entry(&routine_id, &link_id)
        {
            self.open_collection_entry(routine_id, entry, window, cx);
            return;
        }
        match link {
            Some(link) => self.open_link(routine_id, link, window, cx),
            None => self.show_error_deferred(
                format!("No enabled Routine {routine_id:?} with a link {link_id:?} in this vault."),
                cx,
            ),
        }
    }

    /// Launches a skill in the Agent panel (V5 §6.4): the kickoff points the
    /// user's agent at the live skill file. Connection checks, the
    /// pre-session checkpoint, and terminal lifecycle all live in the panel's
    /// launch path.
    fn run_skill(
        &mut self,
        title: String,
        file: String,
        tier: crate::agent::ModelTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                crate::agent_panel::AgentPanel::launch_in_workspace(
                    workspace,
                    crate::agent_panel::LaunchRequest {
                        title,
                        kickoff: Some(crate::agent::run_skill_kickoff(&file)),
                        tier,
                    },
                    window,
                    cx,
                );
            })
            .log_err();
    }

    fn show_missing_file_toast(
        &mut self,
        relative_path: String,
        routine_id: String,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| {
                    struct RoutineFileMissingToast;
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<RoutineFileMissingToast>(),
                            format!("{relative_path} is missing from the vault."),
                        )
                        .on_click(
                            "Reinstall the Routine's files",
                            move |window, cx| {
                                panel
                                    .update(cx, |panel, cx| {
                                        panel.reinstall_routine(routine_id.clone(), window, cx)
                                    })
                                    .log_err();
                            },
                        ),
                        cx,
                    );
                })
                .log_err();
        });
    }

    /// Re-materializes a Routine's missing files: catalog Routines from
    /// their package, vault-authored ones from their definition (bridges and
    /// scaffold dirs — there is no package to restore file contents from).
    fn reinstall_routine(
        &mut self,
        routine_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let workspace = self.workspace.clone();
        let reinstall = cx.background_spawn(async move {
            match routines::catalog_routine(&routine_id)? {
                Some(_) => routines::install_routine(&root, &routine_id),
                None => routines::activate_routine(&root, &routine_id).map(|_| ()),
            }
        });
        cx.spawn_in(window, async move |this, cx| match reinstall.await {
            Ok(()) => this.update(cx, |this, cx| this.refresh_vault_status(cx)),
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(
                            format!("Couldn't reinstall the Routine's files: {error}"),
                            cx,
                        );
                    })
                    .log_err();
                Err(error)
            }
        })
        .detach_and_log_err(cx);
    }

    /// Materializes a catalog Routine into the vault (or re-enables a
    /// disabled one) and registers it; the panel refreshes without a restart.
    /// For Routines that ship onboarding, a first install continues into the
    /// trigger flow (V5 §7.3): launch the setup session when an agent is
    /// connected, otherwise offer the skippable connect-first interstitial.
    fn install_routine(&mut self, routine_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let workspace = self.workspace.clone();
        let install = cx.background_spawn({
            async move {
                routines::install_routine(&root, &routine_id)?;
                let entry_state = match Vault::detect(&root) {
                    VaultStatus::Valid(vault) => vault
                        .config
                        .routines
                        .installed
                        .iter()
                        .find(|entry| entry.id == routine_id)
                        .and_then(|entry| entry.onboarding_state),
                    _ => None,
                };
                // Only a pending install (first time, or reinstall after full
                // removal) triggers the onboarding flow; re-enabling a
                // Routine that was set up before doesn't relaunch it. The
                // onboarding pointer comes from the just-installed live
                // definition, not the compiled catalog.
                let onboarding = if entry_state == Some(OnboardingState::Pending) {
                    routines::load_vault_manifest(&root, &routine_id)?.and_then(|manifest| {
                        manifest
                            .onboarding
                            .as_ref()
                            .map(|onboarding| (manifest.name.clone(), onboarding.skill.clone()))
                    })
                } else {
                    None
                };
                let vault = match Vault::detect(&root) {
                    VaultStatus::Valid(vault) => Some(vault),
                    _ => None,
                };
                let connected = crate::agent::resolved_command(vault.as_ref()).is_some();
                anyhow::Ok((onboarding, connected))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            match install.await {
                Ok((onboarding, connected)) => {
                    this.update(cx, |this, cx| {
                        this.show_add_routines = false;
                        this.refresh_vault_status(cx);
                    })?;
                    let Some((routine_name, onboarding_file)) = onboarding else {
                        return Ok(());
                    };
                    let title = format!("{routine_name} setup");
                    if connected {
                        this.update_in(cx, |this, window, cx| {
                            this.run_skill(
                                title,
                                onboarding_file,
                                crate::agent::ModelTier::Default,
                                window,
                                cx,
                            );
                        })?;
                    } else {
                        let answer = cx.update(|window, cx| {
                            window.prompt(
                                PromptLevel::Info,
                                &format!("{routine_name} is installed."),
                                Some(
                                    "Connect your agent to finish setup — it can migrate \
                                     your existing notes into this vault.",
                                ),
                                &["Connect Agent", "Skip"],
                                cx,
                            )
                        })?;
                        if answer.await.log_err() == Some(0) {
                            // The launch path itself routes through the
                            // connect flow first, then continues into this
                            // session.
                            this.update_in(cx, |this, window, cx| {
                                this.run_skill(
                                    title,
                                    onboarding_file,
                                    crate::agent::ModelTier::Default,
                                    window,
                                    cx,
                                );
                            })?;
                        }
                    }
                    Ok(())
                }
                Err(error) => {
                    let added = error
                        .downcast_ref::<routines::HealthRitualsNotOffered>()
                        .is_some();
                    if added {
                        this.update(cx, |this, cx| this.refresh_vault_status(cx))
                            .log_err();
                    }
                    let message = if added {
                        error.to_string()
                    } else {
                        format!("Couldn't add the Routine: {error}")
                    };
                    workspace
                        .update(cx, |workspace, cx| workspace.show_error(message, cx))
                        .log_err();
                    Err(error)
                }
            }
        })
        .detach_and_log_err(cx);
    }

    /// Activates a discovered (vault-authored) Routine: the explicit commit
    /// that validates, records the hash lockfile, generates bridges, and
    /// registers it enabled (V7 §5.2).
    fn activate_routine(
        &mut self,
        routine_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let workspace = self.workspace.clone();
        let activate =
            cx.background_spawn(async move { routines::activate_routine(&root, &routine_id) });
        cx.spawn_in(window, async move |this, cx| match activate.await {
            Ok(manifest) => {
                this.update(cx, |this, cx| {
                    this.show_add_routines = false;
                    this.refresh_vault_status(cx);
                })?;
                workspace
                    .update(cx, |workspace, cx| {
                        struct RoutineActivatedToast;
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<RoutineActivatedToast>(),
                                format!("{} is now an active Routine.", manifest.name),
                            )
                            .autohide(),
                            cx,
                        );
                    })
                    .log_err();
                Ok(())
            }
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(format!("Couldn't activate the Routine: {error}"), cx);
                    })
                    .log_err();
                Err(error)
            }
        })
        .detach_and_log_err(cx);
    }

    /// The New Routine ritual's completion channel (V7 §7.2): a ready marker
    /// plus a valid, unregistered definition earns one activation toast.
    fn offer_ready_routines(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        for routine_id in routines::pending_ready_markers(&vault.root) {
            if self.ready_toasted.contains(&routine_id) {
                continue;
            }
            // A marker without a valid, unregistered definition yet (the
            // ritual may still be writing) isn't consumed — the next refresh
            // retries.
            let Some(name) = self.discovered.iter().find_map(|discovered| {
                match (&discovered.manifest, discovered.id == routine_id) {
                    (Ok(manifest), true) => Some(manifest.name.clone()),
                    _ => None,
                }
            }) else {
                continue;
            };
            self.ready_toasted.insert(routine_id.clone());
            let panel = cx.entity().downgrade();
            let workspace = self.workspace.clone();
            let toast_id = routine_id.clone();
            cx.defer(move |cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        struct RoutineReadyToast;
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::composite::<RoutineReadyToast>(SharedString::from(
                                    toast_id.clone(),
                                )),
                                format!("{name} is ready."),
                            )
                            .on_click(
                                "Activate Routine",
                                move |window, cx| {
                                    panel
                                        .update(cx, |panel, cx| {
                                            panel.activate_routine(toast_id.clone(), window, cx);
                                        })
                                        .log_err();
                                },
                            ),
                            cx,
                        );
                    })
                    .log_err();
            });
        }
    }

    /// Kicks off a background pass over every not-yet-onboarded Routine with
    /// an onboarding ritual: did the done marker appear, or did the 24 h
    /// window lapse? Transitions are persisted before their one-shot effects
    /// (tour, re-prompt) fire, so those effects can't repeat.
    fn schedule_onboarding_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.onboarding_check_running {
            self.onboarding_recheck = true;
            return;
        }
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let mut candidates = Vec::new();
        for load in &self.routines {
            let RoutineLoad::Loaded(manifest) = load else {
                continue;
            };
            let Some(onboarding) = &manifest.onboarding else {
                continue;
            };
            let Some(entry) = vault
                .config
                .routines
                .installed
                .iter()
                .find(|entry| entry.id == manifest.id)
            else {
                continue;
            };
            if entry.onboarding_state == Some(OnboardingState::Onboarded) {
                continue;
            }
            candidates.push(OnboardingCandidate {
                routine_id: manifest.id.clone(),
                routine_name: manifest.name.clone(),
                doc: manifest.doc.clone(),
                onboarding_file: onboarding.skill.clone(),
                state: entry.onboarding_state,
                installed_at: entry.onboarding_installed_at,
            });
        }
        if candidates.is_empty() {
            return;
        }
        let root = vault.root.clone();
        let decide = cx.background_spawn({
            let root = root.clone();
            async move {
                let now = Utc::now();
                candidates
                    .into_iter()
                    .filter_map(|candidate| {
                        let marker = routines::onboarding_marker_path(&root, &candidate.routine_id)
                            .is_file();
                        match routines::check_onboarding(
                            candidate.state,
                            candidate.installed_at,
                            marker,
                            now,
                        ) {
                            routines::OnboardingCheck::Nothing => None,
                            check => Some((candidate, check)),
                        }
                    })
                    .collect::<Vec<_>>()
            }
        });
        self.onboarding_check_running = true;
        // Detached rather than stored: dropping the task mid-effect (e.g. on
        // a burst of filesystem events) could persist a transition and then
        // never fire its effect.
        cx.spawn_in(window, async move |this, cx| {
            for (candidate, check) in decide.await {
                let outcome = match check {
                    routines::OnboardingCheck::MarkOnboarded => {
                        Self::finish_onboarding(&this, &root, candidate, cx).await
                    }
                    routines::OnboardingCheck::PromptExpiry => {
                        Self::expire_onboarding(&this, &root, candidate, cx).await
                    }
                    routines::OnboardingCheck::Nothing => Ok(()),
                };
                outcome.log_err();
            }
            this.update_in(cx, |this, window, cx| {
                this.onboarding_check_running = false;
                if std::mem::take(&mut this.onboarding_recheck) {
                    this.schedule_onboarding_check(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The done marker appeared: persist `onboarded`, clear the badge, and
    /// open the Routine's explainer doc as the capabilities tour (V5 §7.6).
    async fn finish_onboarding(
        this: &WeakEntity<Self>,
        root: &PathBuf,
        candidate: OnboardingCandidate,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let transitioned = cx
            .background_spawn({
                let root = root.clone();
                let routine_id = candidate.routine_id.clone();
                async move {
                    routines::set_onboarding_state(&root, &routine_id, OnboardingState::Onboarded)
                }
            })
            .await?;
        if !transitioned {
            return Ok(());
        }
        let workspace = this.update(cx, |this, cx| {
            this.refresh_vault_status(cx);
            this.workspace.clone()
        })?;
        let doc_path = routines::vault_file_path(root, &candidate.doc)?;
        if doc_path.is_file() {
            crate::open_abs_path_as_preview(workspace.clone(), doc_path, cx).await?;
        }
        workspace.update(cx, |workspace, cx| {
            struct OnboardedToast;
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<OnboardedToast>(),
                    format!("{} is set up.", candidate.routine_name),
                )
                .autohide(),
                cx,
            );
        })?;
        Ok(())
    }

    /// 24 h passed without a marker: persist `expired` first (so the prompt
    /// can never fire twice), then re-prompt once via a toast. After this,
    /// only the quiet Set-up-with-AI run action remains.
    async fn expire_onboarding(
        this: &WeakEntity<Self>,
        root: &PathBuf,
        candidate: OnboardingCandidate,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let transitioned = cx
            .background_spawn({
                let root = root.clone();
                let routine_id = candidate.routine_id.clone();
                async move {
                    routines::set_onboarding_state(&root, &routine_id, OnboardingState::Expired)
                }
            })
            .await?;
        if !transitioned {
            return Ok(());
        }
        this.update(cx, |this, cx| {
            this.refresh_vault_status(cx);
            let panel = cx.entity().downgrade();
            let routine_name = candidate.routine_name.clone();
            let title = format!("{routine_name} setup");
            let onboarding_file = candidate.onboarding_file.clone();
            this.workspace
                .update(cx, |workspace, cx| {
                    struct OnboardingExpiryToast;
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<OnboardingExpiryToast>(),
                            format!("Still want help setting up {routine_name}?"),
                        )
                        .on_click("Set up with AI", move |window, cx| {
                            panel
                                .update(cx, |panel, cx| {
                                    panel.run_skill(
                                        title.clone(),
                                        onboarding_file.clone(),
                                        crate::agent::ModelTier::Default,
                                        window,
                                        cx,
                                    );
                                })
                                .log_err();
                        }),
                        cx,
                    );
                })
                .log_err();
        })?;
        Ok(())
    }

    /// Removing always asks: deactivate (keep all files) or deactivate and
    /// delete the Routine's declared files. The prompt lists exactly what
    /// would be deleted; user notes and modified-since-install files are
    /// never deleted (lockfile provenance, V7 §5.3).
    fn remove_routine(&mut self, routine_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let workspace = self.workspace.clone();
        let plan = cx.background_spawn({
            let root = root.clone();
            let routine_id = routine_id.clone();
            async move { routines::plan_removal(&root, &routine_id) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let plan = match plan.await {
                Ok(plan) => plan,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(
                                format!("Couldn't prepare the Routine removal: {error}"),
                                cx,
                            );
                        })
                        .log_err();
                    return Err(error);
                }
            };

            let mut detail = String::new();
            if plan.vault_authored {
                detail.push_str(
                    "Created in this vault — its files were authored by you or your agent.\n\n",
                );
            }
            if plan.delete.is_empty() {
                detail.push_str("No Routine files would be deleted.\n");
            } else {
                detail.push_str("Deleting the Routine's files removes:\n");
                for file in &plan.delete {
                    detail.push_str("  - ");
                    detail.push_str(file);
                    detail.push('\n');
                }
            }
            if !plan.keep_modified.is_empty() {
                detail.push_str("\nModified since install, always kept:\n");
                for file in &plan.keep_modified {
                    detail.push_str("  - ");
                    detail.push_str(file);
                    detail.push('\n');
                }
            }
            detail.push_str("\nYour notes are never deleted.");

            let answer = cx.update(|window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Remove the {} Routine?", plan.routine_name),
                    Some(&detail),
                    &[
                        "Deactivate, Keep All Files",
                        "Deactivate and Delete Routine Files",
                        "Cancel",
                    ],
                    cx,
                )
            })?;
            let Some(answer) = answer.await.log_err() else {
                return Ok(());
            };

            let operation =
                match answer {
                    0 => {
                        cx.background_spawn({
                            let root = root.clone();
                            let routine_id = routine_id.clone();
                            async move {
                                routines::deactivate_routine(&root, &routine_id).map(|()| None)
                            }
                        })
                        .await
                    }
                    1 => {
                        cx.background_spawn({
                            let root = root.clone();
                            let routine_id = routine_id.clone();
                            async move { routines::delete_routine(&root, &routine_id).map(Some) }
                        })
                        .await
                    }
                    _ => return Ok(()),
                };

            match operation {
                Ok(outcome) => {
                    let message = match outcome {
                        None => format!(
                            "Deactivated the {} Routine. All of its files were kept.",
                            plan.routine_name
                        ),
                        Some(outcome) => {
                            let mut message = format!(
                                "Removed the {} Routine and deleted {} of its files.",
                                plan.routine_name,
                                outcome.deleted.len()
                            );
                            if !outcome.kept_modified.is_empty() {
                                message.push_str(&format!(
                                    " Kept {} modified: {}.",
                                    outcome.kept_modified.len(),
                                    outcome.kept_modified.join(", ")
                                ));
                            }
                            message
                        }
                    };
                    this.update(cx, |this, cx| this.refresh_vault_status(cx))?;
                    workspace
                        .update(cx, |workspace, cx| {
                            struct RoutineRemovedToast;
                            workspace.show_toast(
                                Toast::new(
                                    NotificationId::unique::<RoutineRemovedToast>(),
                                    message,
                                )
                                .autohide(),
                                cx,
                            );
                        })
                        .log_err();
                    Ok(())
                }
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace
                                .show_error(format!("Couldn't remove the Routine: {error}"), cx);
                        })
                        .log_err();
                    Err(error)
                }
            }
        })
        .detach_and_log_err(cx);
    }

    fn section_items(&self, manifest: &RoutineManifest) -> Vec<SectionItem> {
        let collections = self
            .collections
            .get(&manifest.id)
            .map_or(&[][..], Vec::as_slice);
        section_items(
            manifest,
            &self.expanded_groups,
            collections,
            self.bridge_summary.as_ref(),
        )
    }

    fn touches_collection<'a>(&self, mut changed: impl Iterator<Item = &'a str>) -> bool {
        let folders: Vec<&str> = self
            .routines
            .iter()
            .filter_map(|load| match load {
                RoutineLoad::Loaded(manifest) => Some(manifest),
                _ => None,
            })
            .flat_map(|manifest| manifest.collections.iter())
            .map(|collection| collection.path.as_str())
            .collect();
        !folders.is_empty()
            && changed.any(|path| {
                folders.iter().any(|folder| {
                    path.strip_prefix(folder)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
            })
    }

    /// Re-reads every enabled Routine's collections off the UI thread.
    fn reload_collections(&mut self, cx: &mut Context<Self>) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            self.collections.clear();
            self.collections_task = None;
            return;
        };
        let wanted: Vec<(String, Vec<routines::RoutineCollection>)> = self
            .routines
            .iter()
            .filter_map(|load| match load {
                RoutineLoad::Loaded(manifest) if !manifest.collections.is_empty() => {
                    Some((manifest.id.clone(), manifest.collections.clone()))
                }
                _ => None,
            })
            .collect();
        if wanted.is_empty() {
            if !self.collections.is_empty() {
                self.collections.clear();
                cx.notify();
            }
            self.collections_task = None;
            return;
        }
        let fs = self.project.read(cx).fs().clone();
        let root = vault.root.clone();
        self.collections_task = Some(cx.spawn(async move |this, cx| {
            let mut loaded = HashMap::new();
            for (routine_id, collections) in wanted {
                let mut views = Vec::new();
                for collection in &collections {
                    views.push(load_collection(&fs, &root, collection).await);
                }
                loaded.insert(routine_id, views);
            }
            this.update(cx, |this, cx| {
                if this.collections == loaded {
                    return;
                }
                // Rows move when a collection gains or loses notes, so keep a
                // keyboard cursor on the row it was on.
                let anchor = this
                    .selected_index
                    .and_then(|index| this.nav_rows().into_iter().nth(index))
                    .map(|row| row_key(&row));
                this.collections = loaded;
                if let Some(anchor) = anchor {
                    this.selected_index = this
                        .nav_rows()
                        .iter()
                        .position(|row| row_key(row) == anchor);
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn collection_entry(&self, routine_id: &str, link_id: &str) -> Option<CollectionEntry> {
        self.collections
            .get(routine_id)?
            .iter()
            .flat_map(|collection| collection.entries())
            .find(|entry| entry.link_id == link_id)
            .cloned()
    }

    fn open_collection_entry(
        &mut self,
        routine_id: String,
        entry: CollectionEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return;
        };
        let path = match routines::vault_file_path(&vault.root, &entry.rel_path) {
            Ok(path) => path,
            Err(error) => {
                self.show_error_deferred(format!("Couldn't open {}: {error}", entry.title), cx);
                return;
            }
        };
        if !path.is_file() {
            self.show_missing_file_toast(entry.rel_path, routine_id, cx);
            return;
        }
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        path,
                        OpenOptions {
                            visible: Some(OpenVisible::All),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                })?
                .await?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// The flat, visible row list keyboard selection walks: the Getting
    /// started steps when the checklist is active, then every expanded,
    /// cleanly loaded Routine's selectable section items, in section order.
    fn nav_rows(&self) -> Vec<NavRow> {
        let mut rows = Vec::new();
        if self.getting_started.is_some() {
            for step in GettingStartedStep::ALL {
                rows.push(NavRow {
                    routine_id: GETTING_STARTED_SECTION_ID.to_string(),
                    group: None,
                    kind: NavRowKind::GettingStarted(step),
                });
            }
        }
        for load in &self.routines {
            let RoutineLoad::Loaded(manifest) = load else {
                continue;
            };
            if self.collapsed_routines.contains(&manifest.id) {
                continue;
            }
            rows.extend(
                self.section_items(manifest)
                    .into_iter()
                    .filter_map(|item| nav_row(&manifest.id, item)),
            );
        }
        rows
    }

    fn manifest(&self, routine_id: &str) -> Option<&RoutineManifest> {
        self.routines.iter().find_map(|load| match load {
            RoutineLoad::Loaded(manifest) if manifest.id == routine_id => Some(manifest),
            _ => None,
        })
    }

    /// Onboarding runs are titled after the Routine rather than the skill, so
    /// the agent thread reads as "<Routine> setup".
    fn skill_run_title(&self, routine_id: &str, skill: &RoutineSkill) -> String {
        self.manifest(routine_id)
            .filter(|manifest| {
                manifest
                    .onboarding
                    .as_ref()
                    .is_some_and(|onboarding| onboarding.skill == skill.file)
            })
            .map_or_else(
                || skill.name.clone(),
                |manifest| format!("{} setup", manifest.name),
            )
    }

    fn toggle_group(&mut self, routine_id: &str, label: &str, cx: &mut Context<Self>) {
        let expanded = !self.expanded_groups.contains(&group_key(routine_id, label));
        self.set_group_expanded(routine_id, label, expanded, cx);
    }

    /// Opens or closes a group, keeping the keyboard cursor on the row it was
    /// on. A cursor inside a group that just closed lands on that group's own
    /// row — never on whatever index happens to survive the list shrinking.
    fn set_group_expanded(
        &mut self,
        routine_id: &str,
        label: &str,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        let key = group_key(routine_id, label);
        if self.expanded_groups.contains(&key) == expanded {
            return;
        }
        // Only a real keyboard cursor is worth preserving; a `None` selection
        // is following the active editor item and should keep doing so.
        let anchor = self
            .selected_index
            .is_some()
            .then(|| self.selected_row(cx).map(|row| row_key(&row)))
            .flatten();
        if expanded {
            self.expanded_groups.insert(key);
        } else {
            self.expanded_groups.remove(&key);
        }
        if let Some(anchor) = anchor {
            let group_row = nav_key(routine_id, "group", label);
            self.selected_index = reanchor_selection(&self.nav_rows(), &anchor, &group_row);
        }
        cx.notify();
    }

    /// The absolute path of the note open in the active editor, if any.
    fn active_item_path(&self, cx: &App) -> Option<PathBuf> {
        let workspace = self.workspace.upgrade()?;
        let item = workspace.read(cx).active_item(cx)?;
        let project_path = item.project_path(cx)?;
        self.project.read(cx).absolute_path(&project_path, cx)
    }

    /// The row whose resolved link path matches the active editor item, if
    /// any — the generalization of the old fixed-entry highlight.
    fn active_row_index(&self, rows: &[NavRow], cx: &App) -> Option<usize> {
        let VaultStatus::Valid(vault) = &self.vault_status else {
            return None;
        };
        let active_path = self.active_item_path(cx)?;
        let today = Local::now().date_naive();
        rows.iter().position(|row| match &row.kind {
            NavRowKind::Link(link) => routines::resolve_link(vault, &link.open, today)
                .ok()
                .and_then(|resolved| {
                    routines::vault_file_path(&vault.root, &resolved.relative_path).ok()
                })
                .is_some_and(|path| path == active_path),
            NavRowKind::Entry(entry) => routines::vault_file_path(&vault.root, &entry.rel_path)
                .is_ok_and(|path| path == active_path),
            NavRowKind::Skill(_)
            | NavRowKind::Group(_)
            | NavRowKind::GettingStarted(_)
            | NavRowKind::BridgeStatus
            | NavRowKind::BridgeClient(_) => false,
        })
    }

    /// The highlighted row: the keyboard cursor if one is set, otherwise the
    /// row matching the active editor item, otherwise the first row, so the
    /// rail always shows where the keyboard will start.
    fn effective_selected_index(&self, rows: &[NavRow], cx: &App) -> Option<usize> {
        highlighted_row(self.selected_index, rows.len(), || {
            self.active_row_index(rows, cx)
        })
    }

    fn select_next(&mut self, _: &SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.nav_rows();
        if rows.is_empty() {
            return;
        }
        self.selected_index = Some(match self.effective_selected_index(&rows, cx) {
            Some(index) => (index + 1).min(rows.len() - 1),
            None => 0,
        });
        cx.notify();
    }

    fn select_previous(
        &mut self,
        _: &SelectPrevious,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.nav_rows();
        if rows.is_empty() {
            return;
        }
        self.selected_index = Some(match self.effective_selected_index(&rows, cx) {
            Some(index) => index.saturating_sub(1),
            None => rows.len() - 1,
        });
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_rows().is_empty() {
            return;
        }
        self.selected_index = Some(0);
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.nav_rows();
        if rows.is_empty() {
            return;
        }
        self.selected_index = Some(rows.len() - 1);
        cx.notify();
    }

    fn selected_row(&self, cx: &App) -> Option<NavRow> {
        let rows = self.nav_rows();
        self.effective_selected_index(&rows, cx)
            .and_then(|index| rows.into_iter().nth(index))
    }

    /// A row does the obvious thing: a link opens, a ritual runs, a group
    /// opens or closes. Reading a ritual's instructions is `ViewSkill`.
    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else {
            return;
        };
        match row.kind {
            NavRowKind::Link(link) => self.open_link(row.routine_id, link, window, cx),
            NavRowKind::Skill(skill) => {
                let title = self.skill_run_title(&row.routine_id, &skill);
                self.run_skill(title, skill.file, skill.model, window, cx);
            }
            NavRowKind::Entry(entry) => {
                self.open_collection_entry(row.routine_id, entry, window, cx)
            }
            NavRowKind::Group(key) => self.toggle_group(&row.routine_id, &key, cx),
            NavRowKind::GettingStarted(step) => self.run_getting_started_step(step, window, cx),
            // Deferred by `dispatch_action`, so the workspace that opens the
            // modal is not leased while this panel is.
            NavRowKind::BridgeStatus => window.dispatch_action(ConnectOtherAgent.boxed_clone(), cx),
            // The details modal is where Disconnect lives, behind a
            // confirmation; a row never disconnects on its own.
            NavRowKind::BridgeClient(name) => {
                window.dispatch_action(ShowAgentDetails { name }.boxed_clone(), cx)
            }
        }
    }

    fn view_skill(&mut self, _: &ViewSkill, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else {
            return;
        };
        match row.kind {
            NavRowKind::Skill(skill) => {
                self.open_routine_file(skill.file, row.routine_id, window, cx);
            }
            // The tour runs on enter like a ritual, so reading its
            // instructions gets the same affordance ritual rows have.
            NavRowKind::GettingStarted(GettingStartedStep::Tour) => {
                self.open_routine_file(
                    getting_started::WELCOME_TOUR_SKILL_PATH.to_string(),
                    row.routine_id,
                    window,
                    cx,
                );
            }
            _ => {}
        }
    }

    fn expand_group(&mut self, _: &ExpandGroup, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else {
            return;
        };
        let NavRowKind::Group(label) = &row.kind else {
            return;
        };
        self.set_group_expanded(&row.routine_id, label, true, cx);
    }

    /// Closes the selected group, or the group the selected row lives in —
    /// then parks the cursor on the group row, so collapsing never drops the
    /// selection somewhere the user wasn't looking.
    fn collapse_group(&mut self, _: &CollapseGroup, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else {
            return;
        };
        let open_group = match &row.kind {
            NavRowKind::Group(key)
                if self
                    .expanded_groups
                    .contains(&group_key(&row.routine_id, key)) =>
            {
                Some(key.clone())
            }
            _ => None,
        };
        // A closed nested group (an author under Authors) has nothing left to
        // close, so `left` walks out to the group holding it.
        let Some(key) = open_group.or(row.group) else {
            return;
        };
        self.set_group_expanded(&row.routine_id, &key, false, cx);
    }

    fn render_routine_section(
        &self,
        manifest: &RoutineManifest,
        row_index: &mut usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let routine_id = manifest.id.clone();
        let expanded = !self.collapsed_routines.contains(&manifest.id);
        // "Finish setup" chip: onboarding is pending (V5 §7.3). Cleared by
        // the done marker or the 24 h expiry, both persisted transitions.
        let finishing_setup = manifest.onboarding.is_some()
            && matches!(
                &self.vault_status,
                VaultStatus::Valid(vault) if vault.config.routines.installed.iter().any(|entry| {
                    entry.id == manifest.id
                        && entry.onboarding_state == Some(OnboardingState::Pending)
                })
            );
        let mut section = v_flex().child(
            ListItem::new(ElementId::Name(SharedString::from(format!(
                "thock-routine-{}",
                manifest.id
            ))))
            .toggle(expanded)
            .always_show_disclosure_icon(true)
            .on_toggle(cx.listener({
                let routine_id = routine_id.clone();
                move |this, _, _window, cx| {
                    if !this.collapsed_routines.remove(&routine_id) {
                        this.collapsed_routines.insert(routine_id.clone());
                    }
                    cx.notify();
                }
            }))
            .start_slot(
                routine_icon(manifest.icon.as_deref())
                    .build()
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(manifest.name.clone()))
            // The chip rides in the content rather than `end_slot`: with
            // `end_slot_on_hover` set, the end slot is clipped to the hover
            // button's width.
            .when(finishing_setup, |item| {
                item.child(div().flex_1()).child(
                    h_flex()
                        .flex_none()
                        .px_1()
                        .rounded_sm()
                        .bg(cx.theme().colors().element_background)
                        .child(
                            Label::new("Finish setup")
                                .size(LabelSize::XSmall)
                                .color(Color::Accent),
                        ),
                )
            })
            // Removal is destructive and rare, so it stays off the header
            // until the pointer is actually on the row.
            .end_slot_on_hover(
                IconButton::new(
                    ElementId::Name(SharedString::from(format!(
                        "thock-remove-routine-{}",
                        manifest.id
                    ))),
                    IconName::Trash,
                )
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Muted)
                .tooltip(Tooltip::text("Remove Routine…"))
                .on_click(cx.listener({
                    let routine_id = routine_id.clone();
                    move |this, _, window, cx| {
                        this.remove_routine(routine_id.clone(), window, cx);
                    }
                })),
            )
            .on_click(cx.listener({
                let routine_id = routine_id.clone();
                let doc = manifest.doc.clone();
                move |this, _, window, cx| {
                    this.open_routine_file(doc.clone(), routine_id.clone(), window, cx);
                }
            })),
        );
        if !expanded {
            return section.into_any_element();
        }
        let (selected_index, dimmed_index) = split_selection(selected_index, self.focused);
        let mut rows: Vec<AnyElement> = Vec::new();
        // Captions take no index, which is exactly what makes them unreachable
        // by the cursor; everything else consumes one, in rendered order.
        let mut next_index = || {
            let index = *row_index;
            *row_index += 1;
            index
        };
        for item in self.section_items(manifest) {
            let indent = 1 + item.depth;
            let (row, index) = match item.kind {
                SectionItemKind::Caption(label) => (render_caption(label, cx), None),
                SectionItemKind::Link(link) => {
                    let index = next_index();
                    (
                        self.render_link_row(&routine_id, &link, indent, index, selected_index, cx),
                        Some(index),
                    )
                }
                SectionItemKind::Skill(skill) => {
                    let index = next_index();
                    (
                        self.render_skill_row(manifest, &skill, indent, index, selected_index, cx),
                        Some(index),
                    )
                }
                SectionItemKind::Entry(entry) => {
                    let index = next_index();
                    (
                        self.render_entry_row(
                            &routine_id,
                            &entry,
                            indent,
                            index,
                            selected_index,
                            cx,
                        ),
                        Some(index),
                    )
                }
                SectionItemKind::Group {
                    key,
                    label,
                    expanded: group_expanded,
                } => {
                    let index = next_index();
                    (
                        self.render_group_row(
                            &routine_id,
                            key,
                            label,
                            group_expanded,
                            indent,
                            index,
                            selected_index,
                            cx,
                        ),
                        Some(index),
                    )
                }
                SectionItemKind::BridgeStatus(label) => {
                    let index = next_index();
                    (
                        self.render_bridge_status_row(label, indent, index, selected_index, cx),
                        Some(index),
                    )
                }
                SectionItemKind::BridgeClient(client) => {
                    let index = next_index();
                    (
                        self.render_bridge_client_row(&client, indent, index, selected_index, cx),
                        Some(index),
                    )
                }
            };
            let dimmed = index.is_some() && index == dimmed_index;
            rows.push(self.dim_if_selected(row, dimmed, cx));
        }
        section = section.children(rows);
        section.into_any_element()
    }

    fn dim_if_selected(&self, row: AnyElement, dimmed: bool, cx: &Context<Self>) -> AnyElement {
        if !dimmed {
            return row;
        }
        let background = cx.theme().colors().ghost_element_selected;
        div()
            .w_full()
            .bg(background.opacity(UNFOCUSED_SELECTION_OPACITY))
            .child(row)
            .into_any_element()
    }

    fn render_link_row(
        &self,
        routine_id: &str,
        link: &RoutineLink,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        // Every row carries an icon so labels stay aligned.
        let icon = link_icon(link);
        let open = OpenLink {
            routine: routine_id.to_string(),
            link: link.id.clone(),
        };
        ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-link-{routine_id}-{}",
            link.id
        ))))
        .indent_level(indent)
        .indent_step_size(px(12.))
        .toggle_state(selected_index == Some(index))
        .start_slot(icon.build().size(IconSize::XSmall).color(Color::Muted))
        .child(Label::new(link.name.clone()).size(LabelSize::Small))
        // An unbound action renders as nothing, so a chord appears the moment
        // the user binds one — which is where binding gets discovered.
        .end_slot(KeyBinding::for_action_in(&open, &self.focus_handle, cx).size(rems_from_px(10.)))
        .on_click(cx.listener({
            let routine_id = routine_id.to_string();
            let link = link.clone();
            move |this, _, window, cx| {
                this.open_link(routine_id.clone(), link.clone(), window, cx);
            }
        }))
        .into_any_element()
    }

    fn render_skill_row(
        &self,
        manifest: &RoutineManifest,
        skill: &RoutineSkill,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let run = RunSkill {
            skill: Some(skill.id.clone()),
            mode: None,
        };
        let title = self.skill_run_title(&manifest.id, skill);
        let running = self.chat.as_ref().is_some_and(|chat| {
            chat.read(cx)
                .running_ritual(cx)
                .is_some_and(|ritual| ritual.as_ref() == title)
        });
        let item = ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-skill-{}-{}",
            manifest.id, skill.id
        ))))
        .indent_level(indent)
        .indent_step_size(px(12.))
        .toggle_state(selected_index == Some(index))
        .start_slot(ritual_glyph(
            skill_icon(skill),
            !skill.kind.is_setup(),
            selected_index == Some(index),
        ))
        .child(Label::new(skill.name.clone()).size(LabelSize::Small))
        .when(!skill.summary.is_empty(), |item| {
            item.tooltip(Tooltip::text(skill.summary.clone()))
        });
        // While the ritual's session runs, the row wears a dot instead of its
        // key (V44 §5.13).
        let item = if running {
            item.end_slot(
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(cx.theme().colors().text_accent),
            )
        } else {
            item.end_slot(
                KeyBinding::for_action_in(&run, &self.focus_handle, cx).size(rems_from_px(10.)),
            )
        };
        item
            // The row itself runs the ritual, so reading what it will do needs
            // its own affordance.
            .end_slot_on_hover(
                IconButton::new(
                    ElementId::Name(SharedString::from(format!(
                        "thock-view-skill-{}-{}",
                        manifest.id, skill.id
                    ))),
                    IconName::FileDoc,
                )
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Muted)
                .tooltip(Tooltip::text("Open these instructions"))
                .on_click(cx.listener({
                    let routine_id = manifest.id.clone();
                    let file = skill.file.clone();
                    move |this, _, window, cx| {
                        this.open_routine_file(file.clone(), routine_id.clone(), window, cx);
                    }
                })),
            )
            .on_click(cx.listener({
                let file = skill.file.clone();
                let tier = skill.model;
                move |this, _, window, cx| {
                    this.run_skill(title.clone(), file.clone(), tier, window, cx);
                }
            }))
            .into_any_element()
    }

    fn render_entry_row(
        &self,
        routine_id: &str,
        entry: &CollectionEntry,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = OpenLink {
            routine: routine_id.to_string(),
            link: entry.link_id.clone(),
        };
        ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-entry-{routine_id}-{}",
            entry.link_id
        ))))
        .indent_level(indent)
        .indent_step_size(px(12.))
        .toggle_state(selected_index == Some(index))
        .start_slot(
            Icon::new(IconName::FileDoc)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            Label::new(entry.title.clone())
                .size(LabelSize::Small)
                .truncate(),
        )
        .tooltip(Tooltip::text(entry.title.clone()))
        .end_slot(KeyBinding::for_action_in(&open, &self.focus_handle, cx).size(rems_from_px(10.)))
        .on_click(cx.listener({
            let routine_id = routine_id.to_string();
            let entry = entry.clone();
            move |this, _, window, cx| {
                this.open_collection_entry(routine_id.clone(), entry.clone(), window, cx);
            }
        }))
        .into_any_element()
    }

    /// `Serving on palloma.local:7557 · 2 agents`; `enter` or a click opens
    /// *Connect an agent*.
    fn render_bridge_status_row(
        &self,
        label: SharedString,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        ListItem::new(ElementId::Name("thock-bridge-status".into()))
            .indent_level(indent)
            .indent_step_size(px(12.))
            .toggle_state(selected_index == Some(index))
            .start_slot(
                Icon::new(IconName::Terminal)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(Label::new(label.clone()).size(LabelSize::Small).truncate())
            .tooltip(Tooltip::text(label))
            .end_slot(
                KeyBinding::for_action_in(&ConnectOtherAgent, &self.focus_handle, cx)
                    .size(rems_from_px(10.)),
            )
            .on_click(cx.listener(|_, _, window, cx| {
                window.dispatch_action(ConnectOtherAgent.boxed_clone(), cx)
            }))
            .into_any_element()
    }

    /// `robin · last seen 3 min ago`; `enter` or a click opens the
    /// machine's details, where Disconnect asks first.
    fn render_bridge_client_row(
        &self,
        client: &ClientView,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = client.name.clone();
        ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-bridge-client-{}",
            client.name
        ))))
        .indent_level(indent)
        .indent_step_size(px(12.))
        .toggle_state(selected_index == Some(index))
        .start_slot(
            Icon::new(IconName::Screen)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            Label::new(client.label(Utc::now()))
                .size(LabelSize::Small)
                .truncate(),
        )
        .tooltip(Tooltip::text("This computer's details, and Disconnect"))
        .on_click(cx.listener(move |_, _, window, cx| {
            window.dispatch_action(ShowAgentDetails { name: name.clone() }.boxed_clone(), cx);
        }))
        .into_any_element()
    }

    fn render_group_row(
        &self,
        routine_id: &str,
        key: SharedString,
        label: SharedString,
        expanded: bool,
        indent: usize,
        index: usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-group-{routine_id}-{key}"
        ))))
        .indent_level(indent)
        .indent_step_size(px(12.))
        .toggle_state(selected_index == Some(index))
        // The disclosure sits in the start slot, not in `ListItem::toggle`'s
        // own column, so the chevron lands exactly where its siblings' icons
        // do and the group reads as one of them. The Setup group leads with
        // the settings glyph its steps carry instead, so it never reads as a
        // ritual or a folder of notes; chevrons only ever mean disclosure.
        .start_slot(
            Icon::new(group_lead_icon(&key, expanded))
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
        .on_click(cx.listener({
            let routine_id = routine_id.to_string();
            move |this, _, _window, cx| this.toggle_group(&routine_id, &key, cx)
        }))
        .into_any_element()
    }

    /// An enabled Routine whose definition is missing or invalid collapses
    /// to a visible error row — never a silent skip or a broken panel (V7
    /// §3 criterion 3). Clicking opens the definition to fix it.
    fn render_invalid_routine(
        &self,
        routine_id: &str,
        error: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let manifest_rel = format!(
            "{}/{routine_id}/{}",
            routines::ROUTINES_DIR,
            routines::ROUTINE_MANIFEST_FILE
        );
        ListItem::new(ElementId::Name(SharedString::from(format!(
            "thock-invalid-routine-{routine_id}"
        ))))
        .start_slot(
            Icon::new(IconName::Warning)
                .size(IconSize::Small)
                .color(Color::Error),
        )
        .child(
            Label::new(format!("{routine_id} — invalid routine.toml"))
                .size(LabelSize::Small)
                .color(Color::Error),
        )
        .tooltip(Tooltip::text(error.to_string()))
        .on_click(cx.listener({
            let routine_id = routine_id.to_string();
            move |this, _, window, cx| {
                this.open_definition_in_editor(
                    manifest_rel.clone(),
                    routine_id.clone(),
                    window,
                    cx,
                );
            }
        }))
        .into_any_element()
    }

    /// Opens a `routine.toml` as a plain editor buffer (fix-it path for
    /// error rows).
    fn open_definition_in_editor(
        &mut self,
        relative_path: String,
        _routine_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.vault_root() else {
            return;
        };
        let Ok(path) = routines::vault_file_path(&root, &relative_path) else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        path,
                        OpenOptions {
                            visible: Some(OpenVisible::All),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                })?
                .await?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_add_routine(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut list = v_flex().child(
            ListItem::new("thock-add-routine")
                .toggle_state(self.show_add_routines)
                .start_slot(
                    Icon::new(IconName::Plus)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new("Add Routine").color(Color::Muted))
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.show_add_routines = !this.show_add_routines;
                    cx.notify();
                })),
        );
        if !self.show_add_routines {
            return list;
        }

        if !self.discovered.is_empty() {
            list = list.child(
                div().px_2().pt_1().child(
                    Label::new("In this vault")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
            for discovered in &self.discovered {
                list = list.child(match &discovered.manifest {
                    Ok(manifest) => {
                        let routine_id = manifest.id.clone();
                        let tooltip = if manifest.summary.is_empty() {
                            "Created in this vault.".to_string()
                        } else {
                            format!("{} — created in this vault.", manifest.summary)
                        };
                        ListItem::new(ElementId::Name(SharedString::from(format!(
                            "thock-activate-routine-{}",
                            manifest.id
                        ))))
                        .indent_level(1)
                        .indent_step_size(px(12.))
                        .start_slot(
                            routine_icon(manifest.icon.as_deref())
                                .build()
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(Label::new(manifest.name.clone()).size(LabelSize::Small))
                        .tooltip(Tooltip::text(tooltip))
                        .end_slot(
                            Label::new("Activate")
                                .size(LabelSize::XSmall)
                                .color(Color::Accent),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate_routine(routine_id.clone(), window, cx);
                        }))
                        .into_any_element()
                    }
                    Err(error) => {
                        let routine_id = discovered.id.clone();
                        let manifest_rel = format!(
                            "{}/{routine_id}/{}",
                            routines::ROUTINES_DIR,
                            routines::ROUTINE_MANIFEST_FILE
                        );
                        ListItem::new(ElementId::Name(SharedString::from(format!(
                            "thock-discovered-invalid-{routine_id}"
                        ))))
                        .indent_level(1)
                        .indent_step_size(px(12.))
                        .start_slot(
                            Icon::new(IconName::Warning)
                                .size(IconSize::XSmall)
                                .color(Color::Error),
                        )
                        .child(
                            Label::new(format!("{routine_id} — invalid routine.toml"))
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        )
                        .tooltip(Tooltip::text(error.clone()))
                        .on_click(cx.listener({
                            move |this, _, window, cx| {
                                this.open_definition_in_editor(
                                    manifest_rel.clone(),
                                    routine_id.clone(),
                                    window,
                                    cx,
                                );
                            }
                        }))
                        .into_any_element()
                    }
                });
            }
        }

        for manifest in &self.addable_catalog {
            let routine_id = manifest.id.clone();
            list = list.child(
                ListItem::new(ElementId::Name(SharedString::from(format!(
                    "thock-install-routine-{}",
                    manifest.id
                ))))
                .indent_level(1)
                .indent_step_size(px(12.))
                .start_slot(
                    routine_icon(manifest.icon.as_deref())
                        .build()
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(Label::new(manifest.name.clone()).size(LabelSize::Small))
                .when(!manifest.summary.is_empty(), |item| {
                    item.tooltip(Tooltip::text(manifest.summary.clone()))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.install_routine(routine_id.clone(), window, cx);
                })),
            );
        }

        list = list.child(
            ListItem::new("thock-new-routine")
                .indent_level(1)
                .indent_step_size(px(12.))
                .start_slot(
                    Icon::new(IconName::Sparkle)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(Label::new("New Routine with AI").size(LabelSize::Small))
                .tooltip(Tooltip::text(
                    "Your agent interviews you and writes the Routine's definition, \
                     docs, and skills into this vault.",
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.new_routine(window, cx);
                })),
        );
        if !self.pending_updates.is_empty() {
            let count = self.pending_updates.len();
            let tooltip = format!(
                "Thock ships newer versions of {} you edited: {}. Update Rituals merges them \
                 with your changes, one file at a time, and asks before writing.",
                if count == 1 { "a file" } else { "files" },
                self.pending_updates.join(", ")
            );
            list = list.child(
                ListItem::new("thock-update-rituals")
                    .indent_level(1)
                    .indent_step_size(px(12.))
                    .start_slot(
                        Icon::new(IconName::ArrowCircle)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(if count == 1 {
                            "1 ritual to update".to_string()
                        } else {
                            format!("{count} rituals to update")
                        })
                        .size(LabelSize::Small),
                    )
                    .tooltip(Tooltip::text(tooltip))
                    .end_slot(
                        KeyBinding::for_action_in(
                            &crate::agent_panel::UpdateRituals,
                            &self.focus_handle,
                            cx,
                        )
                        .size(rems_from_px(10.)),
                    )
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(crate::agent_panel::UpdateRituals.boxed_clone(), cx);
                    })),
            );
        }
        list
    }

    fn new_routine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                crate::agent_panel::AgentPanel::launch_in_workspace(
                    workspace,
                    new_routine_launch_request(),
                    window,
                    cx,
                );
            })
            .log_err();
    }

    fn render_non_vault(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .p_2()
            .child(Label::new("This folder isn't a Thock vault.").color(Color::Muted))
            .child(
                Button::new("thock-create-vault", "Create vault here").on_click(cx.listener(
                    |this, _, _window, cx| {
                        this.create_vault_here(cx);
                    },
                )),
            )
    }

    fn render_invalid(&self, error: &str) -> impl IntoElement {
        v_flex()
            .gap_2()
            .p_2()
            .child(Label::new("This vault's config couldn't be loaded.").color(Color::Muted))
            .child(
                Label::new(error.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Error),
            )
            .child(
                Label::new("Fix .thock/config.toml and the panel will recover.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
    }

    /// The Getting started section (V18 §5.4): a caption plus three checkable
    /// step rows, pinned above the Routine sections while the checklist is
    /// active. Completed steps stay visible (checked, muted) until all three
    /// are done, at which point the whole section retires itself.
    fn render_getting_started(
        &self,
        steps: getting_started::Steps,
        row_index: &mut usize,
        selected_index: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (selected_index, dimmed_index) = split_selection(selected_index, self.focused);
        let mut section = v_flex().child(render_caption("Getting started".into(), cx));
        for step in GettingStartedStep::ALL {
            let index = *row_index;
            *row_index += 1;
            let done = step.done(steps);
            section = section.child(
                self.dim_if_selected(
                    ListItem::new(ElementId::Name(SharedString::from(format!(
                        "thock-getting-started-{}",
                        step.key()
                    ))))
                    .indent_level(1)
                    .indent_step_size(px(12.))
                    .toggle_state(selected_index == Some(index))
                    .start_slot(
                        Icon::new(if done {
                            IconName::TodoComplete
                        } else {
                            IconName::TodoPending
                        })
                        .size(IconSize::XSmall)
                        .color(if done {
                            Color::Success
                        } else {
                            Color::Accent
                        }),
                    )
                    .child(
                        Label::new(step.label())
                            .size(LabelSize::Small)
                            .color(if done { Color::Muted } else { Color::Default }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_getting_started_step(step, window, cx);
                    }))
                    .into_any_element(),
                    dimmed_index == Some(index),
                    cx,
                ),
            );
        }
        section.into_any_element()
    }

    fn render_routines(&self, cx: &Context<Self>) -> AnyElement {
        let rows = self.nav_rows();
        let selected_index = self.effective_selected_index(&rows, cx);
        let mut row_index = 0usize;
        let mut sections = Vec::new();
        if let Some(steps) = self.getting_started {
            sections.push(self.render_getting_started(steps, &mut row_index, selected_index, cx));
        }
        for load in &self.routines {
            sections.push(match load {
                RoutineLoad::Loaded(manifest) => {
                    self.render_routine_section(manifest, &mut row_index, selected_index, cx)
                }
                RoutineLoad::Invalid { id, error } => self.render_invalid_routine(id, error, cx),
            });
        }
        v_flex()
            .gap_1()
            .when(self.routines.is_empty(), |this| {
                this.child(
                    div().px_2().py_1().child(
                        Label::new("No Routines are enabled in this vault.")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
            .children(sections)
            // Add Routine is vault chrome, not part of the last section —
            // separate it clearly.
            .child(div().mt_3().mb_1().px_1().child(Divider::horizontal()))
            .child(self.render_add_routine(cx))
            .into_any_element()
    }
}

impl Render for RoutinesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.focused = self.focus_handle.contains_focused(window, cx);
        let content = match &self.vault_status {
            VaultStatus::Valid(_) => self.render_routines(cx),
            VaultStatus::NotAVault => self.render_non_vault(cx).into_any_element(),
            VaultStatus::Invalid { error } => self.render_invalid(error).into_any_element(),
        };
        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("ThockRoutinesPanel");
        key_context.add("menu");
        v_flex()
            .id("thock-routines-panel")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::view_skill))
            .on_action(cx.listener(Self::expand_group))
            .on_action(cx.listener(Self::collapse_group))
            .size_full()
            .overflow_y_scroll()
            .pt_2()
            .pb_2()
            // `ListItem` hangs its disclosure a full rem outside the row's
            // content box, so the left inset has to cover that overhang or the
            // Routine header's chevron sits on the panel border.
            .pl_4()
            .pr_1()
            .child(content)
    }
}

impl EventEmitter<PanelEvent> for RoutinesPanel {}

impl Focusable for RoutinesPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for RoutinesPanel {
    fn persistent_name() -> &'static str {
        // The pre-V7 name, kept so existing dock layout state carries over.
        "Thock Timeline Panel"
    }

    fn panel_key() -> &'static str {
        ROUTINES_PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(240.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::Notepad)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Routines")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        ToggleFocus.boxed_clone()
    }

    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        true
    }

    fn activation_priority(&self) -> u32 {
        // Must be unique across all panels; 0-3 and 5-7 are taken upstream.
        4
    }
}

/// The cursor while it points at a row, else the active note's row, else the
/// first row; `None` only when there are no rows.
fn highlighted_row(
    cursor: Option<usize>,
    row_count: usize,
    active_row: impl FnOnce() -> Option<usize>,
) -> Option<usize> {
    cursor
        .filter(|index| *index < row_count)
        .or_else(active_row)
        .or_else(|| (row_count > 0).then_some(0))
}

/// The selection as the rows draw it, `(full, dimmed)`: in full while the
/// panel has focus, otherwise dimmed, so the cursor stays visible.
fn split_selection(selected_index: Option<usize>, focused: bool) -> (Option<usize>, Option<usize>) {
    if focused {
        (selected_index, None)
    } else {
        (None, selected_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::routines::SkillKind;

    fn link(open: &str, kind: LinkKind, icon: Option<&str>) -> RoutineLink {
        RoutineLink {
            id: "row".into(),
            name: "Row".into(),
            open: open.into(),
            action: None,
            kind,
            icon: icon.map(str::to_string),
            group: None,
            create: false,
        }
    }

    fn skill(icon: Option<&str>) -> RoutineSkill {
        skill_of_kind(SkillKind::Ritual, icon)
    }

    fn skill_of_kind(kind: SkillKind, icon: Option<&str>) -> RoutineSkill {
        RoutineSkill {
            id: "row".into(),
            name: "Row".into(),
            file: "routines/x/skills/row.md".into(),
            kind,
            model: crate::agent::ModelTier::Default,
            summary: String::new(),
            icon: icon.map(str::to_string),
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    #[test]
    fn the_selection_dims_rather_than_vanishing_without_focus() {
        assert_eq!(split_selection(Some(3), true), (Some(3), None));
        assert_eq!(split_selection(Some(3), false), (None, Some(3)));
        assert_eq!(split_selection(None, false), (None, None));
    }

    #[test]
    fn row_icons_default_by_kind() {
        assert_eq!(
            link_icon(&link("daily/2026-08-17.md", LinkKind::Editor, None)),
            RowIcon::Named(IconName::Notepad)
        );
        assert_eq!(
            link_icon(&link("daily/2026-08-17.md", LinkKind::Preview, None)),
            RowIcon::Named(IconName::Notepad)
        );
        assert_eq!(
            link_icon(&link("finance/ledger.csv", LinkKind::Editor, None)),
            RowIcon::Named(IconName::FileCode)
        );
        assert_eq!(
            link_icon(&link("weekly/site/index.html", LinkKind::Browser, None)),
            RowIcon::Path(DASHBOARD_ICON)
        );
        // A verb reads as a verb: rituals default to the run glyph, setup
        // steps to the settings one.
        assert_eq!(skill_icon(&skill(None)), RowIcon::Path(RITUAL_ICON));
        assert_eq!(
            skill_icon(&skill_of_kind(SkillKind::Setup, None)),
            RowIcon::Named(IconName::Settings)
        );
        // The Setup group leads with its steps' glyph; every other group
        // leads with the chevron that says it opens.
        assert_eq!(group_lead_icon(SETUP_GROUP, false), IconName::Settings);
        assert_eq!(
            group_lead_icon("Older notes", false),
            IconName::ChevronRight
        );
        assert_eq!(group_lead_icon("Older notes", true), IconName::ChevronDown);
    }

    fn named_link(id: &str, group: Option<&str>) -> RoutineLink {
        RoutineLink {
            id: id.into(),
            name: id.into(),
            open: format!("daily/{id}.md"),
            action: None,
            kind: LinkKind::Editor,
            icon: None,
            group: group.map(str::to_string),
            create: false,
        }
    }

    fn named_skill(id: &str, kind: SkillKind) -> RoutineSkill {
        RoutineSkill {
            id: id.into(),
            name: id.into(),
            file: format!("routines/x/skills/{id}.md"),
            kind,
            model: crate::agent::ModelTier::Default,
            summary: String::new(),
            icon: None,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    fn manifest(links: Vec<RoutineLink>, skills: Vec<RoutineSkill>) -> RoutineManifest {
        RoutineManifest {
            schema: 2,
            id: "x".into(),
            name: "X".into(),
            version: 1,
            summary: String::new(),
            icon: None,
            doc: "routines/x/X.md".into(),
            agent_doc: None,
            links,
            collections: Vec::new(),
            scaffold: Vec::new(),
            skills,
            onboarding: None,
            warnings: Vec::new(),
        }
    }

    /// A compact transcript of a section, so the ordering rules read as one
    /// list rather than a pile of index assertions.
    fn transcript(items: &[SectionItem]) -> Vec<String> {
        items
            .iter()
            .map(|item| {
                let indent = "  ".repeat(item.depth);
                match &item.kind {
                    SectionItemKind::Caption(label) => format!("# {label}"),
                    SectionItemKind::Link(link) => format!("{indent}link {}", link.id),
                    SectionItemKind::Skill(skill) => format!("{indent}skill {}", skill.id),
                    SectionItemKind::Entry(entry) => format!("{indent}entry {}", entry.title),
                    SectionItemKind::Group { label, .. } => format!("{indent}> {label}"),
                    SectionItemKind::BridgeStatus(label) => format!("{indent}status {label}"),
                    SectionItemKind::BridgeClient(client) => {
                        format!("{indent}client {}", client.name)
                    }
                }
            })
            .collect()
    }

    fn books() -> Vec<CollectionView> {
        use crate::routine_collections::{CollectionGroup, CollectionItems};
        let entry = |stem: &str, title: &str| CollectionEntry {
            link_id: stem.to_string(),
            title: title.to_string(),
            rel_path: format!("books/{stem}.md"),
        };
        vec![
            CollectionView {
                id: "books".into(),
                name: "Books".into(),
                items: CollectionItems::Flat(vec![
                    entry("books/a", "A Fé"),
                    entry("books/m", "Mistborn"),
                ]),
            },
            CollectionView {
                id: "authors".into(),
                name: "Authors".into(),
                items: CollectionItems::Grouped(vec![
                    CollectionGroup {
                        label: "Brandon Sanderson".into(),
                        entries: vec![entry("authors/m", "Mistborn")],
                    },
                    CollectionGroup {
                        label: "Timothy Keller".into(),
                        entries: vec![entry("authors/a", "A Fé")],
                    },
                ]),
            },
            CollectionView {
                id: "podcasts".into(),
                name: "Podcasts".into(),
                items: CollectionItems::Flat(Vec::new()),
            },
        ]
    }

    #[test]
    fn collections_list_their_notes_and_nest_by_field() {
        let manifest = manifest(Vec::new(), vec![named_skill("connect", SkillKind::Setup)]);
        // Closed by default; the empty Podcasts collection takes no row.
        assert_eq!(
            transcript(&section_items(&manifest, &HashSet::new(), &books(), None)),
            ["# Notes", "> Books", "> Authors", "> Setup"]
        );

        let expanded = HashSet::from([
            group_key("x", &collection_group_key("books")),
            group_key("x", &collection_group_key("authors")),
            group_key("x", &collection_subgroup_key("authors", "Timothy Keller")),
        ]);
        let items = section_items(&manifest, &expanded, &books(), None);
        assert_eq!(
            transcript(&items),
            [
                "# Notes",
                "> Books",
                "  entry A Fé",
                "  entry Mistborn",
                "> Authors",
                "  > Brandon Sanderson",
                "  > Timothy Keller",
                "    entry A Fé",
                "> Setup",
            ]
        );
        // `left` on a book closes the author it sits under, and the author
        // row knows which collection holds it.
        let parents: Vec<Option<&str>> = items.iter().map(|item| item.group.as_deref()).collect();
        assert_eq!(
            parents[7],
            Some(collection_subgroup_key("authors", "Timothy Keller").as_str())
        );
        assert_eq!(parents[6], Some(collection_group_key("authors").as_str()));

        // The same title in two collections is two distinct rows.
        let rows = nav_rows_of_with(&manifest, &expanded, &books());
        let keys: HashSet<String> = rows.iter().map(row_key).collect();
        assert_eq!(keys.len(), rows.len());
    }

    #[test]
    fn collections_count_as_places_for_captions() {
        let manifest = manifest(Vec::new(), vec![named_skill("wrap", SkillKind::Ritual)]);
        assert_eq!(
            transcript(&section_items(&manifest, &HashSet::new(), &books(), None)),
            ["# Notes", "> Books", "> Authors", "# Rituals", "skill wrap"]
        );
    }

    #[test]
    fn section_demotes_grouped_links_and_setup_steps() {
        let manifest = manifest(
            vec![
                named_link("today", None),
                named_link("yesterday", Some("Older notes")),
                named_link("this-week", None),
                named_link("last-week", Some("Older notes")),
            ],
            vec![
                named_skill("wrap-today", SkillKind::Ritual),
                named_skill("connect-google", SkillKind::Setup),
                named_skill("week-review", SkillKind::Ritual),
                named_skill("onboarding", SkillKind::Setup),
            ],
        );
        // Groups start closed: the two demoted links and both setup steps
        // cost one row each, not four.
        assert_eq!(
            transcript(&section_items(&manifest, &HashSet::new(), &[], None)),
            vec![
                "# Notes",
                "link today",
                "link this-week",
                "> Older notes",
                "# Rituals",
                "skill wrap-today",
                "skill week-review",
                "> Setup",
            ]
        );
    }

    #[test]
    fn expanded_groups_nest_their_members_in_place() {
        let manifest = manifest(
            vec![
                named_link("today", None),
                named_link("yesterday", Some("Older notes")),
            ],
            vec![named_skill("onboarding", SkillKind::Setup)],
        );
        let expanded = HashSet::from([group_key("x", "Older notes")]);
        assert_eq!(
            transcript(&section_items(&manifest, &expanded, &[], None)),
            vec![
                "# Notes",
                "link today",
                "> Older notes",
                "  link yesterday",
                "> Setup",
            ]
        );
    }

    #[test]
    fn a_section_with_nothing_to_separate_gets_no_captions() {
        let links_only = manifest(vec![named_link("today", None)], Vec::new());
        assert_eq!(
            transcript(&section_items(&links_only, &HashSet::new(), &[], None)),
            vec!["link today"]
        );
        let skills_only = manifest(
            Vec::new(),
            vec![named_skill("wrap-today", SkillKind::Ritual)],
        );
        assert_eq!(
            transcript(&section_items(&skills_only, &HashSet::new(), &[], None)),
            vec!["skill wrap-today"]
        );
    }

    /// Captions take no keyboard stop, so every row the cursor can land on
    /// must line up with a rendered, actionable item.
    #[test]
    fn every_selectable_row_is_an_action() {
        let manifest = manifest(
            vec![named_link("today", None), named_link("old", Some("Older"))],
            vec![
                named_skill("wrap", SkillKind::Ritual),
                named_skill("setup", SkillKind::Setup),
            ],
        );
        let items = section_items(&manifest, &HashSet::new(), &[], None);
        let selectable = items
            .iter()
            .filter(|item| !matches!(item.kind, SectionItemKind::Caption(_)))
            .count();
        assert_eq!(items.len(), selectable + 2, "expected two captions");
        assert_eq!(selectable, 4, "today, Older, wrap, Setup");
    }

    fn nav_rows_of(manifest: &RoutineManifest, expanded: &HashSet<String>) -> Vec<NavRow> {
        nav_rows_of_with(manifest, expanded, &[])
    }

    fn nav_rows_of_with(
        manifest: &RoutineManifest,
        expanded: &HashSet<String>,
        collections: &[CollectionView],
    ) -> Vec<NavRow> {
        section_items(manifest, expanded, collections, None)
            .into_iter()
            .filter_map(|item| nav_row(&manifest.id, item))
            .collect()
    }

    #[test]
    fn the_agents_section_leads_with_its_status_and_lists_its_machines() {
        let mut manifest = manifest(vec![named_link("agent-memory", None)], vec![]);
        manifest.id = bridge_service::AGENTS_ROUTINE_ID.to_string();
        let bridge = BridgeSummary {
            state: BridgeState::Serving {
                address: "palloma.local".into(),
                port: 7557,
            },
            clients: vec![ClientView {
                name: "robin".into(),
                last_seen: String::new(),
                paired_at: String::new(),
                last_harness: String::new(),
                paired_via: String::new(),
            }],
        };
        let items = section_items(&manifest, &HashSet::new(), &[], Some(&bridge));
        assert_eq!(
            transcript(&items),
            vec![
                "status Serving on palloma.local:7557 · 1 agent",
                "> Connected agents",
                "link agent-memory",
            ]
        );
        let mut expanded = HashSet::new();
        expanded.insert(group_key(&manifest.id, CONNECTED_AGENTS_GROUP));
        let items = section_items(&manifest, &expanded, &[], Some(&bridge));
        assert_eq!(
            transcript(&items),
            vec![
                "status Serving on palloma.local:7557 · 1 agent",
                "> Connected agents",
                "  client robin",
                "link agent-memory",
            ]
        );
        let rows: Vec<NavRow> = items
            .into_iter()
            .filter_map(|item| nav_row(&manifest.id, item))
            .collect();
        assert!(matches!(rows[0].kind, NavRowKind::BridgeStatus));
        assert!(matches!(&rows[2].kind, NavRowKind::BridgeClient(name) if name == "robin"));
        assert_eq!(rows[2].group.as_deref(), Some(CONNECTED_AGENTS_GROUP));

        // Any other Routine, or no service, shows nothing of the bridge.
        let other = self::manifest(vec![named_link("today", None)], vec![]);
        assert_eq!(
            transcript(&section_items(&other, &HashSet::new(), &[], Some(&bridge))),
            vec!["link today"]
        );
        assert_eq!(
            transcript(&section_items(&manifest, &HashSet::new(), &[], None)),
            vec!["link agent-memory"]
        );
    }

    #[test]
    fn the_rail_always_shows_a_selection_when_it_has_rows() {
        assert_eq!(highlighted_row(None, 5, || None), Some(0), "the first row");
        assert_eq!(
            highlighted_row(None, 5, || Some(3)),
            Some(3),
            "the open note"
        );
        assert_eq!(
            highlighted_row(Some(2), 5, || Some(3)),
            Some(2),
            "the cursor"
        );
        assert_eq!(
            highlighted_row(Some(9), 5, || None),
            Some(0),
            "a stale cursor"
        );
        assert_eq!(highlighted_row(None, 0, || None), None, "an empty rail");
    }

    #[test]
    fn toggling_a_group_keeps_the_cursor_on_its_row() {
        let manifest = manifest(
            vec![
                named_link("today", None),
                named_link("yesterday", Some("Older notes")),
            ],
            vec![named_skill("wrap-today", SkillKind::Ritual)],
        );
        let group_row = nav_key("x", "group", "Older notes");
        let wrap = nav_key("x", "skill", "wrap-today");
        let yesterday = nav_key("x", "link", "yesterday");

        // Opening the group inserts a row above the ritual: the cursor moves
        // with the row, not with the index.
        let closed = nav_rows_of(&manifest, &HashSet::new());
        assert_eq!(reanchor_selection(&closed, &wrap, &group_row), Some(2));
        let expanded = nav_rows_of(&manifest, &HashSet::from([group_key("x", "Older notes")]));
        assert_eq!(reanchor_selection(&expanded, &wrap, &group_row), Some(3));

        // Closing it takes the cursor's row with it, so the cursor lands on
        // the group row rather than on whatever index survives.
        assert_eq!(
            reanchor_selection(&expanded, &yesterday, &group_row),
            Some(2)
        );
        assert_eq!(reanchor_selection(&closed, &yesterday, &group_row), Some(1));
    }

    #[test]
    fn manifest_icons_override_defaults_and_bad_names_fall_back() {
        assert_eq!(
            link_icon(&link("finance/plan.md", LinkKind::Editor, Some("hash"))),
            RowIcon::Named(IconName::Hash)
        );
        // Any snake_case IconName works, not just a curated list.
        assert_eq!(
            skill_icon(&skill(Some("sparkle"))),
            RowIcon::Named(IconName::Sparkle)
        );
        // Aliases for the names that have no one-for-one IconName.
        assert_eq!(
            manifest_icon("todo"),
            Some(RowIcon::Named(IconName::ListTodo))
        );
        assert_eq!(
            manifest_icon("html"),
            Some(RowIcon::Path("icons/file_icons/html.svg"))
        );
        // A typo must not blank the row out.
        assert_eq!(
            link_icon(&link("finance/plan.md", LinkKind::Editor, Some("hashh"))),
            RowIcon::Named(IconName::Notepad)
        );
        assert_eq!(skill_icon(&skill(Some("nope"))), RowIcon::Path(RITUAL_ICON));
        assert_eq!(routine_icon(Some("nope")), RowIcon::Named(IconName::Blocks));
        assert_eq!(routine_icon(None), RowIcon::Named(IconName::Blocks));
    }

    #[test]
    fn the_dashboard_icon_ships() {
        let svg = include_str!("../../../assets/icons/thock/dashboard.svg");
        assert!(svg.starts_with("<svg"));
        assert_eq!(DASHBOARD_ICON, "icons/thock/dashboard.svg");
    }

    /// A workspace over a real tempdir vault with the Agents Routine, the
    /// shipped Linux keymap bound, the bridge serving on a loopback port
    /// with one paired machine, and the Routines panel focused.
    async fn agents_panel(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<Workspace>,
        gpui::Entity<RoutinesPanel>,
        gpui::Entity<crate::bridge_service::BridgeService>,
        tempfile::TempDir,
        &mut gpui::VisualTestContext,
    ) {
        use crate::bridge_service::{self, BridgeService};
        use fs::FakeFs;
        use gpui::{KeyBinding, VisualTestContext};
        use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
        use workspace::MultiWorkspace;

        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            let key_bindings: Vec<KeyBinding> = match KeymapFile::load(
                include_str!("../../../assets/keymaps/default-linux.json"),
                cx,
            ) {
                KeymapFileLoadResult::Success { key_bindings }
                | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
                KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
            };
            cx.bind_keys(key_bindings);
        });
        // The desk serves from a real thread, which the scheduler is told
        // to expect.
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        scaffold_vault(&root).unwrap();
        routines::install_routine(&root, bridge_service::AGENTS_ROUTINE_ID).unwrap();
        let vault = match Vault::detect(&root) {
            VaultStatus::Valid(vault) => vault,
            other => panic!("{other:?}"),
        };
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            &root,
            serde_json::json!({
                ".thock": {
                    "config.toml": std::fs::read_to_string(root.join(".thock/config.toml")).unwrap(),
                    "routines": { "agents": { "bridge.toml": "port = 0\nbind = \"127.0.0.1\"\n" } },
                },
            }),
        )
        .await;
        let project = Project::test(fs, [root.as_path()], cx).await;
        cx.run_until_parked();
        let service = cx.update(|cx| BridgeService::attach_for_test(vault, &project, cx));
        cx.run_until_parked();
        service.update(cx, |service, cx| {
            service.add_client_for_test("robin", "token", cx)
        });

        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            bridge_service::register_workspace_actions(workspace);
            let panel = RoutinesPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            workspace.focus_panel::<RoutinesPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        (workspace, panel, service, dir, cx)
    }

    /// Puts the keyboard cursor on the Agents section's status row.
    fn select_status_row(
        panel: &gpui::Entity<RoutinesPanel>,
        cx: &mut gpui::VisualTestContext,
    ) -> usize {
        let status_index = panel.read_with(cx, |panel, _| {
            panel
                .nav_rows()
                .iter()
                .position(|row| matches!(row.kind, NavRowKind::BridgeStatus))
                .expect("the Agents section leads with its status row")
        });
        panel.update(cx, |panel, cx| {
            panel.selected_index = Some(status_index);
            cx.notify();
        });
        status_index
    }

    /// Opens the Connected agents group and lands the cursor on robin's row.
    fn select_robin(panel: &gpui::Entity<RoutinesPanel>, cx: &mut gpui::VisualTestContext) {
        let status_index = select_status_row(panel, cx);
        panel.update(cx, |panel, cx| {
            panel.selected_index = Some(status_index + 1);
            cx.notify();
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let selected = panel.read_with(cx, |panel, cx| {
            panel.selected_row(cx).map(|row| row_key(&row))
        });
        assert_eq!(
            selected.as_deref(),
            Some(nav_key(bridge_service::AGENTS_ROUTINE_ID, "client", "robin").as_str())
        );
    }

    fn details_open(
        workspace: &gpui::Entity<Workspace>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<gpui::Entity<crate::agent_details::AgentDetailsModal>> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<crate::agent_details::AgentDetailsModal>(cx)
        })
    }

    /// The Agents section's rows work from the keyboard (CLAUDE.md panels
    /// rule): `enter` on the status row opens *Connect an agent* and
    /// `escape` hands focus back.
    #[gpui::test]
    async fn enter_on_the_status_row_opens_connect_an_agent(cx: &mut gpui::TestAppContext) {
        use crate::connect_agent::ConnectAgentModal;
        let (workspace, panel, _service, _dir, cx) = agents_panel(cx).await;
        let status_index = select_status_row(&panel, cx);
        assert!(panel.read_with(cx, |panel, _| panel.nav_rows().len() > status_index + 1));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_modal::<ConnectAgentModal>(cx)
                .is_some()),
            "enter on the status row opens Connect an agent"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<ConnectAgentModal>(cx).is_none()
        }));
        let panel_focus = panel.read_with(cx, |panel, _| panel.focus_handle.clone());
        assert!(
            cx.update(|window, _| panel_focus.is_focused(window)),
            "escape gives the panel its focus back"
        );
    }

    /// `enter` on a machine's row opens its details and nothing else;
    /// Disconnect is behind a confirmation that `escape` backs out of, and
    /// confirming it removes the machine and closes the modal.
    #[gpui::test]
    async fn a_machine_row_opens_details_and_disconnect_asks_first(cx: &mut gpui::TestAppContext) {
        use crate::agent_details::Choice;
        let (workspace, panel, service, _dir, cx) = agents_panel(cx).await;
        let connected = |cx: &mut gpui::VisualTestContext| {
            service.read_with(cx, |service, _| service.clients().len() == 1)
        };
        select_robin(&panel, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let modal = details_open(&workspace, cx).expect("enter opens the details");
        assert!(connected(cx), "opening the details disconnects nothing");
        assert!(!modal.read_with(cx, |modal, _| modal.confirming));

        // Disconnect is the first button: enter asks first.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            modal.read_with(cx, |modal, _| modal.confirming),
            "the confirmation is shown"
        );
        assert!(connected(cx));

        // escape on the confirmation goes back to the details, not out.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(details_open(&workspace, cx).is_some());
        assert!(!modal.read_with(cx, |modal, _| modal.confirming));

        // down reaches Close; up comes back to Disconnect.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(modal.read_with(cx, |modal, _| modal.selected), Choice::Keep);
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(
            modal.read_with(cx, |modal, _| modal.selected),
            Choice::Disconnect
        );

        // enter on Disconnect, then enter on the confirmed Disconnect.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(modal.read_with(cx, |modal, _| modal.confirming));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(details_open(&workspace, cx).is_none(), "the modal closed");
        assert!(
            service.read_with(cx, |service, _| service.clients().is_empty()),
            "the machine is disconnected"
        );
    }

    /// `escape` from the details closes them with the machine still
    /// connected.
    #[gpui::test]
    async fn escape_from_the_details_keeps_the_machine(cx: &mut gpui::TestAppContext) {
        let (workspace, panel, service, _dir, cx) = agents_panel(cx).await;
        select_robin(&panel, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(details_open(&workspace, cx).is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(details_open(&workspace, cx).is_none());
        assert_eq!(
            service.read_with(cx, |service, _| service.clients().len()),
            1,
            "escape disconnects nothing"
        );
        let panel_focus = panel.read_with(cx, |panel, _| panel.focus_handle.clone());
        assert!(cx.update(|window, _| panel_focus.is_focused(window)));
    }
}
