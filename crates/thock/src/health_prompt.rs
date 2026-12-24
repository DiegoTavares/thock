//! The bedtime prompt and the missed-day offer (spec
//! `thock/specs/v59-health-routine.md` §8.4). One per vault, on the reminder
//! notifier's 60-second clock: at bedtime, when today has no check-in, it asks
//! *How was today?* once; the next day, when yesterday went unanswered, it
//! offers *Check in for yesterday?* once. Through an OS notification where
//! Thock has them, otherwise a notification in the active window that never
//! takes focus. What was asked is kept in the key-value store, never in the
//! vault.
//!
//! On the same clock, the energy prompt (spec
//! `thock/specs/v63-energy-check-in.md` §6.2): when an `Energy:` slot is open
//! and unanswered, *How's your energy?* once per slot, answered with five
//! levels. It has its own notification, so it and the bedtime prompt never
//! replace each other.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::{Duration as Days, Local, NaiveDate, NaiveDateTime, NaiveTime};
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    Action, AnyWindowHandle, App, AppContext as _, Context, DismissEvent, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, Global, Render, SharedString, SystemNotification,
    SystemNotificationAction, SystemNotificationResponse, Task, WeakEntity, Window, actions,
    prelude::*,
};
use serde::{Deserialize, Serialize};
use thock_sync_core::{
    Bedtime, CHECK_IN_PATH, ENERGY_MAX, ENERGY_MIN, bedtime_on, check_in_day, energy_readings,
    health_log_path, open_energy_slot, parse_check_in, parse_health_section,
};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::Workspace;
use workspace::notifications::{Notification, NotificationId, SuppressEvent};

use crate::health_check_in::{
    LogEnergy, LogEnergyLevel, Opening, log_energy_in_workspace, open_check_in_on,
};
use crate::health_timeline::health_enabled;
use crate::notes::NoteKind;
use crate::reminders::ReminderClock;
use crate::routines::HEALTH_ROUTINE_ID;
use crate::tag_service::{self, TagService};
use crate::vault::Vault;

actions!(
    thock,
    [
        /// Answer the health prompt: something was unusual, so open the check-in.
        HealthPromptSomething,
        /// Answer the health prompt with "nothing unusual", then say what you had and took.
        HealthPromptNothingUnusual,
        /// Put the health prompt away; it won't ask again for that day.
        HealthPromptLater,
        /// Put the energy prompt away; it won't ask again until its next time.
        EnergyPromptDismiss,
    ]
);

const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// The missed day is offered at the first check from this hour, or at once
/// when the vault opens.
const MORNING: NaiveTime = NaiveTime::from_hms_opt(6, 0, 0).expect("a valid time");
const TAG_PREFIX: &str = "health:";
const ACTION_NOTHING_UNUSUAL: &str = "nothing-unusual";
const ACTION_SOMETHING: &str = "something";
const ACTION_LATER: &str = "later";
const ENERGY_KIND: &str = "energy";
const ACTION_ENERGY_PREFIX: &str = "energy-";
/// How an energy slot is written in a notification tag; no `:`, which
/// separates the tag's parts.
const SLOT_TAG_FORMAT: &str = "%Y-%m-%dT%H%M";
const ENERGY_TITLE: &str = "How's your energy?";
const ENERGY_BODY: &str = "1 is drained, 5 is full";
/// Days the ledger remembers.
const LEDGER_DAYS: i64 = 14;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let handle = window.window_handle();
        attach_workspace(cx.weak_entity(), &project, handle, cx);
        // A vault folder added to the window later gets its prompt then.
        cx.subscribe(&project, move |_, project, event, cx| {
            if matches!(event, project::Event::WorktreeAdded(_)) {
                attach_workspace(cx.weak_entity(), &project, handle, cx);
            }
        })
        .detach();
        let workspace_id = cx.entity_id();
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalPrompts>()
                .by_workspace
                .remove(&workspace_id);
        })
        .detach();

        workspace.register_action(|workspace, _: &HealthPromptSomething, window, cx| {
            answer_in_workspace(workspace, Opening::Ask, window, cx);
        });
        workspace.register_action(|workspace, _: &HealthPromptNothingUnusual, window, cx| {
            answer_in_workspace(workspace, Opening::NothingUnusual, window, cx);
        });
        workspace.register_action(|workspace, _: &HealthPromptLater, _, cx| {
            if let Some(prompt) = prompt_for_workspace(cx.entity_id(), cx) {
                prompt.update(cx, |prompt, cx| prompt.take_pending(cx));
            }
            workspace.dismiss_notification(&notification_id(), cx);
        });
        workspace.register_action(|_, _: &EnergyPromptDismiss, _, cx| {
            if let Some(prompt) = prompt_for_workspace(cx.entity_id(), cx) {
                prompt.update(cx, |prompt, cx| prompt.clear_energy(cx));
            }
        });
    })
    .detach();
}

/// An energy reading was written: every prompt looks again at once, so one
/// whose slot is now answered goes away.
pub fn energy_logged(cx: &mut App) {
    let prompts: Vec<Entity<HealthPrompt>> = cx
        .try_global::<GlobalPrompts>()
        .map(|global| {
            global
                .by_vault
                .values()
                .filter_map(WeakEntity::upgrade)
                .collect()
        })
        .unwrap_or_default();
    for prompt in prompts {
        prompt.update(cx, |prompt, cx| {
            // A read already in flight may predate the new line.
            prompt.energy_reading = None;
            prompt.check_energy(cx);
        });
    }
}

fn attach_workspace(
    workspace: WeakEntity<Workspace>,
    project: &Entity<project::Project>,
    handle: AnyWindowHandle,
    cx: &mut App,
) {
    let workspace_id = workspace.entity_id();
    if prompt_for_workspace(workspace_id, cx).is_some() {
        return;
    }
    let Some(tags) = tag_service::service_for_project(project, cx) else {
        return;
    };
    let prompt = HealthPrompt::attach(&tags, workspace, handle, cx);
    cx.default_global::<GlobalPrompts>()
        .by_workspace
        .insert(workspace_id, prompt);
}

fn prompt_for_workspace(workspace_id: EntityId, cx: &App) -> Option<Entity<HealthPrompt>> {
    cx.try_global::<GlobalPrompts>()?
        .by_workspace
        .get(&workspace_id)
        .cloned()
}

fn notification_id() -> NotificationId {
    NotificationId::unique::<HealthPromptNotification>()
}

/// One id per slot, so putting one slot's prompt away never takes down the
/// next slot's, shown in the same breath.
fn energy_notification_id(slot: NaiveDateTime) -> NotificationId {
    NotificationId::composite::<EnergyPromptNotification>(SharedString::from(
        slot.format(SLOT_TAG_FORMAT).to_string(),
    ))
}

/// Answers the prompt shown in this workspace, if there is one.
fn answer_in_workspace(
    workspace: &mut Workspace,
    opening: Opening,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(prompt) = prompt_for_workspace(cx.entity_id(), cx) else {
        return;
    };
    let pending = prompt.update(cx, |prompt, cx| prompt.take_pending(cx));
    workspace.dismiss_notification(&notification_id(), cx);
    let Some((ask, vault)) = pending else {
        return;
    };
    open_check_in_on(workspace, vault, ask.day(), opening, window, cx);
}

/// What is being asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// *How was today?*, for the check-in day.
    Bedtime(NaiveDate),
    /// *Check in for yesterday?*
    MissedDay(NaiveDate),
}

