//! The desk check-in (spec `thock/specs/v59-health-routine.md` §8.1): a
//! two-step sheet asking whether anything was unusual today, then what was
//! had and taken, with an optional note. Saving replaces the day's
//! `## Health` section through the shared builder in `thock_sync_core`.
//! Also `thock::ToggleHealthTag` (§8.2), which tags the line under the cursor,
//! and the energy reading (spec `thock/specs/v63-energy-check-in.md` §6.1):
//! `thock::LogEnergy` opens a five-row picker, `thock::LogEnergyLevel` writes
//! at once, both appending one line to this month's health log.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::{Duration as Days, NaiveDate};
use editor::Editor;
use fs::Fs;
use gpui::{
    Action, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyContext,
    Render, SharedString, Task, WeakEntity, Window, actions, prelude::*,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::Project;
use schemars::JsonSchema;
use serde::Deserialize;
use thock_sync_core::{
    CHECK_IN_PATH, CheckIn, CheckInItem, ENERGY_MAX, ENERGY_MIN, HealthEntry, MEDICATIONS_PATH,
    Medication, Operation, Outcome, Placement, Write, apply, check_in_day, energy_log_line,
    health_log_path, health_log_seed, health_section_lines, parse_check_in, parse_health_section,
    parse_medications, place_health_section,
};
use ui::{Checkbox, ListItem, ToggleState, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::health_timeline::health_enabled;
use crate::notes::{EnsureNoteOutcome, NoteKind};
use crate::reminders::ReminderClock;
use crate::vault::{Vault, VaultStatus};

actions!(
    thock,
    [
        /// Check in for today: anything unusual, then what you had and took.
        HealthCheckIn,
        /// Check in for yesterday.
        HealthCheckInYesterday,
        /// Tick or untick the selected item of the check-in.
        ToggleHealthCheckInItem,
        /// Answer "nothing unusual" and move on to what you had and took.
        HealthCheckInNothingUnusual,
        /// Go back to the check-in's previous step.
        HealthCheckInBack,
        /// Move between the check-in's list and its note.
        FocusHealthCheckInNote,
        /// Add #health to the end of this line, or remove it.
        ToggleHealthTag,
        /// Log how your energy is right now, from 1 (drained) to 5 (full).
        LogEnergy,
    ]
);

/// Log your energy right now at this level, from 1 (drained) to 5 (full).
#[derive(Clone, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = thock)]
#[serde(deny_unknown_fields)]
pub struct LogEnergyLevel {
    pub level: u8,
}

const KEY_CONTEXT: &str = "ThockHealthCheckIn";
const ENERGY_KEY_CONTEXT: &str = "ThockEnergyPicker";
const ENERGY_DISABLED: &str = "Enable the Health Routine in the Routines panel to log energy.";

pub fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| install_health_tag(editor, cx))
        .detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &HealthCheckIn, window, cx| {
            open_check_in(workspace, Offset::Today, Opening::Ask, window, cx);
        });
        workspace.register_action(|workspace, _: &HealthCheckInYesterday, window, cx| {
            open_check_in(workspace, Offset::Yesterday, Opening::Ask, window, cx);
        });
        workspace.register_action(|workspace, _: &LogEnergy, window, cx| {
            open_energy_picker(workspace, window, cx);
        });
        workspace.register_action(|workspace, action: &LogEnergyLevel, _, cx| {
            log_energy_in_workspace(workspace, action.level, cx);
        });
    })
    .detach();
}

/// Offers `ToggleHealthTag` on full, writable editors over a vault's
/// Markdown note. Whether the Health Routine is enabled is checked on each
/// use, so a note opened before the Routine was enabled works too.
fn install_health_tag(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() || editor.read_only(cx) {
        return;
    }
    let Some(root) = editor_vault_root(editor, cx) else {
        return;
    };
    if !matches!(Vault::detect(&root), VaultStatus::Valid(_)) {
        return;
    }
    let editor_handle = cx.weak_entity();
    editor
        .register_action::<ToggleHealthTag>(move |_, window, cx| {
            let enabled = match Vault::detect(&root) {
                VaultStatus::Valid(vault) => health_enabled(&vault),
                _ => false,
            };
            if !enabled {
                if let Some(workspace) = editor_handle
                    .upgrade()
                    .and_then(|editor| editor.read(cx).workspace())
                {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_error(
                            "Enable the Health Routine in the Routines panel to tag lines."
                                .to_string(),
                            cx,
                        );
                    });
                }
                return;
            }
            if let Some(editor) = editor_handle.upgrade() {
                editor.update(cx, |editor, cx| toggle_tag_at_cursor(editor, window, cx));
            }
        })
        .detach();
}

/// The root of the worktree holding the editor's Markdown file.
fn editor_vault_root(editor: &Editor, cx: &App) -> Option<std::path::PathBuf> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?;
    if file.path().extension() != Some("md") {
        return None;
    }
    Some(
        project::File::from_dyn(Some(file))?
            .worktree
            .read(cx)
            .abs_path()
            .to_path_buf(),
    )
}

fn toggle_tag_at_cursor(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let text = snapshot.text();
    let cursor = editor
        .selections
        .newest::<text::Point>(&editor.display_snapshot(cx))
        .head();
    let row = cursor.row;
    let Some(edit) = toggle_health_tag(&text, row as usize) else {
        return;
    };
    let start = text::Point::new(row, edit.range.start as u32);
    let end = text::Point::new(row, edit.range.end as u32);
    editor.transact(window, cx, |editor, _, cx| {
        editor.edit([(start..end, edit.text)], cx);
    });
}

/// A change to one line: replace the byte `range` of the line with `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEdit {
    pub range: std::ops::Range<usize>,
    pub text: String,
}

/// What `ToggleHealthTag` does to line `row` of `note` (§8.2): removes a bare
/// `#health` the note's own parse finds there, with the space before it, or
/// appends ` #health` before the line's trailing HTML comments. `None` when
/// the line has no such row, or a tag can't count there (a heading, a fence,
/// front matter, a comment).
pub fn toggle_health_tag(note: &str, row: usize) -> Option<LineEdit> {
    let line = note.split('\n').nth(row)?;
    let line = line.strip_suffix('\r').unwrap_or(line);
    let tags_on = |text: &str| -> Vec<thock_sync_core::LineTag> {
        thock_sync_core::note_tags(text)
            .into_iter()
            .find(|(index, _)| *index == row)
            .map(|(_, tags)| tags)
            .unwrap_or_default()
    };
    if let Some(tag) = tags_on(note).into_iter().find(|tag| tag.tag == "health") {
        let before = &line[..tag.range.start];
        let start = before
            .strip_suffix(' ')
            .map_or(tag.range.start, |rest| rest.len());
        return Some(LineEdit {
            range: start..tag.range.end,
            text: String::new(),
        });
    }
    let content_end = thock_sync_core::trailing_comments_start(line);
    // `content_end` is already past the words' trailing whitespace, so the
    // space before any comments stays where it is.
    let text = match (
        line[..content_end].trim().is_empty(),
        content_end < line.len(),
    ) {
        (false, _) => " #health",
        (true, true) => "#health ",
        (true, false) => "#health",
    };
    let edit = LineEdit {
        range: content_end..content_end,
        text: text.to_string(),
    };
    let mut edited_line = line.to_string();
    edited_line.replace_range(edit.range.clone(), &edit.text);
    let mut lines: Vec<&str> = note.split('\n').collect();
    *lines.get_mut(row)? = &edited_line;
    tags_on(&lines.join("\n"))
        .iter()
        .any(|tag| tag.tag == "health")
        .then_some(edit)
}

