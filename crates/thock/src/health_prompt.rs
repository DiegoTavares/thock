//! The bedtime prompt and the missed-day offer (spec
//! `thock/specs/v59-health-routine.md` §8.4). One per vault, on the reminder
//! notifier's 60-second clock: at bedtime, when today has no check-in, it asks
//! *How was today?* once; the next day, when yesterday went unanswered, it
//! offers *Check in for yesterday?* once. Through an OS notification where
//! Thock has them, otherwise in the active window. What was asked is kept in
//! the key-value store, never in the vault.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::{Duration as Days, NaiveDate, NaiveDateTime, NaiveTime};
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, Global, Render, SharedString, SystemNotification,
    SystemNotificationAction, SystemNotificationResponse, Task, WeakEntity, Window, actions,
    prelude::*,
};
use menu::{Cancel, Confirm};
use serde::{Deserialize, Serialize};
use thock_sync_core::{Bedtime, CHECK_IN_PATH, check_in_day, parse_check_in, parse_health_section};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

use crate::health_check_in::{Opening, open_check_in_on};
use crate::health_timeline::health_enabled;
use crate::notes::NoteKind;
use crate::reminders::ReminderClock;
use crate::tag_service::{self, TagService};
use crate::vault::Vault;

actions!(
    thock,
    [
        /// Answer the health prompt with "nothing unusual".
        HealthPromptNothingUnusual,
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
/// Days the ledger remembers.
const LEDGER_DAYS: i64 = 14;
const KEY_CONTEXT: &str = "ThockHealthPrompt";

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let Some(tags) = tag_service::service_for_project(&project, cx) else {
            return;
        };
        let handle = window.window_handle();
        let workspace_id = cx.entity_id();
        let prompt = HealthPrompt::attach(&tags, cx.weak_entity(), handle, cx);
        cx.default_global::<GlobalPrompts>()
            .by_workspace
            .insert(workspace_id, prompt);
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalPrompts>()
                .by_workspace
                .remove(&workspace_id);
        })
        .detach();
    })
    .detach();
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
}

/// What a check needs to decide, read from the vault.
struct Reading {
    bedtime: Bedtime,
    today_answered: bool,
    yesterday_answered: bool,
}

#[derive(Default)]
struct GlobalPrompts {
    /// One prompt per canonical vault root, so two windows ask once.
    by_vault: HashMap<PathBuf, WeakEntity<HealthPrompt>>,
    /// The strong handles, one per workspace on the vault.
    by_workspace: HashMap<gpui::EntityId, Entity<HealthPrompt>>,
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