impl Ask {
    fn day(self) -> NaiveDate {
        match self {
            Self::Bedtime(day) | Self::MissedDay(day) => day,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Bedtime(_) => "How was today?",
            Self::MissedDay(_) => "Check in for yesterday?",
        }
    }

    fn body(self) -> &'static str {
        match self {
            Self::Bedtime(_) => "Anything unusual, and what you had and took.",
            Self::MissedDay(_) => "Yesterday has no check-in yet.",
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Bedtime(_) => "bedtime",
            Self::MissedDay(_) => "missed",
        }
    }
}

/// Which days were asked about, per vault.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    /// Days the bedtime prompt was shown for.
    #[serde(default)]
    shown: BTreeSet<NaiveDate>,
    /// Missed days that were offered (or turned out answered).
    #[serde(default)]
    offered: BTreeSet<NaiveDate>,
    /// Energy slots the prompt was shown for, by their start.
    #[serde(default)]
    energy: BTreeSet<NaiveDateTime>,
}

impl Ledger {
    fn store_key(vault_root: &Path) -> String {
        format!("thock-health-prompt:{}", vault_root.display())
    }

    fn load(store: &KeyValueStore, key: &str) -> Self {
        store
            .read_kvp(key)
            .context("loading the health prompt ledger")
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).log_err())
            .unwrap_or_default()
    }

    fn record(&mut self, ask: Ask) {
        match ask {
            Ask::Bedtime(day) => self.shown.insert(day),
            Ask::MissedDay(day) => self.offered.insert(day),
        };
        if let Some(oldest) = ask.day().checked_sub_signed(Days::days(LEDGER_DAYS)) {
            self.shown.retain(|day| *day >= oldest);
            self.offered.retain(|day| *day >= oldest);
        }
    }

    fn record_energy(&mut self, slot: NaiveDateTime) {
        self.energy.insert(slot);
        if let Some(oldest) = slot.checked_sub_signed(Days::days(LEDGER_DAYS)) {
            self.energy.retain(|shown| *shown >= oldest);
        }
    }
}

/// Where the energy prompt for a slot is showing.
enum EnergyPlace {
    Os,
    Window {
        workspace: WeakEntity<Workspace>,
        notification: WeakEntity<EnergyPromptNotification>,
    },
}

struct EnergyShown {
    slot: NaiveDateTime,
    place: EnergyPlace,
}

/// An in-window prompt on screen: what it asks, and where.
struct Shown {
    ask: Ask,
    workspace: WeakEntity<Workspace>,
    notification: WeakEntity<HealthPromptNotification>,
}

/// What one check found, after reading only what it needed.
struct Reading {
    /// The day of the prompt on screen now has a check-in.
    pending_answered: bool,
    /// The missed day is unanswered and may be offered.
    missed: bool,
    /// The missed day turned out answered.
    missed_answered: bool,
    /// Bedtime has come and today is unanswered.
    bedtime: bool,
}

#[derive(Default)]
struct GlobalPrompts {
    /// One prompt per canonical vault root, so two windows ask once.
    by_vault: HashMap<PathBuf, WeakEntity<HealthPrompt>>,
    /// The strong handles, one per workspace on the vault.
    by_workspace: HashMap<EntityId, Entity<HealthPrompt>>,
}

impl Global for GlobalPrompts {}

pub struct HealthPrompt {
    root: PathBuf,
    tags: WeakEntity<TagService>,
    fs: Option<Arc<dyn Fs>>,
    workspaces: Vec<(WeakEntity<Workspace>, AnyWindowHandle)>,
    store_key: String,
    ledger: Ledger,
    /// Whether the first check since the vault opened has run.
    checked_once: bool,
    /// The in-window prompt waiting for an answer.
    pending: Option<Shown>,
    /// The energy prompt showing, OS or in-window.
    energy: Option<EnergyShown>,
    energy_reading: Option<Task<()>>,
    /// The last read failure shown, so it is shown once.
    error: Option<String>,
    /// The energy check's own last failure: the bedtime check clears `error`
    /// each time it reads well, which would show this one again every minute.
    energy_error: Option<String>,
    reading: Option<Task<()>>,
    wake: Option<Task<()>>,
}