/// Which day the sheet is for, from the check-in day (§8.1's 04:00 rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offset {
    Today,
    Yesterday,
}

/// How the sheet opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    /// On the first question.
    Ask,
    /// On the second step, the first answered *nothing unusual* (the
    /// prompt's **Nothing unusual**: exposures are always asked).
    NothingUnusual,
}

/// The vault the workspace is on.
pub(crate) fn workspace_vault(workspace: &Workspace, cx: &App) -> Option<Vault> {
    let root = workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()?
        .read(cx)
        .abs_path()
        .to_path_buf();
    match Vault::detect(&root) {
        VaultStatus::Valid(vault) => Some(vault),
        _ => None,
    }
}

/// Reads the check-in's files and opens the sheet for the day. Shows why
/// when it can't.
pub fn open_check_in(
    workspace: &mut Workspace,
    offset: Offset,
    opening: Opening,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(vault) = workspace_vault(workspace, cx).filter(health_enabled) else {
        workspace.show_error(
            "Enable the Health Routine in the Routines panel to check in.".to_string(),
            cx,
        );
        return;
    };
    let today = check_in_day(ReminderClock::global(cx).now());
    let day = match offset {
        Offset::Today => today,
        Offset::Yesterday => today - Days::days(1),
    };
    open_check_in_on(workspace, vault, day, opening, window, cx);
}

/// Opens the sheet for `day` in the workspace on `vault`.
pub fn open_check_in_on(
    workspace: &mut Workspace,
    vault: Vault,
    day: NaiveDate,
    opening: Opening,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let fs = project.read(cx).fs().clone();
    let today = check_in_day(ReminderClock::global(cx).now());
    // An answer saved only in an open editor counts.
    let open_note = open_buffer_text(&project, &vault.note_path(NoteKind::Daily, day), cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let loaded = load(&fs, &vault, day, open_note).await;
        workspace.update_in(cx, |workspace, window, cx| match loaded {
            Ok(loaded) => {
                // A sheet already open for the day keeps its ticks; one open
                // for another day gives way to this one.
                if let Some(open) = workspace.active_modal::<HealthCheckInSheet>(cx) {
                    if open.read(cx).day() == day {
                        return;
                    }
                    workspace.hide_modal(window, cx);
                }
                let project = project.downgrade();
                workspace.toggle_modal(window, cx, |window, cx| {
                    HealthCheckInSheet::new(
                        fs, vault, project, day, today, loaded, opening, window, cx,
                    )
                });
            }
            Err(error) => {
                workspace.show_error(format!("Couldn't open the check-in: {error:#}"), cx);
            }
        })
    })
    .detach_and_log_err(cx);
}

/// The text of the note at `path` when an editor has it open, unsaved
/// changes included.
pub(crate) fn open_buffer_text(
    project: &Entity<Project>,
    path: &std::path::Path,
    cx: &App,
) -> Option<String> {
    let project = project.read(cx);
    let project_path = project.project_path_for_absolute_path(path, cx)?;
    let buffer = project.get_open_buffer(&project_path, cx)?;
    Some(buffer.read(cx).text())
}

/// What the sheet starts from.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub symptoms: Vec<CheckInItem>,
    pub exposures: Vec<CheckInItem>,
    /// The medications active on the day.
    pub medications: Vec<Medication>,
    /// The day's current `## Health` section.
    pub entry: Option<HealthEntry>,
}

async fn load_optional(fs: &Arc<dyn Fs>, path: &std::path::Path) -> Result<Option<String>> {
    if !fs.is_file(path).await {
        return Ok(None);
    }
    let text = fs
        .load(path)
        .await
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(text))
}