    fn check(&mut self, cx: &mut Context<Self>) {
        self.wake = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_INTERVAL).await;
            this.update(cx, |this, cx| this.check(cx)).log_err();
        }));
        if self.reading.is_some() {
            return;
        }
        let Some(vault) = self.vault(cx).filter(health_enabled) else {
            return;
        };
        let now = ReminderClock::global(cx).now();
        let today = check_in_day(now);
        let yesterday = today - Days::days(1);
        let first = !self.checked_once;
        self.checked_once = true;
        let want_missed =
            !self.ledger.offered.contains(&yesterday) && (first || now.time() >= MORNING);
        let want_bedtime = !self.ledger.shown.contains(&today);
        if !want_missed && !want_bedtime {
            return;
        }
        let Some(fs) = self.fs.clone() else {
            return;
        };
        let read = cx.background_spawn(async move { read(&fs, &vault, today).await });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let reading = read.await;
            this.update(cx, |this, cx| {
                this.reading = None;
                match reading {
                    Ok(reading) => this.decide(reading, now, want_missed, want_bedtime, cx),
                    Err(error) => log::error!("Thock: health prompt: {error:#}"),
                }
            })
            .log_err();
        }));
    }

    fn decide(
        &mut self,
        reading: Reading,
        now: NaiveDateTime,
        want_missed: bool,
        want_bedtime: bool,
        cx: &mut Context<Self>,
    ) {
        let today = check_in_day(now);
        let yesterday = today - Days::days(1);
        if want_missed {
            if reading.yesterday_answered {
                self.ledger.record(Ask::MissedDay(yesterday));
                self.save(cx);
            } else if self.deliver(Ask::MissedDay(yesterday), cx) {
                return;
            }
        }
        let due = match reading.bedtime {
            Bedtime::At(time) => now >= today.and_time(time),
            Bedtime::Off => false,
        };
        if want_bedtime && due && !reading.today_answered {
            self.deliver(Ask::Bedtime(today), cx);
        }
    }

    /// Asks, and records it when it was shown. A prompt that has no OS
    /// notification waits until Thock is the active window and no other
    /// sheet is open.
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
        let Some((workspace, handle)) = self
            .workspaces
            .iter()
            .find(|(_, handle)| *handle == active)
            .cloned()
        else {
            return false;
        };
        let Some(vault) = self.vault(cx) else {
            return false;
        };
        handle
            .update(cx, |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        if workspace.has_active_modal(window, cx) {
                            return false;
                        }
                        let target = cx.weak_entity();
                        workspace.toggle_modal(window, cx, |_, cx| {
                            HealthPromptBanner::new(ask, vault, target, cx)
                        });
                        true
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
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

    /// Handles an answer to one of this vault's notifications.
    fn answer(&mut self, response: &SystemNotificationResponse, cx: &mut Context<Self>) -> bool {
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

/// Routes a notification answer to the prompt whose vault it belongs to.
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

async fn answered(fs: &Arc<dyn Fs>, vault: &Vault, day: NaiveDate) -> Result<bool> {
    let path = vault.note_path(NoteKind::Daily, day);
    if !fs.is_file(&path).await {
        return Ok(false);
    }
    let text = fs
        .load(&path)
        .await
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(parse_health_section(&text).is_some_and(|entry| entry.check_in.is_some()))
}

async fn read(fs: &Arc<dyn Fs>, vault: &Vault, today: NaiveDate) -> Result<Reading> {
    let check_in = vault.root.join(CHECK_IN_PATH);
    let bedtime = if fs.is_file(&check_in).await {
        parse_check_in(&fs.load(&check_in).await?).bedtime
    } else {
        Bedtime::default()
    };
    Ok(Reading {
        bedtime,
        today_answered: answered(fs, vault, today).await?,
        yesterday_answered: answered(fs, vault, today - Days::days(1)).await?,
    })
}

/// The in-app prompt, for a desk without OS notifications: the same three
/// answers as the notification.
pub struct HealthPromptBanner {
    focus_handle: FocusHandle,
    ask: Ask,
    vault: Vault,
    workspace: WeakEntity<Workspace>,
}

impl EventEmitter<DismissEvent> for HealthPromptBanner {}
impl ModalView for HealthPromptBanner {}

impl Focusable for HealthPromptBanner {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HealthPromptBanner {
    fn new(
        ask: Ask,
        vault: Vault,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            ask,
            vault,
            workspace,
        }
    }

    /// What the banner asks.
    pub fn ask(&self) -> Ask {
        self.ask
    }

    fn open(&mut self, opening: Opening, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        let workspace = self.workspace.clone();
        let vault = self.vault.clone();
        let day = self.ask.day();
        // The workspace is mid-update while its modal handles an action.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_check_in_on(workspace, vault, day, opening, window, cx);
                })
                .log_err();
        });
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Opening::Ask, window, cx);
    }

    fn nothing_unusual(
        &mut self,
        _: &HealthPromptNothingUnusual,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(Opening::NothingUnusual, window, cx);
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Render for HealthPromptBanner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        let title: SharedString = self.ask.title().into();
        v_flex()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::nothing_unusual))
            .on_action(cx.listener(Self::cancel))
            .elevation_2(cx)
            .w(rems(26.))
            .p_3()
            .gap_2()
            .child(Headline::new(title).size(HeadlineSize::XSmall))
            .child(
                Label::new(self.ask.body())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .justify_end()
                    .child(
                        Button::new("health-prompt-nothing", "Nothing unusual")
                            .key_binding(ui::KeyBinding::for_action_in(
                                &HealthPromptNothingUnusual,
                                &self.focus_handle,
                                cx,
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(Opening::NothingUnusual, window, cx)
                            })),
                    )
                    .child(
                        Button::new("health-prompt-something", "Something")
                            .key_binding(ui::KeyBinding::for_action_in(
                                &Confirm,
                                &self.focus_handle,
                                cx,
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(Opening::Ask, window, cx)
                            })),
                    )
                    .child(
                        Button::new("health-prompt-later", "Later")
                            .key_binding(ui::KeyBinding::for_action_in(
                                &Cancel,
                                &self.focus_handle,
                                cx,
                            ))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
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

    fn shown(setup: &Setup) -> Vec<String> {
        setup
            .cx
            .shown_system_notifications()
            .into_iter()
            .map(|notification| notification.tag.to_string())
            .collect()
    }

    fn banner(setup: &mut Setup) -> Option<Ask> {
        setup
            .workspace
            .read_with(&setup.cx, |workspace, cx| {
                workspace.active_modal::<HealthPromptBanner>(cx)
            })
            .map(|banner| banner.read_with(&setup.cx, |banner, _| banner.ask()))
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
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
    async fn an_answered_day_or_bedtime_off_asks_nothing(cx: &mut TestAppContext) {
        start(cx, "2026-12-10 22:00", true);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        advance(&mut setup, 3);
        let bedtime = |setup: &Setup| {
            let root = setup.root.display().to_string();
            shown(setup)
                .into_iter()
                .filter(|tag| tag.starts_with("health:bedtime:") && tag.ends_with(&root))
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
    async fn without_notifications_the_active_window_asks(cx: &mut TestAppContext) {
        start(cx, "2026-12-11 21:29", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.deactivate_window();
        advance(&mut setup, 5);
        assert_eq!(banner(&mut setup), None, "Thock isn't the active window");
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(banner(&mut setup), Some(Ask::Bedtime(day("2026-12-11"))));
        assert!(shown(&setup).is_empty());
        // Escape is Later: dismissed, and never asked again today.
        setup.cx.simulate_keystrokes("escape");
        assert_eq!(banner(&mut setup), None);
        advance(&mut setup, 10);
        assert_eq!(banner(&mut setup), None);
    }

    #[gpui::test]
    async fn the_missed_day_is_offered_once(cx: &mut TestAppContext) {
        start(cx, "2026-12-12 09:00", false);
        let mut setup = setup(cx, CONFIG, tree(CHECK_IN)).await;
        setup.cx.update(|window, _| window.activate_window());
        advance(&mut setup, 1);
        assert_eq!(banner(&mut setup), Some(Ask::MissedDay(day("2026-12-11"))));
        // Enter opens the sheet for yesterday.
        setup.cx.simulate_keystrokes("enter");
        setup.cx.run_until_parked();
        let sheet = sheet(&mut setup).expect("the sheet opens");
        assert_eq!(
            sheet.read_with(&setup.cx, |sheet, _| sheet.day()),
            day("2026-12-11")
        );
        setup.cx.simulate_keystrokes("escape");

        // Declined, it is never offered again, also after a restart.
        advance(&mut setup, 3);
        assert_eq!(banner(&mut setup), None);
        let project = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.project().clone());
        let window = setup.cx.window_handle();
        let workspace = setup.workspace.downgrade();
        setup.cx.update(|_, cx| {
            let prompts = cx.default_global::<GlobalPrompts>();
            prompts.by_vault.clear();
            prompts.by_workspace.clear();
            let tags = tag_service::service_for_project(&project, cx).unwrap();
            let prompt = HealthPrompt::attach(&tags, workspace, window, cx);
            cx.default_global::<GlobalPrompts>()
                .by_workspace
                .insert(project.entity_id(), prompt);
        });
        advance(&mut setup, 3);
        assert_eq!(banner(&mut setup), None);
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
}