impl HealthPrompt {
    fn attach(
        tags: &Entity<TagService>,
        workspace: WeakEntity<Workspace>,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Entity<Self> {
        let vault = tags.read(cx).vault().clone();
        let key = std::fs::canonicalize(&vault.root).unwrap_or_else(|_| vault.root.clone());
        let existing = cx
            .default_global::<GlobalPrompts>()
            .by_vault
            .get(&key)
            .and_then(WeakEntity::upgrade);
        if let Some(prompt) = existing {
            prompt.update(cx, |prompt, _| prompt.workspaces.push((workspace, window)));
            return prompt;
        }
        let store_key = Ledger::store_key(&vault.root);
        let ledger = Ledger::load(&KeyValueStore::global(cx), &store_key);
        let fs = tags.read(cx).fs(cx);
        let prompt = cx.new(|cx| {
            let mut prompt = Self {
                root: vault.root.clone(),
                tags: tags.downgrade(),
                fs,
                workspaces: vec![(workspace, window)],
                store_key,
                ledger,
                checked_once: false,
                pending: None,
                energy: None,
                energy_reading: None,
                error: None,
                energy_error: None,
                reading: None,
                wake: None,
            };
            prompt.check(cx);
            prompt
        });
        cx.default_global::<GlobalPrompts>()
            .by_vault
            .insert(key, prompt.downgrade());
        prompt
    }

    fn vault(&self, cx: &App) -> Option<Vault> {
        Some(self.tags.upgrade()?.read(cx).vault().clone())
    }

    /// Takes the in-window prompt's question, with the vault to answer in,
    /// and puts the notification away wherever it shows.
    fn take_pending(&mut self, cx: &mut Context<Self>) -> Option<(Ask, Vault)> {
        let ask = self.clear_pending(cx)?;
        Some((ask, self.vault(cx)?))
    }

    /// Forgets the prompt on screen and dismisses its notification. Deferred,
    /// because the caller may be updating that very workspace.
    fn clear_pending(&mut self, cx: &mut Context<Self>) -> Option<Ask> {
        let shown = self.pending.take()?;
        let workspace = shown.workspace;
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.dismiss_notification(&notification_id(), cx)
                })
                .ok();
        });
        Some(shown.ask)
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        self.wake = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_INTERVAL).await;
            this.update(cx, |this, cx| this.check(cx)).log_err();
        }));
        self.check_energy(cx);
        if self.reading.is_some() {
            return;
        }
        let Some(vault) = self.vault(cx).filter(health_enabled) else {
            self.clear_pending(cx);
            return;
        };
        let now = ReminderClock::global(cx).now();
        let today = check_in_day(now);
        let yesterday = today - Days::days(1);
        // A prompt that went away another way (closed window, Clear All) or
        // whose day passed stops waiting, so it never silences later ones.
        if let Some(shown) = &self.pending {
            let stale = match shown.ask {
                Ask::Bedtime(day) => day != today,
                Ask::MissedDay(day) => day != yesterday,
            };
            if stale || shown.notification.upgrade().is_none() {
                self.clear_pending(cx);
            }
        }
        let pending_day = self.pending.as_ref().map(|shown| shown.ask.day());
        let first = !self.checked_once;
        self.checked_once = true;
        // A morning offer left on screen never holds back the evening's
        // question: at bedtime it gives way to it.
        let waiting_on_bedtime = matches!(
            self.pending.as_ref().map(|shown| shown.ask),
            Some(Ask::Bedtime(_))
        );
        let want_missed = pending_day.is_none()
            && !self.ledger.offered.contains(&yesterday)
            && (first || now.time() >= MORNING)
            && enabled_by(&vault, yesterday);
        let want_bedtime = !waiting_on_bedtime && !self.ledger.shown.contains(&today);
        if !want_missed && !want_bedtime && pending_day.is_none() {
            return;
        }
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let days = [Some(today), Some(yesterday), pending_day];
        let open = self.open_note_texts(&vault, days.iter().flatten().copied(), cx);
        let read = cx.background_spawn(async move {
            let wanted = Wanted {
                missed: want_missed,
                bedtime: want_bedtime,
                pending: pending_day,
            };
            read(&fs, &vault, &open, now, today, wanted).await
        });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let reading = read.await;
            this.update(cx, |this, cx| {
                this.reading = None;
                match reading {
                    Ok(reading) => {
                        this.error = None;
                        this.decide(reading, today, cx);
                    }
                    Err(error) => this.show_error(format!("{error:#}"), cx),
                }
            })
            .log_err();
        }));
    }

    /// The text of each day's note open in an editor, which may hold an
    /// answer not saved yet.
    fn open_note_texts(
        &self,
        vault: &Vault,
        days: impl Iterator<Item = NaiveDate>,
        cx: &App,
    ) -> HashMap<PathBuf, String> {
        self.open_texts(days.map(|day| vault.note_path(NoteKind::Daily, day)), cx)
    }

    /// The text of each file open in an editor, unsaved changes included.
    fn open_texts(
        &self,
        paths: impl Iterator<Item = PathBuf>,
        cx: &App,
    ) -> HashMap<PathBuf, String> {
        // From the tag index, not a workspace: the first check runs while
        // the workspace is still being created.
        let project = self.tags.upgrade().and_then(|tags| tags.read(cx).project());
        let Some(project) = project else {
            return HashMap::new();
        };
        paths
            .filter_map(|path| {
                let text = crate::health_check_in::open_buffer_text(&project, &path, cx)?;
                Some((path, text))
            })
            .collect()
    }

    /// Looks for an open, unanswered energy slot and shows, keeps or puts
    /// away its prompt.
    fn check_energy(&mut self, cx: &mut Context<Self>) {
        if self.energy_reading.is_some() {
            return;
        }
        let Some(vault) = self.vault(cx).filter(health_enabled) else {
            self.clear_energy(cx);
            return;
        };
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let now = ReminderClock::global(cx).now();
        // A slot that runs past midnight is answered in yesterday's month,
        // and so is one just after midnight answered in the half hour before.
        let mut logs = vec![vault.root.join(health_log_path(now.date() - Days::days(1)))];
        let current = vault.root.join(health_log_path(now.date()));
        if !logs.contains(&current) {
            logs.push(current);
        }
        let open = self.open_texts(logs.iter().cloned(), cx);
        let read =
            cx.background_spawn(async move { read_energy(&fs, &vault, &logs, &open, now).await });
        self.energy_reading = Some(cx.spawn(async move |this, cx| {
            let slot = read.await;
            this.update(cx, |this, cx| {
                this.energy_reading = None;
                match slot {
                    Ok(slot) => {
                        this.energy_error = None;
                        this.decide_energy(slot, cx);
                    }
                    Err(error) => this.show_energy_error(format!("{error:#}"), cx),
                }
            })
            .log_err();
        }));
    }

    /// An energy read failure, shown once however often the bedtime check
    /// reads well in between.
    fn show_energy_error(&mut self, error: String, cx: &mut Context<Self>) {
        if self.energy_error.as_ref() == Some(&error) {
            return;
        }
        self.energy_error = Some(error.clone());
        self.show_error(error, cx);
    }

    fn decide_energy(&mut self, open: Option<NaiveDateTime>, cx: &mut Context<Self>) {
        // Closed, answered some other way, or gone on its own: put away.
        if let Some(shown) = &self.energy {
            let gone = match &shown.place {
                EnergyPlace::Os => false,
                EnergyPlace::Window { notification, .. } => notification.upgrade().is_none(),
            };
            if gone || open != Some(shown.slot) {
                self.clear_energy(cx);
            }
        }
        let Some(slot) = open else {
            return;
        };
        if self.ledger.energy.contains(&slot) {
            return;
        }
        let place = if crate::reminder_notifier::os_notifications_available(cx) {
            cx.show_system_notification(energy_notification(slot, &self.root));
            Some(EnergyPlace::Os)
        } else {
            self.show_energy_in_window(slot, cx)
        };
        if let Some(place) = place {
            self.energy = Some(EnergyShown { slot, place });
            self.ledger.record_energy(slot);
            self.save(cx);
        }
    }

    /// Shows the in-window energy prompt in the active Thock window, or
    /// nothing while Thock isn't active.
    fn show_energy_in_window(
        &mut self,
        slot: NaiveDateTime,
        cx: &mut Context<Self>,
    ) -> Option<EnergyPlace> {
        self.workspaces
            .retain(|(workspace, _)| workspace.upgrade().is_some());
        let active = cx.active_window()?;
        let workspace = self
            .workspaces
            .iter()
            .find(|(_, handle)| *handle == active)
            .and_then(|(workspace, _)| workspace.upgrade())?;
        let mut notification = None;
        workspace.update(cx, |workspace, cx| {
            workspace.show_notification(energy_notification_id(slot), cx, |cx| {
                let shown = cx.new(EnergyPromptNotification::new);
                notification = Some(shown.downgrade());
                shown
            });
        });
        Some(EnergyPlace::Window {
            workspace: workspace.downgrade(),
            notification: notification?,
        })
    }

    /// Puts the energy prompt away wherever it shows. Its slot stays in the
    /// ledger, so it doesn't come back.
    fn clear_energy(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = self.energy.take() else {
            return;
        };
        match shown.place {
            EnergyPlace::Os => {
                cx.dismiss_system_notification(&energy_tag(shown.slot, &self.root));
            }
            // Deferred, because the caller may be updating that workspace.
            EnergyPlace::Window { workspace, .. } => cx.defer(move |cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.dismiss_notification(&energy_notification_id(shown.slot), cx)
                    })
                    .ok();
            }),
        }
    }

    /// Handles an answer to this vault's energy notification: a level writes
    /// a reading, the notification itself opens the picker.
    fn answer_energy(&mut self, response: &SystemNotificationResponse, cx: &mut Context<Self>) {
        self.workspaces
            .retain(|(workspace, _)| workspace.upgrade().is_some());
        let Some((workspace, handle)) = self.workspaces.last().cloned() else {
            return;
        };
        let level = response
            .action_id
            .as_deref()
            .and_then(|id| id.strip_prefix(ACTION_ENERGY_PREFIX))
            .and_then(|level| level.parse::<u8>().ok());
        match level {
            Some(level) => {
                workspace
                    .update(cx, |workspace, cx| {
                        log_energy_in_workspace(workspace, level, cx)
                    })
                    .log_err();
            }
            None => {
                cx.activate(true);
                handle
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        window.dispatch_action(LogEnergy.boxed_clone(), cx);
                    })
                    .log_err();
            }
        }
    }

    fn decide(&mut self, reading: Reading, today: NaiveDate, cx: &mut Context<Self>) {
        // An answered prompt that bedtime is about to replace is replaced in
        // place: putting it away first would queue a dismiss that removes
        // the new prompt (same notification id) right after it shows.
        let mut bedtime_shown = false;
        if reading.pending_answered {
            if reading.bedtime {
                bedtime_shown = self.deliver(Ask::Bedtime(today), cx);
            }
            if !bedtime_shown {
                self.clear_pending(cx);
            }
        }
        let yesterday = today - Days::days(1);
        if reading.missed_answered {
            self.ledger.record(Ask::MissedDay(yesterday));
            self.save(cx);
        }
        if reading.missed && self.deliver(Ask::MissedDay(yesterday), cx) {
            return;
        }
        if reading.bedtime && !bedtime_shown {
            self.deliver(Ask::Bedtime(today), cx);
        }
    }

    /// A read the prompt can't do (a `check-in.md` that isn't text) is shown
    /// once, not every minute.
    fn show_error(&mut self, error: String, cx: &mut Context<Self>) {
        if self.error.as_ref() == Some(&error) {
            return;
        }
        log::error!("Thock: health prompt: {error}");
        self.error = Some(error.clone());
        let workspace = self
            .workspaces
            .iter()
            .rev()
            .find_map(|(workspace, _)| workspace.upgrade());
        if let Some(workspace) = workspace {
            workspace.update(cx, |workspace, cx| {
                workspace.show_error(
                    format!("Couldn't check for the health check-in: {error}"),
                    cx,
                );
            });
        }
    }

    /// Asks, and records it when it was shown. Without an OS notification
    /// the prompt waits until Thock is the active window.
    fn deliver(&mut self, ask: Ask, cx: &mut Context<Self>) -> bool {
        let shown = if crate::reminder_notifier::os_notifications_available(cx) {
            cx.show_system_notification(notification(ask, &self.root));
            true
        } else {
            self.show_in_window(ask, cx)
        };
        if shown {
            self.ledger.record(ask);
            self.save(cx);
        }
        shown
    }

    fn show_in_window(&mut self, ask: Ask, cx: &mut Context<Self>) -> bool {
        self.workspaces
            .retain(|(workspace, _)| workspace.upgrade().is_some());
        let Some(active) = cx.active_window() else {
            return false;
        };
        let Some(workspace) = self
            .workspaces
            .iter()
            .find(|(_, handle)| *handle == active)
            .and_then(|(workspace, _)| workspace.upgrade())
        else {
            return false;
        };
        // A prompt still on screen gives way: in this workspace the new
        // notification replaces it (same id), so it must not be dismissed
        // after; in another workspace it is put away there.
        let replaces_in_place = self
            .pending
            .as_ref()
            .is_some_and(|shown| shown.workspace == workspace.downgrade());
        if replaces_in_place {
            self.pending = None;
        } else {
            self.clear_pending(cx);
        }
        let mut notification = None;
        workspace.update(cx, |workspace, cx| {
            workspace.show_notification(notification_id(), cx, |cx| {
                let shown = cx.new(|cx| HealthPromptNotification::new(ask, cx));
                notification = Some(shown.downgrade());
                shown
            });
        });
        let Some(notification) = notification else {
            return false;
        };
        self.pending = Some(Shown {
            ask,
            workspace: workspace.downgrade(),
            notification,
        });
        true
    }

    fn save(&self, cx: &mut Context<Self>) {
        let Some(json) = serde_json::to_string(&self.ledger).log_err() else {
            return;
        };
        let store = KeyValueStore::global(cx);
        let key = self.store_key.clone();
        cx.background_spawn(async move { store.write_kvp(key, json).await })
            .detach_and_log_err(cx);
    }

    /// Handles an answer to one of this vault's OS notifications.
    fn answer(&mut self, response: &SystemNotificationResponse, cx: &mut Context<Self>) -> bool {
        if parse_energy_tag(&response.tag, &self.root).is_some() {
            self.answer_energy(response, cx);
            return true;
        }
        let Some(ask) = parse_tag(&response.tag, &self.root) else {
            return false;
        };
        let opening = match response.action_id.as_deref() {
            Some(ACTION_LATER) => return true,
            Some(ACTION_NOTHING_UNUSUAL) => Opening::NothingUnusual,
            Some(ACTION_SOMETHING) | None | Some(_) => Opening::Ask,
        };
        self.workspaces
            .retain(|(workspace, _)| workspace.upgrade().is_some());
        let (Some((workspace, handle)), Some(vault)) =
            (self.workspaces.last().cloned(), self.vault(cx))
        else {
            return true;
        };
        cx.activate(true);
        handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                workspace
                    .update(cx, |workspace, cx| {
                        open_check_in_on(workspace, vault, ask.day(), opening, window, cx);
                    })
                    .log_err();
            })
            .log_err();
        true
    }
}