async fn load(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    day: NaiveDate,
    open_note: Option<String>,
) -> Result<Loaded> {
    let definition = parse_check_in(
        &load_optional(fs, &vault.root.join(CHECK_IN_PATH))
            .await?
            .unwrap_or_default(),
    );
    let medications = parse_medications(
        &load_optional(fs, &vault.root.join(MEDICATIONS_PATH))
            .await?
            .unwrap_or_default(),
    )
    .into_iter()
    .filter(|medication| medication.is_active(day))
    .collect();
    let note = match open_note {
        Some(text) => Some(text),
        None => load_optional(fs, &vault.note_path(NoteKind::Daily, day)).await?,
    };
    let entry = note.and_then(|text| parse_health_section(&text));
    Ok(Loaded {
        symptoms: definition.symptoms,
        exposures: definition.exposures,
        medications,
        entry,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Symptoms,
    HadAndTook,
}

pub struct HealthCheckInSheet {
    focus_handle: FocusHandle,
    note: Entity<Editor>,
    fs: Arc<dyn Fs>,
    vault: Vault,
    project: WeakEntity<Project>,
    day: NaiveDate,
    today: NaiveDate,
    step: Step,
    selected: usize,
    symptoms: Vec<CheckInItem>,
    exposures: Vec<CheckInItem>,
    medications: Vec<Medication>,
    ticked_symptoms: BTreeSet<String>,
    ticked_exposures: BTreeSet<String>,
    ticked_medications: BTreeSet<String>,
    /// Keys an earlier answer holds that the lists no longer offer (a label
    /// renamed since): kept, so saving never drops them.
    kept_symptoms: Vec<String>,
    kept_exposures: Vec<String>,
    kept_medications: Vec<String>,
    error: Option<SharedString>,
    saving: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for HealthCheckInSheet {}
impl ModalView for HealthCheckInSheet {}

impl Focusable for HealthCheckInSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The keys of `values` the `offered` items hold, and the rest.
fn split_keys(values: &[String], offered: &[&str]) -> (BTreeSet<String>, Vec<String>) {
    let mut ticked = BTreeSet::new();
    let mut kept = Vec::new();
    for value in values {
        if offered.contains(&value.as_str()) {
            ticked.insert(value.clone());
        } else if !kept.contains(value) {
            kept.push(value.clone());
        }
    }
    (ticked, kept)
}

impl HealthCheckInSheet {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        fs: Arc<dyn Fs>,
        vault: Vault,
        project: WeakEntity<Project>,
        day: NaiveDate,
        today: NaiveDate,
        loaded: Loaded,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let previous = loaded.entry;
        let note = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("A note, if you want one", window, cx);
            if let Some(text) = previous.as_ref().and_then(|entry| entry.note.clone()) {
                editor.set_text(text, window, cx);
            }
            editor
        });
        cx.observe(&note, |_, _, cx| cx.notify()).detach();
        let symptom_keys: Vec<&str> = loaded
            .symptoms
            .iter()
            .map(|item| item.key.as_str())
            .collect();
        let exposure_keys: Vec<&str> = loaded
            .exposures
            .iter()
            .map(|item| item.key.as_str())
            .collect();
        let medication_keys: Vec<&str> = loaded
            .medications
            .iter()
            .map(|medication| medication.key.as_str())
            .collect();
        let symptoms_before = match previous.as_ref().and_then(|entry| entry.check_in.as_ref()) {
            Some(CheckIn::Symptoms(keys)) => keys.clone(),
            _ => Vec::new(),
        };
        let (ticked_symptoms, kept_symptoms) = split_keys(&symptoms_before, &symptom_keys);
        let (ticked_exposures, kept_exposures) = split_keys(
            previous
                .as_ref()
                .and_then(|entry| entry.had.as_deref())
                .unwrap_or_default(),
            &exposure_keys,
        );
        let (ticked_medications, kept_medications) = split_keys(
            previous
                .as_ref()
                .and_then(|entry| entry.took.as_deref())
                .unwrap_or_default(),
            &medication_keys,
        );
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let mut this = Self {
            focus_handle,
            note,
            fs,
            vault,
            project,
            day,
            today,
            step: Step::Symptoms,
            selected: 0,
            symptoms: loaded.symptoms,
            exposures: loaded.exposures,
            medications: loaded.medications,
            ticked_symptoms,
            ticked_exposures,
            ticked_medications,
            kept_symptoms,
            kept_exposures,
            kept_medications,
            error: None,
            saving: None,
        };
        if opening == Opening::NothingUnusual {
            this.answer_nothing_unusual();
        }
        this
    }

    /// The day the sheet writes to.
    pub fn day(&self) -> NaiveDate {
        self.day
    }

    fn row_count(&self) -> usize {
        match self.step {
            Step::Symptoms => self.symptoms.len(),
            Step::HadAndTook => self.exposures.len() + self.medications.len(),
        }
    }

    fn answer_nothing_unusual(&mut self) {
        self.ticked_symptoms.clear();
        self.kept_symptoms.clear();
        self.step = Step::HadAndTook;
        self.selected = 0;
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected + 1 < self.row_count() {
            self.selected += 1;
            cx.notify();
        }
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = self.selected.saturating_sub(1);
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = 0;
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = self.row_count().saturating_sub(1);
        cx.notify();
    }

    fn toggle(&mut self, _: &ToggleHealthCheckInItem, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_row(self.selected);
        cx.notify();
    }

    fn toggle_row(&mut self, row: usize) {
        let (set, key) = match self.step {
            Step::Symptoms => (
                &mut self.ticked_symptoms,
                self.symptoms.get(row).map(|item| item.key.clone()),
            ),
            Step::HadAndTook if row < self.exposures.len() => (
                &mut self.ticked_exposures,
                self.exposures.get(row).map(|item| item.key.clone()),
            ),
            Step::HadAndTook => (
                &mut self.ticked_medications,
                self.medications
                    .get(row - self.exposures.len())
                    .map(|medication| medication.key.clone()),
            ),
        };
        if let Some(key) = key
            && !set.remove(&key)
        {
            set.insert(key);
        }
    }

    fn nothing_unusual(
        &mut self,
        _: &HealthCheckInNothingUnusual,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.step == Step::Symptoms {
            self.answer_nothing_unusual();
            cx.notify();
        }
    }

    fn back(&mut self, _: &HealthCheckInBack, window: &mut Window, cx: &mut Context<Self>) {
        if self.note.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus_handle, cx);
        } else if self.step == Step::HadAndTook {
            self.step = Step::Symptoms;
            self.selected = 0;
        }
        cx.notify();
    }

    fn focus_note(
        &mut self,
        _: &FocusHealthCheckInNote,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.note.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus_handle, cx);
        } else {
            window.focus(&self.note.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Symptoms => {
                self.step = Step::HadAndTook;
                self.selected = 0;
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            Step::HadAndTook => self.save(cx),
        }
    }

    /// The section this sheet writes, answered at `answered`.
    fn entry(&self, answered: chrono::NaiveDateTime, cx: &App) -> HealthEntry {
        let ordered = |items: &mut dyn Iterator<Item = &String>,
                       ticked: &BTreeSet<String>,
                       kept: &[String]|
         -> Vec<String> {
            items
                .filter(|key| ticked.contains(*key))
                .cloned()
                .chain(kept.iter().cloned())
                .collect()
        };
        let symptoms = ordered(
            &mut self.symptoms.iter().map(|item| &item.key),
            &self.ticked_symptoms,
            &self.kept_symptoms,
        );
        let had = ordered(
            &mut self.exposures.iter().map(|item| &item.key),
            &self.ticked_exposures,
            &self.kept_exposures,
        );
        let took = ordered(
            &mut self.medications.iter().map(|medication| &medication.key),
            &self.ticked_medications,
            &self.kept_medications,
        );
        let offered_medication = !self.medications.is_empty() || !self.kept_medications.is_empty();
        let note = self.note.read(cx).text(cx).trim().to_string();
        HealthEntry {
            check_in: Some(if symptoms.is_empty() {
                CheckIn::NothingUnusual
            } else {
                CheckIn::Symptoms(symptoms)
            }),
            had: Some(had),
            took: offered_medication.then_some(took),
            note: (!note.is_empty()).then_some(note),
            answered: Some(answered),
            // Taken from the note at save time (`write_section`).
            other: Vec::new(),
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            return;
        }
        let clock = ReminderClock::global(cx);
        let now = clock.now();
        let entry = self.entry(now, cx);
        let fs = self.fs.clone();
        let vault = self.vault.clone();
        let projects: Vec<Entity<Project>> = self.project.upgrade().into_iter().collect();
        let day = self.day;
        self.error = None;
        cx.notify();
        self.saving = Some(cx.spawn(async move |this, cx| {
            let written = write_section(&fs, &projects, &vault, day, now.time(), entry, cx).await;
            this.update(cx, |this, cx| {
                this.saving = None;
                match written {
                    Ok((path, outcome)) => {
                        if outcome != EnsureNoteOutcome::AlreadyExisted
                            && let Some(project) = this.project.upgrade()
                        {
                            crate::notes::announce_note(&project, &path, cx);
                        }
                        cx.emit(DismissEvent);
                    }
                    Err(error) => {
                        this.error = Some(format!("Couldn't save the check-in: {error:#}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        }));
    }

    fn key_context(&self, window: &Window, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(KEY_CONTEXT);
        context.add("menu");
        if self.note.focus_handle(cx).is_focused(window) {
            context.add("editing");
        }
        context
    }

    fn render_row(
        &self,
        index: usize,
        label: String,
        ticked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = if ticked {
            ToggleState::Selected
        } else {
            ToggleState::Unselected
        };
        ListItem::new(("health-check-in-row", index))
            .toggle_state(index == self.selected)
            .start_slot(Checkbox::new(("health-check-in-box", index), state))
            .child(Label::new(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = index;
                this.toggle_row(index);
                cx.notify();
            }))
    }
}

/// Creates the day's note from its template when missing, then replaces or
/// adds its `## Health` section, through the note's open buffer when it has
/// one. The section's unknown lines are taken from the note as it is now, so
/// a line written there while the sheet was open is kept.
async fn write_section(
    fs: &Arc<dyn Fs>,
    projects: &[Entity<Project>],
    vault: &Vault,
    day: NaiveDate,
    time: chrono::NaiveTime,
    mut entry: HealthEntry,
    cx: &mut gpui::AsyncApp,
) -> Result<(std::path::PathBuf, EnsureNoteOutcome)> {
    let (path, outcome) = crate::notes::ensure_note(fs, vault, NoteKind::Daily, day, time).await?;
    let mut refused = None;
    crate::reminder_service::write_text(
        fs,
        projects,
        &path,
        &[],
        |text| {
            let text = text.unwrap_or_default();
            entry.other = parse_health_section(text)
                .map(|current| current.other)
                .unwrap_or_default();
            match place_health_section(Some(text), None, health_section_lines(&entry)) {
                Ok(updated) => (updated != text).then_some(updated),
                Err(error) => {
                    refused = Some(error);
                    None
                }
            }
        },
        cx,
    )
    .await?;
    if let Some(error) = refused {
        return Err(error.into());
    }
    Ok((path, outcome))
}

/// Opens the energy picker. Shows why when the Health Routine is off.
fn open_energy_picker(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(vault) = workspace_vault(workspace, cx).filter(health_enabled) else {
        workspace.show_error(ENERGY_DISABLED.to_string(), cx);
        return;
    };
    let project = workspace.project().downgrade();
    workspace.toggle_modal(window, cx, |window, cx| {
        EnergyPicker::new(project, vault, window, cx)
    });
}

/// Writes an energy reading from the workspace, showing a refusal or a
/// failed write as an error.
pub(crate) fn log_energy_in_workspace(
    workspace: &mut Workspace,
    level: u8,
    cx: &mut Context<Workspace>,
) {
    let Some(vault) = workspace_vault(workspace, cx).filter(health_enabled) else {
        workspace.show_error(ENERGY_DISABLED.to_string(), cx);
        return;
    };
    let written = log_energy(workspace.project().clone(), vault, level, cx);
    cx.spawn(async move |workspace, cx| {
        if let Err(error) = written.await {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_error(format!("Couldn't log your energy: {error:#}"), cx);
                })
                .log_err();
        }
    })
    .detach();
}

/// Appends an energy reading at `level`, stamped with the current minute, to
/// this month's health log, then lets the prompts look again so an answered
/// one goes away.
pub fn log_energy(
    project: Entity<Project>,
    vault: Vault,
    level: u8,
    cx: &mut App,
) -> Task<Result<()>> {
    let now = ReminderClock::global(cx).now();
    let fs = project.read(cx).fs().clone();
    cx.spawn(async move |cx| {
        write_energy(&fs, &[project], &vault, level, now, cx).await?;
        cx.update(crate::health_prompt::energy_logged);
        Ok(())
    })
}

/// Appends the reading's line to `health/log/YYYY-MM.md`, through the open
/// buffer when the log is open, creating the file from its seed.
async fn write_energy(
    fs: &Arc<dyn Fs>,
    projects: &[Entity<Project>],
    vault: &Vault,
    level: u8,
    now: chrono::NaiveDateTime,
    cx: &mut gpui::AsyncApp,
) -> Result<()> {
    anyhow::ensure!(
        (ENERGY_MIN..=ENERGY_MAX).contains(&level),
        "energy is a level from {ENERGY_MIN} to {ENERGY_MAX}, not {level}"
    );
    let relative = health_log_path(now.date());
    let seed = health_log_seed(&relative);
    let write = Write::new(
        "",
        relative.clone(),
        Operation::Append {
            heading: None,
            lines: vec![energy_log_line(now, level)],
            placement: Placement::End,
            blank_line_before: false,
            create_from_template: true,
            after: None,
        },
    );
    crate::reminder_service::write_text(
        fs,
        projects,
        &vault.root.join(&relative),
        &[],
        |text| {
            let applied = apply(text, &write, seed.as_deref());
            (applied.outcome != Outcome::Noop).then_some(applied.text)
        },
        cx,
    )
    .await?;
    Ok(())
}

/// The modal behind `thock::LogEnergy`: five rows, 1 at the top.
pub struct EnergyPicker {
    focus_handle: FocusHandle,
    project: WeakEntity<Project>,
    vault: Vault,
    /// The selected row; row 0 is level 1.
    selected: usize,
    error: Option<SharedString>,
    saving: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for EnergyPicker {}
impl ModalView for EnergyPicker {}

impl Focusable for EnergyPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

const ENERGY_ROWS: usize = (ENERGY_MAX - ENERGY_MIN + 1) as usize;

impl EnergyPicker {
    fn new(
        project: WeakEntity<Project>,
        vault: Vault,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self {
            focus_handle,
            project,
            vault,
            selected: ENERGY_ROWS / 2,
            error: None,
            saving: None,
        }
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = (self.selected + 1).min(ENERGY_ROWS - 1);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = self.selected.saturating_sub(1);
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = 0;
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = ENERGY_ROWS - 1;
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.write(ENERGY_MIN + self.selected as u8, cx);
    }

    fn log_level(&mut self, action: &LogEnergyLevel, _: &mut Window, cx: &mut Context<Self>) {
        self.write(action.level, cx);
    }

    /// Writes the reading; closes on success and keeps a failure on screen.
    fn write(&mut self, level: u8, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            return;
        }
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let written = log_energy(project, self.vault.clone(), level, cx);
        self.error = None;
        cx.notify();
        self.saving = Some(cx.spawn(async move |this, cx| {
            let written = written.await;
            this.update(cx, |this, cx| {
                this.saving = None;
                match written {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => {
                        this.error = Some(format!("Couldn't log your energy: {error:#}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        }));
    }
}

impl Render for EnergyPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut context = KeyContext::new_with_defaults();
        context.add(ENERGY_KEY_CONTEXT);
        context.add("menu");
        let rows = (0..ENERGY_ROWS).map(|row| {
            let level = ENERGY_MIN + row as u8;
            let label = match level {
                ENERGY_MIN => format!("{level} · drained"),
                ENERGY_MAX => format!("{level} · full"),
                _ => level.to_string(),
            };
            ListItem::new(("energy-picker-row", row))
                .toggle_state(row == self.selected)
                .child(Label::new(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = row;
                    this.write(level, cx);
                }))
        });
        v_flex()
            .key_context(context)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::log_level))
            .elevation_2(cx)
            .w(rems(20.))
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .child(Headline::new("How's your energy?").size(HeadlineSize::XSmall)),
            )
            .child(v_flex().px_1().pb_1().children(rows))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_3()
                        .py_1()
                        .child(Label::new(error).size(LabelSize::Small).color(Color::Error)),
                )
            })
            .child(
                div().px_3().py_1().child(
                    Label::new("1–5 answers · enter picks · esc cancels")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
    }
}

impl Render for HealthCheckInSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let when = if self.day == self.today {
            "today".to_string()
        } else if self.day + Days::days(1) == self.today {
            "yesterday".to_string()
        } else {
            self.day.format("on %A, %b %-d").to_string()
        };
        let (title, step) = match self.step {
            Step::Symptoms => (format!("Anything unusual {when}?"), "1 of 2"),
            Step::HadAndTook => ("What did you have and take?".to_string(), "2 of 2"),
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        match self.step {
            Step::Symptoms => {
                for (index, item) in self.symptoms.iter().enumerate() {
                    let ticked = self.ticked_symptoms.contains(&item.key);
                    rows.push(
                        self.render_row(index, item.label.clone(), ticked, cx)
                            .into_any_element(),
                    );
                }
            }
            Step::HadAndTook => {
                for (index, item) in self.exposures.iter().enumerate() {
                    let ticked = self.ticked_exposures.contains(&item.key);
                    rows.push(
                        self.render_row(index, item.label.clone(), ticked, cx)
                            .into_any_element(),
                    );
                }
                let offset = self.exposures.len();
                for (index, medication) in self.medications.iter().enumerate() {
                    let ticked = self.ticked_medications.contains(&medication.key);
                    rows.push(
                        self.render_row(
                            offset + index,
                            format!("{} taken", medication.name),
                            ticked,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
            }
        }
        let empty = match self.step {
            Step::Symptoms => "No symptoms listed in health/check-in.md.",
            Step::HadAndTook => "Nothing to tick: health/check-in.md lists no exposures.",
        };
        let hint = match self.step {
            Step::Symptoms => {
                "space ticks · enter next · n nothing unusual · tab note · esc cancel"
            }
            Step::HadAndTook => {
                "space ticks · enter saves · tab note · shift-tab back · esc cancel"
            }
        };
        v_flex()
            .key_context(self.key_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::toggle))
            .on_action(cx.listener(Self::nothing_unusual))
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::focus_note))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .w(rems(30.))
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .justify_between()
                    .child(Headline::new(title).size(HeadlineSize::XSmall))
                    .child(Label::new(step).size(LabelSize::Small).color(Color::Muted)),
            )
            .child(
                v_flex()
                    .px_1()
                    .pb_1()
                    .when(rows.is_empty(), |this| {
                        this.child(
                            div().px_2().py_1().child(
                                Label::new(empty).size(LabelSize::Small).color(Color::Muted),
                            ),
                        )
                    })
                    .children(rows),
            )
            .child(
                div()
                    .py_2()
                    .px_3()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(self.note.clone()),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_3()
                        .py_1()
                        .child(Label::new(error).size(LabelSize::Small).color(Color::Error)),
                )
            })
            .child(
                div()
                    .px_3()
                    .py_1()
                    .child(Label::new(hint).size(LabelSize::XSmall).color(Color::Muted)),
            )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
    use std::path::PathBuf;
    use workspace::MultiWorkspace;

    pub(crate) const CONFIG: &str =
        "schema = 1\n\n[[routines.installed]]\nid = \"health\"\nenabled = true\nversion = 1\n";

    pub(crate) const CHECK_IN: &str = "# Check-in\n\nBedtime: 21:30\n\n## Symptoms\n\n- Headache\n- Slowness\n- Brain fog\n\n## Exposures\n\n- Alcohol\n- Late meal\n";

    pub(crate) const MEDICATIONS: &str = "# Medications\n\n## Vitamin D3\n\n- Schedule: daily\n\n## Old pill\n\n- Until: 2026-01-01\n";

    fn keymap_bindings(content: &str, cx: &App) -> Vec<gpui::KeyBinding> {
        match KeymapFile::load(content, cx) {
            KeymapFileLoadResult::Success { key_bindings }
            | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
            KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
        }
    }

    pub(crate) fn init_test(cx: &mut TestAppContext, vim: bool, now: &str) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
            cx.bind_keys(keymap_bindings(
                include_str!("../../../assets/keymaps/default-linux.json"),
                cx,
            ));
            if vim {
                cx.bind_keys(keymap_bindings(
                    include_str!("../../../assets/keymaps/vim.json"),
                    cx,
                ));
            }
            init(cx);
            crate::reminders::TestClock::install(
                chrono::NaiveDateTime::parse_from_str(now, "%Y-%m-%d %H:%M").unwrap(),
                cx,
            );
        });
    }

    pub(crate) struct Setup {
        pub fs: Arc<FakeFs>,
        pub root: PathBuf,
        pub workspace: Entity<Workspace>,
        pub cx: VisualTestContext,
        _vault_dir: tempfile::TempDir,
    }

    /// A vault on a real folder (for its config) and a fake file system
    /// (for its notes) holding `tree`, open in a workspace.
    pub(crate) async fn setup(
        cx: &mut TestAppContext,
        config: &str,
        tree: serde_json::Value,
    ) -> Setup {
        let vault_dir = tempfile::tempdir().unwrap();
        let root = vault_dir.path().to_path_buf();
        std::fs::create_dir_all(root.join(".thock")).unwrap();
        std::fs::write(root.join(".thock/config.toml"), config).unwrap();
        let fs = FakeFs::new(cx.executor());
        let mut tree = tree;
        tree[".thock"] = json!({ "config.toml": config });
        fs.insert_tree(&root, tree).await;
        let project = Project::test(fs.clone(), [root.as_path()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let mut cx = cx.clone();
        let workspace = multi_workspace.read_with(&cx, |multi, _| multi.workspace().clone());
        workspace.update_in(&mut cx, |workspace, window, cx| {
            gpui::Focusable::focus_handle(workspace, cx).focus(window, cx);
        });
        cx.run_until_parked();
        Setup {
            fs,
            root,
            workspace,
            cx,
            _vault_dir: vault_dir,
        }
    }

    fn tree() -> serde_json::Value {
        json!({
            "health": { "check-in.md": CHECK_IN, "medications.md": MEDICATIONS },
            "daily": {},
            "templates": { "daily.md": "# {{date:YYYY-MM-DD}}\n\n## Journal\n\n# Daily Closure\n" },
        })
    }

    pub(crate) fn sheet(setup: &mut Setup) -> Option<Entity<HealthCheckInSheet>> {
        setup
            .workspace
            .read_with(&setup.cx, |workspace, cx| workspace.active_modal(cx))
    }

    async fn note(setup: &Setup, day: &str) -> Option<String> {
        setup
            .fs
            .load(&setup.root.join(format!("daily/{day}.md")))
            .await
            .ok()
    }

    fn open(setup: &mut Setup) {
        setup.cx.dispatch_action(HealthCheckIn);
        setup.cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_keyboard_answers_both_steps(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open(&mut setup);
        assert!(sheet(&mut setup).is_some(), "the sheet opens");
        // Headache, then brain fog (after moving past slowness).
        setup.cx.simulate_keystrokes("space down down space enter");
        // Alcohol, skip late meal, Vitamin D3 taken; the expired pill isn't offered.
        setup.cx.simulate_keystrokes("space down down space");
        setup.cx.simulate_keystrokes("tab");
        setup.cx.simulate_input("woke at 4");
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        assert!(sheet(&mut setup).is_none(), "saving closes the sheet");
        assert_eq!(
            note(&setup, "2026-12-11").await.as_deref(),
            Some(
                "# 2026-12-11\n\n## Journal\n\n## Health\n\n- Check-in: headache, brain-fog\n- Had: alcohol\n- Took: vitamin-d3\n- Note: woke at 4\n- Answered: 2026-12-11 21:42\n\n# Daily Closure\n"
            )
        );
    }

    #[gpui::test]
    async fn n_answers_nothing_unusual_and_vim_keys_move(cx: &mut TestAppContext) {
        init_test(cx, true, "2026-12-12 01:30");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open(&mut setup);
        // Before 04:00 the check-in is for the evening before.
        let day = sheet(&mut setup)
            .unwrap()
            .read_with(&setup.cx, |sheet, _| sheet.day());
        assert_eq!(day.to_string(), "2026-12-11");
        setup.cx.simulate_keystrokes("j space n");
        // On step 2: last row (Vitamin D3), first row (alcohol), down to late meal.
        setup.cx.simulate_keystrokes("shift-g space g g j space k");
        let selected = sheet(&mut setup)
            .unwrap()
            .read_with(&setup.cx, |sheet, _| sheet.selected);
        assert_eq!(selected, 0);
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        assert_eq!(
            note(&setup, "2026-12-11").await.as_deref(),
            Some(
                "# 2026-12-11\n\n## Journal\n\n## Health\n\n- Check-in: nothing unusual\n- Had: late-meal\n- Took: vitamin-d3\n- Answered: 2026-12-12 01:30\n\n# Daily Closure\n"
            )
        );
    }

    #[gpui::test]
    async fn vim_keys_type_into_the_note(cx: &mut TestAppContext) {
        init_test(cx, true, "2026-12-11 21:42");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open(&mut setup);
        setup.cx.simulate_keystrokes("enter tab");
        setup.cx.simulate_input("jk gg n");
        // Back to the list: j moves again.
        setup.cx.simulate_keystrokes("shift-tab j");
        let selected = sheet(&mut setup)
            .unwrap()
            .read_with(&setup.cx, |sheet, _| sheet.selected);
        assert_eq!(selected, 1);
        // Shift-tab on the list goes back a step; enter moves on again.
        setup.cx.simulate_keystrokes("shift-tab");
        assert_eq!(
            sheet(&mut setup)
                .unwrap()
                .read_with(&setup.cx, |sheet, _| sheet.step),
            Step::Symptoms
        );
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        let text = note(&setup, "2026-12-11").await.unwrap();
        assert!(text.contains("- Note: jk gg n\n"), "{text}");
        assert!(
            text.contains("- Check-in: nothing unusual\n- Had: nothing\n- Took: nothing\n"),
            "{text}"
        );
    }

    #[gpui::test]
    async fn escape_cancels_without_writing(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open(&mut setup);
        setup.cx.simulate_keystrokes("space enter escape");
        assert!(sheet(&mut setup).is_none());
        assert_eq!(note(&setup, "2026-12-11").await, None);
        // From the note editor too.
        open(&mut setup);
        setup.cx.simulate_keystrokes("tab");
        setup.cx.simulate_input("x");
        setup.cx.simulate_keystrokes("escape");
        assert!(sheet(&mut setup).is_none());
        assert_eq!(note(&setup, "2026-12-11").await, None);
    }

    #[gpui::test]
    async fn an_earlier_answer_is_pre_filled_and_replaced(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 22:30");
        let mut tree = tree();
        tree["daily"]["2026-12-11.md"] = json!(
            "# 2026-12-11\n\n## Health\n\n- Check-in: headache, old-symptom\n- Had: alcohol\n- Took: nothing\n- Note: first try\n- Answered: 2026-12-11 21:42\n- Asked: slow today\n\n## Journal\n\n- x\n"
        );
        let mut setup = setup(cx, CONFIG, tree).await;
        open(&mut setup);
        // Untick headache; keep alcohol; tick Vitamin D3.
        setup
            .cx
            .simulate_keystrokes("space enter down down space enter");
        setup.cx.run_until_parked();
        assert_eq!(
            note(&setup, "2026-12-11").await.as_deref(),
            Some(
                "# 2026-12-11\n\n## Health\n\n- Check-in: old-symptom\n- Had: alcohol\n- Took: vitamin-d3\n- Note: first try\n- Answered: 2026-12-11 22:30\n\n- Asked: slow today\n\n## Journal\n\n- x\n"
            )
        );
    }

    #[gpui::test]
    async fn a_line_written_while_the_sheet_is_open_is_kept(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 22:30");
        let mut tree = tree();
        tree["daily"]["2026-12-11.md"] =
            json!("# 2026-12-11\n\n## Health\n\n- Check-in: headache\n");
        let mut setup = setup(cx, CONFIG, tree).await;
        open(&mut setup);
        setup
            .fs
            .atomic_write(
                setup.root.join("daily/2026-12-11.md"),
                "# 2026-12-11\n\n## Health\n\n- Check-in: headache\n- Asked: written meanwhile\n"
                    .to_string(),
            )
            .await
            .unwrap();
        setup.cx.run_until_parked();
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        let text = note(&setup, "2026-12-11").await.unwrap();
        assert!(
            text.ends_with("- Answered: 2026-12-11 22:30\n\n- Asked: written meanwhile\n"),
            "{text}"
        );
    }

    #[gpui::test]
    async fn an_open_note_with_unsaved_edits_is_edited_in_place(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 22:30");
        let mut tree = tree();
        tree["daily"]["2026-12-11.md"] = json!("# 2026-12-11\n\n## Journal\n\n# Daily Closure\n");
        let mut setup = setup(cx, CONFIG, tree).await;
        let path = setup.root.join("daily/2026-12-11.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        editor.update_in(&mut setup.cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([text::Point::new(3, 0)..text::Point::new(3, 0)])
            });
            editor.insert("- unsaved line\n", window, cx);
        });
        open(&mut setup);
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        assert!(sheet(&mut setup).is_none(), "saved");
        let text = editor.read_with(&setup.cx, |editor, cx| editor.text(cx));
        assert_eq!(
            text,
            "# 2026-12-11\n\n## Journal\n- unsaved line\n\n## Health\n\n- Check-in: nothing unusual\n- Had: nothing\n- Took: nothing\n- Answered: 2026-12-11 22:30\n\n# Daily Closure\n"
        );
        let dirty = editor.read_with(&setup.cx, |editor, cx| {
            editor.buffer().read(cx).is_dirty(cx)
        });
        assert!(dirty, "the person's unsaved edit stays theirs to save");
    }

    #[gpui::test]
    async fn yesterday_and_missing_files(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 09:00");
        let mut setup = setup(cx, CONFIG, json!({ "daily": {} })).await;
        setup.cx.dispatch_action(HealthCheckInYesterday);
        setup.cx.run_until_parked();
        // No lists and no template: the first question and the note still work.
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        assert_eq!(
            note(&setup, "2026-12-10").await.as_deref(),
            Some(
                "## Health\n\n- Check-in: nothing unusual\n- Had: nothing\n- Answered: 2026-12-11 09:00\n"
            )
        );
    }

    #[gpui::test]
    async fn a_failed_write_stays_in_the_sheet(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut tree = tree();
        tree["daily"]["2026-12-11.md"] = json!("# 2026-12-11\n");
        let mut setup = setup(cx, CONFIG, tree).await;
        open(&mut setup);
        setup
            .fs
            .remove_file(&setup.root.join("daily/2026-12-11.md"), Default::default())
            .await
            .unwrap();
        setup
            .fs
            .create_dir(&setup.root.join("daily/2026-12-11.md"))
            .await
            .unwrap();
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        let sheet = sheet(&mut setup).expect("the sheet stays open");
        let error = sheet.read_with(&setup.cx, |sheet, _| sheet.error.clone());
        assert!(
            error.is_some_and(|error| error.starts_with("Couldn't save the check-in")),
            "the failure is shown"
        );
    }

    fn toggled(note: &str, row: usize) -> Option<String> {
        let edit = toggle_health_tag(note, row)?;
        let mut lines: Vec<String> = note.split('\n').map(str::to_string).collect();
        lines[row].replace_range(edit.range, &edit.text);
        Some(lines.join("\n"))
    }

    #[test]
    fn the_health_tag_is_appended_or_removed() {
        assert_eq!(
            toggled("- wine at dinner", 0).as_deref(),
            Some("- wine at dinner #health")
        );
        assert_eq!(
            toggled("- wine at dinner #health", 0).as_deref(),
            Some("- wine at dinner")
        );
        assert_eq!(
            toggled("- wine <!--rem:abc--> ", 0).as_deref(),
            Some("- wine #health <!--rem:abc--> ")
        );
        assert_eq!(
            toggled("- wine #health <!--rem:abc-->", 0).as_deref(),
            Some("- wine <!--rem:abc-->")
        );
        assert_eq!(toggled("a #health b", 0).as_deref(), Some("a b"));
        assert_eq!(toggled("", 0).as_deref(), Some("#health"));
        assert_eq!(toggled("<!--x-->", 0).as_deref(), Some("#health <!--x-->"));
        // A sub-tag isn't the bare tag: the bare one is added beside it.
        assert_eq!(
            toggled("wine #health/alcohol", 0).as_deref(),
            Some("wine #health/alcohol #health")
        );
        // `#health` in code isn't a tag, so the line has none to remove.
        assert_eq!(
            toggled("`#health`", 0).as_deref(),
            Some("`#health` #health")
        );
        // Where a tag can't count, nothing changes.
        assert_eq!(toggled("## Heading", 0), None);
        assert_eq!(toggled("```\nin code\n```", 1), None);
        assert_eq!(toggled("<!--\nhidden\n-->", 1), None);
        assert_eq!(toggled("one line", 3), None);
        // The note's own parse decides: CRLF and a later row.
        assert_eq!(
            toggled("# T\r\n\r\n- slept badly\r\n", 2).as_deref(),
            Some("# T\r\n\r\n- slept badly #health\r\n")
        );
    }

    #[gpui::test]
    async fn the_health_tag_toggles_from_the_keyboard(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(
            cx,
            CONFIG,
            json!({ "daily": { "2026-12-11.md": "# Fri\n\n- Two glasses of wine <!--x-->\n" } }),
        )
        .await;
        let path = setup.root.join("daily/2026-12-11.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        editor.update_in(&mut setup.cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([text::Point::new(2, 3)..text::Point::new(2, 3)])
            });
        });
        setup.cx.simulate_keystrokes("ctrl-alt-shift-t");
        let text = editor.read_with(&setup.cx, |editor, cx| editor.text(cx));
        assert_eq!(text, "# Fri\n\n- Two glasses of wine #health <!--x-->\n");
        setup.cx.simulate_keystrokes("ctrl-alt-shift-t");
        let text = editor.read_with(&setup.cx, |editor, cx| editor.text(cx));
        assert_eq!(text, "# Fri\n\n- Two glasses of wine <!--x-->\n");
    }

    #[gpui::test]
    async fn opening_the_check_in_again_keeps_the_open_sheet(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open(&mut setup);
        setup.cx.simulate_keystrokes("space");
        let first = sheet(&mut setup).unwrap();
        open(&mut setup);
        let second = sheet(&mut setup).expect("still open");
        assert_eq!(first, second);
        assert!(
            second.read_with(&setup.cx, |sheet, _| sheet
                .ticked_symptoms
                .contains("headache")),
            "the tick survives"
        );
    }

    #[gpui::test]
    async fn another_days_sheet_gives_way(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, CONFIG, tree()).await;
        setup.cx.dispatch_action(HealthCheckInYesterday);
        setup.cx.run_until_parked();
        open(&mut setup);
        let sheet = sheet(&mut setup).expect("today's sheet opens in its place");
        assert_eq!(
            sheet
                .read_with(&setup.cx, |sheet, _| sheet.day())
                .to_string(),
            "2026-12-11"
        );
    }

    #[gpui::test]
    async fn the_sheet_pre_fills_an_answer_not_saved_yet(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut tree = tree();
        tree["daily"]["2026-12-11.md"] = json!("# 2026-12-11\n");
        let mut setup = setup(cx, CONFIG, tree).await;
        let path = setup.root.join("daily/2026-12-11.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        editor.update_in(&mut setup.cx, |editor, window, cx| {
            editor.set_text(
                "# 2026-12-11\n\n## Health\n\n- Check-in: headache\n",
                window,
                cx,
            );
        });
        open(&mut setup);
        let sheet = sheet(&mut setup).expect("the sheet opens");
        assert!(sheet.read_with(&setup.cx, |sheet, _| {
            sheet.ticked_symptoms.contains("headache")
        }));
    }

    #[gpui::test]
    async fn the_health_tag_works_in_a_note_opened_before_enabling(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, "schema = 1\n", json!({ "notes": { "a.md": "wine\n" } })).await;
        let path = setup.root.join("notes/a.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        std::fs::write(setup.root.join(".thock/config.toml"), CONFIG).unwrap();
        setup.cx.simulate_keystrokes("ctrl-alt-shift-t");
        let text = editor.read_with(&setup.cx, |editor, cx| editor.text(cx));
        assert_eq!(text, "wine #health\n");
    }

    #[gpui::test]
    async fn the_health_tag_needs_the_routine(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, "schema = 1\n", json!({ "notes": { "a.md": "wine\n" } })).await;
        let path = setup.root.join("notes/a.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        setup.cx.simulate_keystrokes("ctrl-alt-shift-t");
        let text = editor.read_with(&setup.cx, |editor, cx| editor.text(cx));
        assert_eq!(text, "wine\n");
        setup.workspace.read_with(&setup.cx, |workspace, _| {
            assert_eq!(workspace.notification_ids().len(), 1, "it says why");
        });
    }

    const LOG: &str = "health/log/2026-12.md";

    async fn log(setup: &Setup) -> Option<String> {
        setup.fs.load(&setup.root.join(LOG)).await.ok()
    }

    fn energy_picker(setup: &mut Setup) -> Option<Entity<EnergyPicker>> {
        setup
            .workspace
            .read_with(&setup.cx, |workspace, cx| workspace.active_modal(cx))
    }

    fn open_energy_picker(setup: &mut Setup) {
        setup.cx.dispatch_action(LogEnergy);
        setup.cx.run_until_parked();
        assert!(energy_picker(setup).is_some(), "the picker opens");
    }

    #[gpui::test]
    async fn log_energy_level_creates_the_log_then_appends(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let mut setup = setup(cx, CONFIG, tree()).await;
        setup.cx.dispatch_action(LogEnergyLevel { level: 3 });
        setup.cx.run_until_parked();
        assert_eq!(
            log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:04 3\n")
        );
        cx.update(|cx| {
            crate::reminders::TestClock::install(
                chrono::NaiveDateTime::parse_from_str("2026-12-20 14:10", "%Y-%m-%d %H:%M")
                    .unwrap(),
                cx,
            );
        });
        // The chord answers too.
        setup.cx.simulate_keystrokes("ctrl-alt-shift-5");
        setup.cx.run_until_parked();
        assert_eq!(
            log(&setup).await.as_deref(),
            Some(
                "# Health log 2026-12\n- 2026-12-20 energy 10:04 3\n- 2026-12-20 energy 14:10 5\n"
            )
        );
    }

    #[gpui::test]
    async fn log_energy_appends_to_an_existing_log(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let mut tree = tree();
        tree["health"]["log"] = json!({
            "2026-12.md": "# Health log 2026-12\n- 2026-12-19 vitals rhr 52 <!--hk:vitals:2026-12-19-->\n"
        });
        let mut setup = setup(cx, CONFIG, tree).await;
        setup.cx.dispatch_action(LogEnergyLevel { level: 2 });
        setup.cx.run_until_parked();
        assert_eq!(
            log(&setup).await.as_deref(),
            Some(
                "# Health log 2026-12\n- 2026-12-19 vitals rhr 52 <!--hk:vitals:2026-12-19-->\n- 2026-12-20 energy 10:04 2\n"
            )
        );
    }

    #[gpui::test]
    async fn log_energy_is_refused_with_the_routine_off(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let config = CONFIG.replace("enabled = true", "enabled = false");
        let mut setup = setup(cx, &config, tree()).await;
        setup.cx.dispatch_action(LogEnergyLevel { level: 3 });
        setup.cx.dispatch_action(LogEnergy);
        setup.cx.run_until_parked();
        assert_eq!(log(&setup).await, None);
        assert!(energy_picker(&mut setup).is_none());
        let errors = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.notification_ids().len());
        assert!(errors >= 1, "the refusal is shown");
    }

    #[gpui::test]
    async fn a_failed_energy_write_is_shown(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let mut tree = tree();
        tree["health"]["log"] = json!({ "2026-12.md": {} });
        let mut setup = setup(cx, CONFIG, tree).await;
        // From the action: a workspace error.
        setup.cx.dispatch_action(LogEnergyLevel { level: 3 });
        setup.cx.run_until_parked();
        let errors = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(errors, 1, "the failure is shown");
        // From the picker: it stays open with the failure.
        open_energy_picker(&mut setup);
        setup.cx.simulate_keystrokes("4");
        setup.cx.run_until_parked();
        let picker = energy_picker(&mut setup).expect("the picker stays open");
        let error = picker.read_with(&setup.cx, |picker, _| picker.error.clone());
        assert!(
            error.is_some_and(|error| error.starts_with("Couldn't log your energy")),
            "the failure is shown"
        );
    }

    #[gpui::test]
    async fn a_digit_answers_the_picker(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open_energy_picker(&mut setup);
        setup.cx.simulate_keystrokes("4");
        setup.cx.run_until_parked();
        assert!(energy_picker(&mut setup).is_none(), "answering closes it");
        assert_eq!(
            log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:04 4\n")
        );
    }

    #[gpui::test]
    async fn arrows_move_and_enter_picks(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-20 10:04");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open_energy_picker(&mut setup);
        // From the middle row (3): down twice is 5, past the end stays there.
        setup.cx.simulate_keystrokes("down down down up");
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        assert_eq!(
            log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:04 4\n")
        );
        open_energy_picker(&mut setup);
        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        assert!(energy_picker(&mut setup).is_none(), "escape cancels");
        assert_eq!(
            log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:04 4\n"),
            "cancelling writes nothing"
        );
    }

    #[gpui::test]
    async fn vim_motions_move_the_picker(cx: &mut TestAppContext) {
        init_test(cx, true, "2026-12-20 10:04");
        let mut setup = setup(cx, CONFIG, tree()).await;
        open_energy_picker(&mut setup);
        let selected = |setup: &mut Setup| {
            energy_picker(setup)
                .unwrap()
                .read_with(&setup.cx, |picker, _| picker.selected)
        };
        setup.cx.simulate_keystrokes("j");
        assert_eq!(selected(&mut setup), 3);
        setup.cx.simulate_keystrokes("k k");
        assert_eq!(selected(&mut setup), 1);
        setup.cx.simulate_keystrokes("shift-g");
        assert_eq!(selected(&mut setup), 4);
        setup.cx.simulate_keystrokes("g g");
        assert_eq!(selected(&mut setup), 0);
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        assert_eq!(
            log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:04 1\n")
        );
    }

    #[gpui::test]
    async fn the_routine_must_be_enabled(cx: &mut TestAppContext) {
        init_test(cx, false, "2026-12-11 21:42");
        let mut setup = setup(cx, "schema = 1\n", tree()).await;
        open(&mut setup);
        assert!(sheet(&mut setup).is_none());
        setup.workspace.read_with(&setup.cx, |workspace, _| {
            assert_eq!(workspace.notification_ids().len(), 1);
        });
    }
}