/// Whether the Health Routine was enabled by `day`, so a day before it
/// existed is never offered. A Routine with no recorded date counts as
/// enabled.
fn enabled_by(vault: &Vault, day: NaiveDate) -> bool {
    vault
        .config
        .routines
        .installed
        .iter()
        .find(|entry| entry.id == HEALTH_ROUTINE_ID)
        .and_then(|entry| entry.onboarding_installed_at)
        .is_none_or(|installed| installed.with_timezone(&Local).date_naive() <= day)
}

/// Routes an OS notification answer to the prompt whose vault it belongs to.
/// Returns whether one took it.
pub fn answer(response: &SystemNotificationResponse, cx: &mut App) -> bool {
    if !response.tag.starts_with(TAG_PREFIX) {
        return false;
    }
    let prompts: Vec<Entity<HealthPrompt>> = cx
        .try_global::<GlobalPrompts>()
        .map(|global| {
            global
                .by_vault
                .values()
                .filter_map(WeakEntity::upgrade)
                .collect()
        })
        .unwrap_or_default();
    prompts
        .into_iter()
        .any(|prompt| prompt.update(cx, |prompt, cx| prompt.answer(response, cx)))
}

/// `health:<kind>:<day>:<vault root>`.
fn notification_tag(ask: Ask, root: &Path) -> String {
    format!(
        "{TAG_PREFIX}{}:{}:{}",
        ask.kind(),
        ask.day(),
        root.display()
    )
}

fn parse_tag(tag: &str, root: &Path) -> Option<Ask> {
    let rest = tag.strip_prefix(TAG_PREFIX)?;
    let (kind, rest) = rest.split_once(':')?;
    let (day, vault) = rest.split_once(':')?;
    if vault != root.display().to_string() {
        return None;
    }
    let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    match kind {
        "bedtime" => Some(Ask::Bedtime(day)),
        "missed" => Some(Ask::MissedDay(day)),
        _ => None,
    }
}

/// `health:energy:<slot>:<vault root>`, the slot as `YYYY-MM-DDTHHMM`.
fn energy_tag(slot: NaiveDateTime, root: &Path) -> String {
    format!(
        "{TAG_PREFIX}{ENERGY_KIND}:{}:{}",
        slot.format(SLOT_TAG_FORMAT),
        root.display()
    )
}

fn parse_energy_tag(tag: &str, root: &Path) -> Option<NaiveDateTime> {
    let rest = tag.strip_prefix(TAG_PREFIX)?.strip_prefix(ENERGY_KIND)?;
    let (slot, vault) = rest.strip_prefix(':')?.split_once(':')?;
    if vault != root.display().to_string() {
        return None;
    }
    NaiveDateTime::parse_from_str(slot, SLOT_TAG_FORMAT).ok()
}

fn energy_notification(slot: NaiveDateTime, root: &Path) -> SystemNotification {
    SystemNotification {
        tag: energy_tag(slot, root).into(),
        title: ENERGY_TITLE.into(),
        body: ENERGY_BODY.into(),
        actions: (ENERGY_MIN..=ENERGY_MAX)
            .map(|level| SystemNotificationAction {
                id: format!("{ACTION_ENERGY_PREFIX}{level}").into(),
                label: level.to_string().into(),
            })
            .collect(),
    }
}

/// The open, unanswered energy slot: reads `check-in.md`, and the health
/// `logs` only when a slot is open. An open buffer's text counts, unsaved or
/// not.
async fn read_energy(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    logs: &[PathBuf],
    open: &HashMap<PathBuf, String>,
    now: NaiveDateTime,
) -> Result<Option<NaiveDateTime>> {
    let check_in = vault.root.join(CHECK_IN_PATH);
    if !fs.is_file(&check_in).await {
        return Ok(None);
    }
    let text = fs
        .load(&check_in)
        .await
        .with_context(|| format!("reading {CHECK_IN_PATH}"))?;
    let times = parse_check_in(&text).energy;
    if open_energy_slot(&times, &[], now).is_none() {
        return Ok(None);
    }
    let mut readings = Vec::new();
    for path in logs {
        let text = match open.get(path) {
            Some(text) => text.clone(),
            None if !fs.is_file(path).await => continue,
            None => fs
                .load(path)
                .await
                .with_context(|| format!("reading {}", path.display()))?,
        };
        readings.extend(energy_readings(&text));
    }
    Ok(open_energy_slot(&times, &readings, now))
}

fn notification(ask: Ask, root: &Path) -> SystemNotification {
    SystemNotification {
        tag: notification_tag(ask, root).into(),
        title: ask.title().into(),
        body: ask.body().into(),
        actions: vec![
            SystemNotificationAction {
                id: ACTION_NOTHING_UNUSUAL.into(),
                label: "Nothing unusual".into(),
            },
            SystemNotificationAction {
                id: ACTION_SOMETHING.into(),
                label: "Something".into(),
            },
            SystemNotificationAction {
                id: ACTION_LATER.into(),
                label: "Later".into(),
            },
        ],
    }
}

/// Whether the day's note has a check-in: its open buffer when it has one
/// (an answer not saved yet counts), else the disk.
async fn answered(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    open: &HashMap<PathBuf, String>,
    day: NaiveDate,
) -> Result<bool> {
    let path = vault.note_path(NoteKind::Daily, day);
    let text = match open.get(&path) {
        Some(text) => text.clone(),
        None if !fs.is_file(&path).await => return Ok(false),
        None => fs
            .load(&path)
            .await
            .with_context(|| format!("reading {}", path.display()))?,
    };
    Ok(parse_health_section(&text).is_some_and(|entry| entry.check_in.is_some()))
}

/// What a check wants to know.
struct Wanted {
    missed: bool,
    bedtime: bool,
    /// The day of the prompt on screen.
    pending: Option<NaiveDate>,
}

/// Reads only what a decision needs: yesterday's note for the missed day,
/// `check-in.md` for the bedtime, today's note only once bedtime has come,
/// and the day of a prompt on screen.
async fn read(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    open: &HashMap<PathBuf, String>,
    now: NaiveDateTime,
    today: NaiveDate,
    wanted: Wanted,
) -> Result<Reading> {
    let mut reading = Reading {
        pending_answered: false,
        missed: false,
        missed_answered: false,
        bedtime: false,
    };
    if let Some(day) = wanted.pending {
        reading.pending_answered = answered(fs, vault, open, day).await?;
    }
    if wanted.missed {
        let answered = answered(fs, vault, open, today - Days::days(1)).await?;
        reading.missed = !answered;
        reading.missed_answered = answered;
    }
    if wanted.bedtime {
        let check_in = vault.root.join(CHECK_IN_PATH);
        let bedtime = if fs.is_file(&check_in).await {
            let text = fs
                .load(&check_in)
                .await
                .with_context(|| format!("reading {CHECK_IN_PATH}"))?;
            parse_check_in(&text).bedtime
        } else {
            Bedtime::default()
        };
        let due = match bedtime {
            Bedtime::At(time) => now >= bedtime_on(today, time),
            Bedtime::Off => false,
        };
        reading.bedtime = due && !answered(fs, vault, open, today).await?;
    }
    Ok(reading)
}

/// The in-window prompt, for a desk without OS notifications: a workspace
/// notification that never takes focus, answered with its buttons or the
/// `thock::HealthPrompt…` actions.
pub struct HealthPromptNotification {
    focus_handle: FocusHandle,
    ask: Ask,
}

impl EventEmitter<DismissEvent> for HealthPromptNotification {}
impl EventEmitter<SuppressEvent> for HealthPromptNotification {}
impl Notification for HealthPromptNotification {}

impl Focusable for HealthPromptNotification {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HealthPromptNotification {
    fn new(ask: Ask, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            ask,
        }
    }

    /// What the notification asks.
    pub fn ask(&self) -> Ask {
        self.ask
    }
}

impl Render for HealthPromptNotification {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = self.ask.title().into();
        let button = |id: &'static str, label: &'static str, action: Box<dyn gpui::Action>| {
            let binding = ui::KeyBinding::for_action(action.as_ref(), cx);
            Button::new(id, label)
                .key_binding(binding)
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        v_flex()
            .elevation_3(cx)
            .p_3()
            .gap_2()
            .w(rems(26.))
            .child(Headline::new(title).size(HeadlineSize::XSmall))
            .child(
                Label::new(self.ask.body())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(button(
                        "health-prompt-something",
                        "Something",
                        Box::new(HealthPromptSomething),
                    ))
                    .child(button(
                        "health-prompt-nothing",
                        "Nothing unusual",
                        Box::new(HealthPromptNothingUnusual),
                    ))
                    .child(button(
                        "health-prompt-later",
                        "Later",
                        Box::new(HealthPromptLater),
                    )),
            )
    }
}

/// The in-window energy prompt: five level buttons and a dismiss, each a
/// named action. It never takes focus, and no single key answers it.
pub struct EnergyPromptNotification {
    focus_handle: FocusHandle,
}

impl EventEmitter<DismissEvent> for EnergyPromptNotification {}
impl EventEmitter<SuppressEvent> for EnergyPromptNotification {}
impl Notification for EnergyPromptNotification {}

impl Focusable for EnergyPromptNotification {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EnergyPromptNotification {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Render for EnergyPromptNotification {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let levels = (ENERGY_MIN..=ENERGY_MAX).map(|level| {
            let action = LogEnergyLevel { level };
            let tooltip = ui::KeyBinding::for_action(&action, cx);
            Button::new(("energy-prompt-level", level as usize), level.to_string())
                .key_binding(tooltip)
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        });
        v_flex()
            .elevation_3(cx)
            .p_3()
            .gap_2()
            .w(rems(26.))
            .child(Headline::new(ENERGY_TITLE).size(HeadlineSize::XSmall))
            .child(
                Label::new(ENERGY_BODY)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(h_flex().gap_1().flex_wrap().children(levels))
            .child(
                Button::new("energy-prompt-dismiss", "Not now")
                    .key_binding(ui::KeyBinding::for_action(&EnergyPromptDismiss, cx))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(EnergyPromptDismiss.boxed_clone(), cx)
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health_check_in::HealthCheckInSheet;
    use crate::health_check_in::tests::{CHECK_IN, CONFIG, Setup, init_test, setup, sheet};
    use crate::reminder_notifier::TestNotifications;
    use crate::reminders::TestClock;
    use gpui::TestAppContext;
    use serde_json::json;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn start(cx: &mut TestAppContext, now: &str, notifications: bool) {
        init_test(cx, false, now);
        cx.update(|cx| {
            cx.set_global(TestNotifications(notifications));
            crate::reminder_notifier::init(cx);
            tag_service::init(cx);
            init(cx);
        });
    }

    fn tree(check_in: &str) -> serde_json::Value {
        json!({
            "health": { "check-in.md": check_in },
            "daily": {
                "2026-12-10.md": "# Thu\n\n## Health\n\n- Check-in: nothing unusual\n- Had: nothing\n- Answered: 2026-12-10 21:40\n",
            },
            "templates": { "daily.md": "# {{date:YYYY-MM-DD}}\n" },
        })
    }

    fn advance(setup: &mut Setup, minutes: u64) {
        for _ in 0..minutes {
            setup.cx.executor().advance_clock(CHECK_INTERVAL);
            setup.cx.run_until_parked();
        }
    }

    /// The OS notifications this vault rang.
    fn shown(setup: &Setup) -> Vec<String> {
        let root = setup.root.display().to_string();
        setup
            .cx
            .shown_system_notifications()
            .into_iter()
            .map(|notification| notification.tag.to_string())
            .filter(|tag| tag.ends_with(&root))
            .collect()
    }

    /// What the in-window notification asks, if it is showing.
    fn asking(setup: &mut Setup) -> Option<Ask> {
        let showing = setup.workspace.read_with(&setup.cx, |workspace, _| {
            workspace.notification_ids().contains(&notification_id())
        });
        if !showing {
            return None;
        }
        let prompt = setup
            .cx
            .update(|_, cx| prompt_for_workspace(setup.workspace.entity_id(), cx))?;
        prompt.read_with(&setup.cx, |prompt, _| {
            prompt.pending.as_ref().map(|shown| shown.ask)
        })
    }

    fn focused(setup: &mut Setup) -> Option<FocusHandle> {
        setup.cx.update(|window, cx| window.focused(cx))
    }

    #[gpui::test]
    async fn bedtime_rings_once_and_nothing_unusual_opens_step_two(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:00", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        advance(&mut setup, 1);
        assert!(shown(&setup).is_empty(), "not before bedtime");
        advance(&mut setup, 31);
        let tag = format!("health:bedtime:2026-12-11:{}", setup.root.display());
        assert_eq!(shown(&setup), vec![tag.clone()]);
        advance(&mut setup, 30);
        assert_eq!(shown(&setup).len(), 1, "once a day");

        setup
            .cx
            .simulate_system_notification_response(SystemNotificationResponse {
                tag: tag.into(),
                action_id: Some(ACTION_NOTHING_UNUSUAL.into()),
            });
        setup.cx.run_until_parked();
        let sheet: Entity<HealthCheckInSheet> = sheet(&mut setup).expect("the sheet opens");
        assert_eq!(
            sheet.read_with(&setup.cx, |sheet, _| sheet.day()),
            day("2026-12-11")
        );
        // On step 2 already: enter saves.
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        let note = setup
            .fs
            .load(&setup.root.join("daily/2026-12-11.md"))
            .await
            .unwrap();
        assert!(
            note.contains("- Check-in: nothing unusual\n- Had: nothing\n"),
            "{note}"
        );
    }

    #[gpui::test]
    async fn a_bedtime_after_midnight_belongs_to_the_evening_before(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 09:00", true);
        let mut setup = setup(cx, CONFIG, tree("Bedtime: 00:30\n")).await;
        advance(&mut setup, 60);
        assert!(
            shown(&setup)
                .iter()
                .all(|tag| !tag.starts_with("health:bedtime:")),
            "00:30 is not this morning: {:?}",
            shown(&setup)
        );
        cx.update(|cx| {
            TestClock::install(at("2026-12-12 00:29"), cx);
        });
        advance(&mut setup, 2);
        assert!(shown(&setup).contains(&format!(
            "health:bedtime:2026-12-11:{}",
            setup.root.display()
        )));
    }

    #[gpui::test]
    async fn an_answered_day_or_bedtime_off_asks_nothing(cx: &mut TestAppContext) {
        start(cx, "2026-12-10 22:00", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        advance(&mut setup, 3);
        let bedtime = |setup: &Setup| {
            shown(setup)
                .into_iter()
                .filter(|tag| tag.starts_with("health:bedtime:"))
                .count()
        };
        assert_eq!(bedtime(&setup), 0, "the 10th is answered");

        cx.update(|cx| {
            TestClock::install(at("2026-12-11 23:00"), cx);
        });
        let mut setup = self::setup(cx, CONFIG, tree("Bedtime: off\n")).await;
        advance(&mut setup, 3);
        assert_eq!(bedtime(&setup), 0, "bedtime is off");
    }

    #[gpui::test]
    async fn without_notifications_the_window_asks_without_taking_focus(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:29", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.deactivate_window();
        advance(&mut setup, 5);
        assert_eq!(asking(&mut setup), None, "Thock isn't the active window");
        setup.cx.update(|window, _| window.activate_window());
        let before = focused(&mut setup);
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        assert!(shown(&setup).is_empty());
        assert_eq!(focused(&mut setup), before, "the prompt never takes focus");
        // Plain keys go where they were going, never to the prompt.
        setup.cx.simulate_keystrokes("n enter space");
        assert!(sheet(&mut setup).is_none());
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        // Later puts it away for the day.
        setup.cx.simulate_keystrokes("ctrl-alt-shift-z");
        assert_eq!(asking(&mut setup), None);
        advance(&mut setup, 10);
        assert_eq!(asking(&mut setup), None);
        assert!(sheet(&mut setup).is_none());
    }

    #[gpui::test]
    async fn a_hand_check_in_puts_the_prompt_away_and_the_next_day_asks(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:31", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        // The usual shortcut, not the prompt's answers.
        setup.cx.simulate_keystrokes("ctrl-alt-shift-y");
        setup.cx.run_until_parked();
        setup.cx.simulate_keystrokes("enter enter");
        setup.cx.run_until_parked();
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), None, "the answered prompt goes away");
        cx.update(|cx| {
            TestClock::install(at("2026-12-12 21:31"), cx);
        });
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-12"))));
    }

    #[gpui::test]
    async fn an_ignored_prompt_gives_way_to_the_morning_offer(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:31", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        cx.update(|cx| {
            TestClock::install(at("2026-12-12 09:00"), cx);
        });
        advance(&mut setup, 2);
        assert_eq!(asking(&mut setup), Some(Ask::MissedDay(day("2026-12-11"))));
    }

    #[gpui::test]
    async fn an_ignored_morning_offer_gives_way_to_bedtime(cx: &mut TestAppContext) {
        start(cx, "2026-12-12 09:00", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::MissedDay(day("2026-12-11"))));
        cx.update(|cx| {
            TestClock::install(at("2026-12-12 21:31"), cx);
        });
        advance(&mut setup, 2);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-12"))));
        // The morning offer isn't back the next minute, nor later that night.
        advance(&mut setup, 5);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-12"))));
        setup.cx.simulate_keystrokes("ctrl-alt-shift-z");
        advance(&mut setup, 5);
        assert_eq!(asking(&mut setup), None);
    }

    #[gpui::test]
    async fn a_hand_check_in_for_yesterday_at_bedtime_keeps_the_bedtime_prompt(
        cx: &mut TestAppContext,
    ) {
        start(cx, "2026-12-12 09:00", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::MissedDay(day("2026-12-11"))));
        // Yesterday is answered by hand within the minute bedtime comes due,
        // so one check sees both.
        cx.update(|cx| {
            TestClock::install(at("2026-12-12 21:29"), cx);
        });
        setup
            .fs
            .atomic_write(
                setup.root.join("daily/2026-12-11.md"),
                "# Fri\n\n## Health\n\n- Check-in: nothing unusual\n- Answered: 2026-12-12 21:29\n"
                    .to_string(),
            )
            .await
            .unwrap();
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-12"))));
        advance(&mut setup, 3);
        assert_eq!(
            asking(&mut setup),
            Some(Ask::Bedtime(day("2026-12-12"))),
            "nothing dismisses it afterwards"
        );
    }

    #[gpui::test]
    async fn a_prompt_dismissed_another_way_stops_waiting(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:31", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        setup.workspace.update(&mut setup.cx, |workspace, cx| {
            workspace.clear_all_notifications(cx);
        });
        advance(&mut setup, 1);
        let prompt = setup
            .cx
            .update(|_, cx| prompt_for_workspace(setup.workspace.entity_id(), cx))
            .unwrap();
        assert!(prompt.read_with(&setup.cx, |prompt, _| prompt.pending.is_none()));
    }

    #[gpui::test]
    async fn an_answer_not_saved_yet_counts(cx: &mut TestAppContext) {
        // A minute before bedtime: an open editor makes each simulated
        // minute slow (its cursor blinks), so the test waits only three.
        start(cx, "2026-12-11 21:29", true);
        let mut tree = tree(CHECK_IN);
        tree["daily"]["2026-12-11.md"] = json!("# Fri\n");
        let mut setup = setup(cx, CONFIG, tree).await;
        let path = setup.root.join("daily/2026-12-11.md");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<editor::Editor>()
            .unwrap();
        editor.update_in(&mut setup.cx, |editor, window, cx| {
            editor.set_text(
                "# Fri\n\n## Health\n\n- Check-in: nothing unusual\n",
                window,
                cx,
            );
        });
        advance(&mut setup, 3);
        assert!(
            shown(&setup)
                .iter()
                .all(|tag| !tag.starts_with("health:bedtime:")),
            "{:?}",
            shown(&setup)
        );
    }

    #[gpui::test]
    async fn the_prompt_answers_by_chord(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:31", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        setup.cx.simulate_keystrokes("ctrl-alt-shift-n");
        setup.cx.run_until_parked();
        assert_eq!(asking(&mut setup), None);
        let sheet = sheet(&mut setup).expect("Nothing unusual opens the sheet");
        // Step 2: one enter saves.
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        assert!(sheet.read_with(&setup.cx, |sheet, _| sheet.day()) == day("2026-12-11"));
        let note = setup
            .fs
            .load(&setup.root.join("daily/2026-12-11.md"))
            .await
            .unwrap();
        assert!(note.contains("- Check-in: nothing unusual\n"), "{note}");
    }

    #[gpui::test]
    async fn something_opens_the_first_question_for_the_missed_day(cx: &mut TestAppContext) {
        start(cx, "2026-12-12 09:00", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(asking(&mut setup), Some(Ask::MissedDay(day("2026-12-11"))));
        setup.cx.simulate_keystrokes("ctrl-alt-shift-enter");
        setup.cx.run_until_parked();
        let sheet = sheet(&mut setup).expect("Something opens the sheet");
        assert_eq!(
            sheet.read_with(&setup.cx, |sheet, _| sheet.day()),
            day("2026-12-11")
        );
        setup.cx.simulate_keystrokes("escape");

        // Declined, it is never offered again, also after a restart.
        advance(&mut setup, 3);
        assert_eq!(asking(&mut setup), None);
        let window = setup.cx.window_handle();
        let workspace = setup.workspace.downgrade();
        let project = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.project().clone());
        setup.cx.update(|_, cx| {
            let prompts = cx.default_global::<GlobalPrompts>();
            prompts.by_vault.clear();
            prompts.by_workspace.clear();
            attach_workspace(workspace, &project, window, cx);
        });
        advance(&mut setup, 3);
        assert_eq!(asking(&mut setup), None);
    }

    #[gpui::test]
    async fn the_missed_day_waits_for_the_morning(cx: &mut TestAppContext) {
        // Opened at 03:00: still the 11th's evening, and the 10th is answered.
        start(cx, "2026-12-12 03:00", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        let missed = |setup: &Setup| -> Vec<String> {
            shown(setup)
                .into_iter()
                .filter(|tag| tag.starts_with("health:missed:"))
                .collect()
        };
        advance(&mut setup, 1);
        // Past bedtime, the 11th still asks.
        assert_eq!(
            shown(&setup),
            vec![format!(
                "health:bedtime:2026-12-11:{}",
                setup.root.display()
            )]
        );
        // After 04:00 the 11th is yesterday, offered from 06:00.
        advance(&mut setup, 120);
        assert!(missed(&setup).is_empty());
        advance(&mut setup, 61);
        let tag = format!("health:missed:2026-12-11:{}", setup.root.display());
        assert_eq!(missed(&setup), vec![tag.clone()]);
        // Later answers nothing and isn't asked again.
        setup
            .cx
            .simulate_system_notification_response(SystemNotificationResponse {
                tag: tag.into(),
                action_id: Some(ACTION_LATER.into()),
            });
        setup.cx.run_until_parked();
        assert!(sheet(&mut setup).is_none());
        advance(&mut setup, 30);
        assert_eq!(missed(&setup).len(), 1);
    }

    #[gpui::test]
    async fn no_missed_day_before_the_routine_existed(cx: &mut TestAppContext) {
        start(cx, "2026-12-12 09:00", true);
        let config = format!("{CONFIG}onboarding_installed_at = \"2026-12-12T15:00:00Z\"\n");
        let mut setup = setup(cx, &config, tree(CHECK_IN)).await;
        advance(&mut setup, 3);
        assert!(shown(&setup).is_empty(), "{:?}", shown(&setup));
    }

    const ENERGY_CHECK_IN: &str = "# Check-in\n\nBedtime: 21:30\nEnergy: 10:00, 14:00\n";

    fn energy_shown(setup: &Setup) -> Vec<String> {
        shown(setup)
            .into_iter()
            .filter(|tag| tag.starts_with("health:energy:"))
            .collect()
    }

    fn energy_tag_for(setup: &Setup, slot: &str) -> String {
        energy_tag(at(slot), &setup.root)
    }

    /// The slot of the in-window energy prompt, if it is showing.
    fn energy_asking(setup: &mut Setup) -> Option<NaiveDateTime> {
        let prompt = setup
            .cx
            .update(|_, cx| prompt_for_workspace(setup.workspace.entity_id(), cx))?;
        let slot = prompt.read_with(&setup.cx, |prompt, _| {
            prompt.energy.as_ref().map(|shown| shown.slot)
        })?;
        let showing = setup.workspace.read_with(&setup.cx, |workspace, _| {
            workspace
                .notification_ids()
                .contains(&energy_notification_id(slot))
        });
        showing.then_some(slot)
    }

    async fn energy_log(setup: &Setup) -> Option<String> {
        setup
            .fs
            .load(&setup.root.join("health/log/2026-12.md"))
            .await
            .ok()
    }

    #[gpui::test]
    async fn the_energy_prompt_rings_once_per_slot(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 09:58", true);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        advance(&mut setup, 1);
        assert!(energy_shown(&setup).is_empty(), "not before its time");
        advance(&mut setup, 2);
        let tag = energy_tag_for(&setup, "2026-12-20 10:00");
        assert_eq!(energy_shown(&setup), vec![tag.clone()]);
        advance(&mut setup, 30);
        assert_eq!(energy_shown(&setup).len(), 1, "once per slot");
        let notification = setup
            .cx
            .shown_system_notifications()
            .into_iter()
            .find(|notification| notification.tag.as_ref() == tag)
            .unwrap();
        assert_eq!(notification.title.as_ref(), "How's your energy?");
        assert_eq!(notification.body.as_ref(), "1 is drained, 5 is full");
        let labels: Vec<String> = notification
            .actions
            .iter()
            .map(|action| action.label.to_string())
            .collect();
        assert_eq!(labels, ["1", "2", "3", "4", "5"]);

        // A level answers from the notification and writes the reading.
        setup
            .cx
            .simulate_system_notification_response(SystemNotificationResponse {
                tag: tag.clone().into(),
                action_id: Some("energy-4".into()),
            });
        setup.cx.run_until_parked();
        assert_eq!(
            energy_log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:31 4\n")
        );
        // The afternoon slot asks again.
        cx.update(|cx| {
            TestClock::install(at("2026-12-20 14:00"), cx);
        });
        advance(&mut setup, 1);
        assert_eq!(energy_shown(&setup).len(), 2);
    }

    #[gpui::test]
    async fn no_energy_line_no_energy_prompt(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 09:59", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        advance(&mut setup, 90);
        assert!(energy_shown(&setup).is_empty(), "{:?}", shown(&setup));
    }

    #[gpui::test]
    async fn a_reading_from_elsewhere_withdraws_the_notification(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 10:00", true);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        advance(&mut setup, 1);
        let tag = energy_tag_for(&setup, "2026-12-20 10:00");
        assert_eq!(energy_shown(&setup), vec![tag.clone()]);
        // The phone's line arrives.
        setup
            .fs
            .insert_tree(
                setup.root.join("health/log"),
                json!({ "2026-12.md": "# Health log 2026-12\n- 2026-12-20 energy 10:01 2\n" }),
            )
            .await;
        advance(&mut setup, 1);
        assert!(
            setup
                .cx
                .dismissed_system_notifications()
                .iter()
                .any(|dismissed| dismissed.as_ref() == tag),
            "the answered slot's notification is withdrawn"
        );
        advance(&mut setup, 10);
        assert_eq!(energy_shown(&setup).len(), 1, "and not asked again");
    }

    #[gpui::test]
    async fn an_early_reading_last_month_answers_a_slot_after_midnight(cx: &mut TestAppContext) {
        start(cx, "2026-12-01 00:09", true);
        let mut tree = tree("# Check-in\n\nBedtime: off\nEnergy: 00:10\n");
        tree["health"]["log"] = json!({
            "2026-11.md": "# Health log 2026-11\n- 2026-11-30 energy 23:50 3\n",
        });
        let mut setup = setup(cx, CONFIG, tree).await;
        advance(&mut setup, 5);
        assert!(energy_shown(&setup).is_empty(), "{:?}", shown(&setup));
    }

    #[gpui::test]
    async fn an_unreadable_log_is_shown_once(cx: &mut TestAppContext) {
        // Before bedtime, so the bedtime check reads well every minute.
        start(cx, "2026-12-20 10:00", true);
        let mut tree = tree(ENERGY_CHECK_IN);
        tree["health"]["log"] = json!({});
        let mut setup = setup(cx, CONFIG, tree).await;
        setup
            .fs
            .insert_file(
                setup.root.join("health/log/2026-12.md"),
                vec![0xff, 0xfe, b'\n'],
            )
            .await;
        advance(&mut setup, 1);
        let errors = |setup: &Setup| {
            setup
                .workspace
                .read_with(&setup.cx, |workspace, _| workspace.notification_ids().len())
        };
        assert_eq!(errors(&setup), 1);
        let ids = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.notification_ids());
        setup.workspace.update(&mut setup.cx, |workspace, cx| {
            for id in &ids {
                workspace.dismiss_notification(id, cx);
            }
        });
        advance(&mut setup, 10);
        assert_eq!(errors(&setup), 0, "dismissed, it doesn't come back");
    }

    #[gpui::test]
    async fn the_in_window_energy_prompt_is_answered_by_chord(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 09:59", false);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        setup.cx.deactivate_window();
        advance(&mut setup, 2);
        assert_eq!(
            energy_asking(&mut setup),
            None,
            "Thock isn't the active window"
        );
        setup.cx.update(|window, _| window.activate_window());
        let before = focused(&mut setup);
        advance(&mut setup, 1);
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-20 10:00")));
        assert_eq!(focused(&mut setup), before, "the prompt never takes focus");
        // No single key answers it.
        setup.cx.simulate_keystrokes("3 enter");
        setup.cx.run_until_parked();
        assert_eq!(energy_log(&setup).await, None);
        setup.cx.simulate_keystrokes("ctrl-alt-shift-3");
        setup.cx.run_until_parked();
        assert_eq!(
            energy_log(&setup).await.as_deref(),
            Some("# Health log 2026-12\n- 2026-12-20 energy 10:02 3\n")
        );
        assert_eq!(energy_asking(&mut setup), None, "answered, it goes away");
    }

    #[gpui::test]
    async fn the_energy_prompt_goes_away_when_its_slot_closes(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 11:58", false);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-20 10:00")));
        advance(&mut setup, 2);
        assert_eq!(energy_asking(&mut setup), None, "closed at 12:00");
    }

    #[gpui::test]
    async fn a_slot_that_closed_while_away_is_never_shown(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 10:00", false);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        setup.cx.deactivate_window();
        advance(&mut setup, 125);
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 2);
        assert_eq!(energy_asking(&mut setup), None);
    }

    #[gpui::test]
    async fn a_dismissed_energy_prompt_stays_dismissed(cx: &mut TestAppContext) {
        start(cx, "2026-12-20 10:00", false);
        let mut setup = setup(cx, CONFIG, tree(ENERGY_CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-20 10:00")));
        setup.cx.dispatch_action(EnergyPromptDismiss);
        setup.cx.run_until_parked();
        assert_eq!(energy_asking(&mut setup), None);
        advance(&mut setup, 10);
        assert_eq!(energy_asking(&mut setup), None, "not for this slot");
        assert_eq!(energy_log(&setup).await, None, "silence is not data");
        cx.update(|cx| {
            TestClock::install(at("2026-12-20 14:00"), cx);
        });
        advance(&mut setup, 1);
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-20 14:00")));
    }

    #[gpui::test]
    async fn energy_and_bedtime_prompts_show_side_by_side(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:29", false);
        let check_in = "# Check-in\n\nBedtime: 21:30\nEnergy: 21:30\n";
        let mut setup = setup(cx, CONFIG, tree(check_in)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 2);
        assert_eq!(asking(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-11 21:30")));
        // Answering one leaves the other.
        setup.cx.simulate_keystrokes("ctrl-alt-shift-z");
        setup.cx.run_until_parked();
        assert_eq!(asking(&mut setup), None);
        assert_eq!(energy_asking(&mut setup), Some(at("2026-12-11 21:30")));
        setup.cx.simulate_keystrokes("ctrl-alt-shift-1");
        setup.cx.run_until_parked();
        assert_eq!(energy_asking(&mut setup), None);
    }

    #[gpui::test]
    async fn a_read_failure_is_shown_once(cx: &mut TestAppContext) {
        // Before bedtime, so every check reads `check-in.md`.
        start(cx, "2026-12-11 21:00", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup
            .fs
            .insert_file(
                setup.root.join("health/check-in.md"),
                vec![0xff, 0xfe, b'\n'],
            )
            .await;
        advance(&mut setup, 10);
        let errors = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(errors, 1);
    }
}
