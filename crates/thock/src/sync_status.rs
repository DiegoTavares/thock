//! One sync indicator for every connector (spec `v32-sync-status-indicator.md`):
//! an icon in the status bar whose popover lists Calendar, Gmail, Inbox,
//! Readwise, and the phone with each one's action, plus the status model both that popover
//! and the panels' inline rows render from. A panel keeps a status row only
//! while the user has to act on it; the icon carries a dot for the same
//! states, so nothing broken hides behind a click.

use gpui::{
    Action, Anchor, AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, KeyContext, SharedString, Subscription, Task, Window, actions,
};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use project::{Project, WorktreeId};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use ui::prelude::*;
use ui::{
    Button, ButtonLike, CommonAnimationExt as _, Icon, IconName, IconSize, IconWithIndicator,
    Indicator, Label, LabelSize, PopoverMenu, PopoverMenuHandle, Tooltip,
};
use util::ResultExt as _;
use workspace::{HideStatusItem, ItemHandle, StatusItemView, Workspace};

use crate::calendar_service::{
    self, AddPlannerHeading, CalendarService, ChoosePlannerHeading, ConnectGoogleWorkspace,
    HoldReason, SyncCalendarNow, SyncState,
};
use crate::computer_pickers::{SecondVersion, second_versions};
use crate::computer_service::{
    self, AddOwnerAddress, ComputerService, ComputerView, JoinVault, ListenerState,
    ShowSecondVersions,
};
use crate::editor_sync::{self, CopyStatus};
use crate::gmail_service::{self, ArchiveStatus, EnableGmailArchive, GmailService, SyncGmailNow};
use crate::handover;
use crate::inbox_auto_archive::{RunStatus, popover_line};
use crate::inbox_service::{
    self, InboxService, RefreshInboxPolicy, RunInboxAutoArchive, SyncInboxNow,
};
use crate::inbox_suggest::format_cost;
use crate::inbox_view::OpenInbox;
use crate::owner_sync;
use crate::readwise_service::{self, ConnectReadwise, ReadwiseService, SyncReadwiseNow};
use crate::reminder_day::DayHold;
use crate::reminder_service::{self, ReminderService, ReminderStatus, RetryReminders};
use crate::vault_role::{self, NotHere, VaultRole, runs_on};
use crate::vault_sync::{
    self, ConnectPhone, PhoneSyncState, SkippedFile, SyncVaultNow, VaultSyncService,
};

/// How often an open popover re-renders so "synced 2m ago" keeps up.
const RELATIVE_TIME_REFRESH: Duration = Duration::from_secs(30);

actions!(
    thock,
    [
        /// Shows how each connected service — Calendar, Gmail, Inbox,
        /// Readwise, your phone — is doing, with a fix for anything that
        /// needs one.
        ToggleSyncStatus
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleSyncStatus, window, cx| {
            let Some(indicator) = workspace
                .status_bar()
                .read(cx)
                .item_of_type::<SyncStatusIndicator>()
            else {
                return;
            };
            // Toggling builds the popover, which reads the indicator, so the
            // handle is taken out before the indicator could be mid-update.
            let popover_handle = indicator.read(cx).popover_handle.clone();
            popover_handle.toggle(window, cx);
        });
    })
    .detach();
}

/// The connectors in the order their rows are listed, so rows never jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Connector {
    Calendar,
    Gmail,
    Inbox,
    Readwise,
    Phone,
    Reminders,
    Computers,
}

impl Connector {
    pub fn name(self) -> &'static str {
        match self {
            Self::Calendar => "Calendar",
            Self::Gmail => "Gmail",
            Self::Inbox => "Inbox",
            Self::Readwise => "Readwise",
            Self::Phone => "Phone",
            Self::Reminders => "Reminders",
            Self::Computers => "Computers",
        }
    }
}

/// How much a connector's state needs the user, from nothing at all to a
/// sync that has stopped. Ordered so the worst one can be picked for the icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    #[default]
    None,
    /// Healthy, but something is waiting on the user (inbox items to triage).
    Waiting,
    /// The user can fix it: not connected yet, a missing heading or label.
    Warning,
    /// Sync has stopped: a failure or a lost sign-in.
    Error,
}

/// The named action a row's button runs. Every one is also in the command
/// palette, so no row is reachable only by mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    SyncCalendarNow,
    SyncGmailNow,
    SyncInboxNow,
    SyncReadwiseNow,
    SyncVaultNow,
    ConnectGoogleWorkspace,
    ConnectReadwise,
    ConnectPhone,
    EnableGmailArchive,
    AddPlannerHeading,
    ChoosePlannerHeading,
    OpenInbox,
    RunInboxAutoArchive,
    RefreshInboxPolicy,
    RetryReminders,
    ShowSyncStatus,
    ShowSecondVersions,
    AddOwnerAddress,
    JoinVault,
}

impl ActionKind {
    fn boxed(self) -> Box<dyn Action> {
        match self {
            Self::SyncCalendarNow => SyncCalendarNow.boxed_clone(),
            Self::SyncGmailNow => SyncGmailNow.boxed_clone(),
            Self::SyncInboxNow => SyncInboxNow.boxed_clone(),
            Self::SyncReadwiseNow => SyncReadwiseNow.boxed_clone(),
            Self::SyncVaultNow => SyncVaultNow.boxed_clone(),
            Self::ConnectGoogleWorkspace => ConnectGoogleWorkspace.boxed_clone(),
            Self::ConnectReadwise => ConnectReadwise.boxed_clone(),
            Self::ConnectPhone => ConnectPhone.boxed_clone(),
            Self::EnableGmailArchive => EnableGmailArchive.boxed_clone(),
            Self::AddPlannerHeading => AddPlannerHeading.boxed_clone(),
            Self::ChoosePlannerHeading => ChoosePlannerHeading.boxed_clone(),
            Self::OpenInbox => OpenInbox.boxed_clone(),
            Self::RunInboxAutoArchive => RunInboxAutoArchive.boxed_clone(),
            Self::RefreshInboxPolicy => RefreshInboxPolicy.boxed_clone(),
            Self::RetryReminders => RetryReminders.boxed_clone(),
            Self::ShowSyncStatus => ToggleSyncStatus.boxed_clone(),
            Self::ShowSecondVersions => ShowSecondVersions.boxed_clone(),
            Self::AddOwnerAddress => AddOwnerAddress.boxed_clone(),
            Self::JoinVault => JoinVault.boxed_clone(),
        }
    }

    /// A sync is something to watch from the popover; everything else takes
    /// the user somewhere (a sign-in, a prompt, a ritual), so the popover
    /// gets out of the way.
    fn keeps_popover_open(self) -> bool {
        matches!(
            self,
            Self::SyncCalendarNow
                | Self::SyncGmailNow
                | Self::SyncInboxNow
                | Self::SyncReadwiseNow
                | Self::SyncVaultNow
                | Self::RetryReminders
        )
    }
}

/// A row's button: an existing action under the label this state gives it
/// ("Retry" and "Sync now" are the same action).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorAction {
    pub label: SharedString,
    pub kind: ActionKind,
}

impl ConnectorAction {
    fn new(kind: ActionKind, label: &'static str) -> Self {
        Self {
            label: label.into(),
            kind,
        }
    }

    pub fn dispatch(&self, window: &mut Window, cx: &mut App) {
        window.dispatch_action(self.kind.boxed(), cx);
    }
}

/// What one connector's row says and offers, however it is rendered.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectorStatus {
    pub connector: Connector,
    /// The sentence after the connector's name: "synced 2m ago", "3 waiting".
    pub summary: SharedString,
    /// The tooltip: the error text, or what to do about a hold.
    pub detail: Option<SharedString>,
    pub attention: Attention,
    /// Mid-flight (connecting, importing a library): the icon spins.
    pub busy: bool,
    /// The first action is the primary one, run on `enter`.
    pub actions: Vec<ConnectorAction>,
}

impl ConnectorStatus {
    fn new(connector: Connector, summary: impl Into<SharedString>) -> Self {
        Self {
            connector,
            summary: summary.into(),
            detail: None,
            attention: Attention::None,
            busy: false,
            actions: Vec::new(),
        }
    }

    fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn attention(mut self, attention: Attention) -> Self {
        self.attention = attention;
        self
    }

    fn busy(mut self) -> Self {
        self.busy = true;
        self
    }

    fn action(mut self, kind: ActionKind, label: &'static str) -> Self {
        self.actions.push(ConnectorAction::new(kind, label));
        self
    }

    /// Whether the row belongs in its panel too, not only in the popover.
    pub fn needs_user(&self) -> bool {
        self.attention != Attention::None
    }

    pub fn primary_action(&self) -> Option<&ConnectorAction> {
        self.actions.first()
    }
}

/// The Calendar row (V8 §10.3, V26 §7.3). `None` without a config.
pub fn status_for_calendar(state: &SyncState) -> Option<ConnectorStatus> {
    let connector = Connector::Calendar;
    let sync_now = ActionKind::SyncCalendarNow;
    let connect = ActionKind::ConnectGoogleWorkspace;
    Some(match state {
        SyncState::NoConfig => return None,
        SyncState::NeverConnected => ConnectorStatus::new(connector, "not connected")
            .attention(Attention::Warning)
            .action(connect, "Connect Google Workspace"),
        SyncState::Connecting => ConnectorStatus::new(connector, "connecting…").busy(),
        SyncState::Idle => {
            ConnectorStatus::new(connector, "waiting for first sync").action(sync_now, "Sync now")
        }
        SyncState::Synced { at } => {
            ConnectorStatus::new(connector, format!("synced {}", format_ago(at.elapsed())))
                .action(sync_now, "Sync now")
        }
        // A structural hold is a question with an answer, so it comes with
        // the buttons that answer it; a plain wait clears on its own.
        SyncState::Holding { reason } => {
            let status = ConnectorStatus::new(connector, reason.summary());
            let status = match reason.detail() {
                Some(detail) => status.detail(detail),
                None => status,
            };
            match reason {
                HoldReason::Waiting(_) => status.action(sync_now, "Sync now"),
                HoldReason::NoPlannerHeading { .. } => status
                    .attention(Attention::Warning)
                    .action(ActionKind::AddPlannerHeading, "Add heading")
                    .action(ActionKind::ChoosePlannerHeading, "Use another…"),
                HoldReason::PlannerHeadingTooDeep { .. } => status
                    .attention(Attention::Warning)
                    .action(sync_now, "Sync now"),
            }
        }
        SyncState::Failing { error } => ConnectorStatus::new(connector, "sync failed")
            .detail(error.clone())
            .attention(Attention::Error)
            .action(sync_now, "Retry"),
        SyncState::Disconnected => ConnectorStatus::new(connector, "sign-in expired")
            .attention(Attention::Error)
            .action(connect, "Reconnect"),
        SyncState::RunsElsewhere { owner } => ConnectorStatus::new(connector, runs_on(owner)),
    })
}

/// The Gmail row (V9 §10.3, V15 §7.3, V53 §8). A Gmail hold always names a
/// label the user can create, so it is a warning rather than a wait. Gmail
/// archive speaks only while capture is connected: it can't run otherwise.
pub fn status_for_gmail(state: &SyncState, archive: &ArchiveStatus) -> Option<ConnectorStatus> {
    let status = status_for_gmail_capture(state)?;
    let connected = matches!(
        state,
        SyncState::Idle | SyncState::Synced { .. } | SyncState::Holding { .. }
    );
    if !connected {
        return Some(status);
    }
    let holding = matches!(state, SyncState::Holding { .. });
    let sync_now = ActionKind::SyncGmailNow;
    Some(match archive {
        ArchiveStatus::Off => status,
        // A capture hold is the bigger problem; the archive's fix still
        // gets a button.
        ArchiveStatus::NeedsPermission if holding => {
            status.action(ActionKind::EnableGmailArchive, "Allow archive")
        }
        ArchiveStatus::NeedsPermission => {
            ConnectorStatus::new(Connector::Gmail, "archive needs permission")
                .detail("Thock needs Google's permission to archive emails you file.")
                .attention(Attention::Warning)
                .action(ActionKind::EnableGmailArchive, "Allow")
        }
        ArchiveStatus::Failing { emails, error } => {
            let summary = match emails {
                0 => "couldn't record Gmail archive".to_string(),
                1 => "couldn't archive 1 email in Gmail".to_string(),
                emails => format!("couldn't archive {emails} emails in Gmail"),
            };
            ConnectorStatus::new(Connector::Gmail, summary)
                .detail(error.clone())
                .attention(Attention::Error)
                .action(sync_now, "Retry")
        }
        ArchiveStatus::Unreadable => {
            ConnectorStatus::new(Connector::Gmail, "gmail.toml's [archive] can't be read")
                .detail("Gmail archive is off until .thock/gmail.toml's [archive] is fixed.")
                .attention(Attention::Error)
                .action(sync_now, "Retry")
        }
        ArchiveStatus::Healthy if holding => status,
        ArchiveStatus::Healthy => ConnectorStatus {
            summary: format!("{} · archiving in Gmail", status.summary).into(),
            ..status
        },
    })
}

fn status_for_gmail_capture(state: &SyncState) -> Option<ConnectorStatus> {
    let connector = Connector::Gmail;
    let sync_now = ActionKind::SyncGmailNow;
    let connect = ActionKind::ConnectGoogleWorkspace;
    Some(match state {
        SyncState::NoConfig => return None,
        SyncState::NeverConnected => ConnectorStatus::new(connector, "not connected")
            .attention(Attention::Warning)
            .action(connect, "Connect Google Workspace"),
        SyncState::Connecting => ConnectorStatus::new(connector, "connecting…").busy(),
        SyncState::Idle => {
            ConnectorStatus::new(connector, "waiting for first check").action(sync_now, "Sync now")
        }
        SyncState::Synced { at } => {
            ConnectorStatus::new(connector, format!("checked {}", format_ago(at.elapsed())))
                .action(sync_now, "Sync now")
        }
        SyncState::Holding { reason } => ConnectorStatus::new(connector, reason.summary())
            .attention(Attention::Warning)
            .action(sync_now, "Sync now"),
        SyncState::Failing { error } => ConnectorStatus::new(connector, "sync failed")
            .detail(error.clone())
            .attention(Attention::Error)
            .action(sync_now, "Retry"),
        SyncState::Disconnected => ConnectorStatus::new(connector, "sign-in needed")
            .attention(Attention::Error)
            .action(connect, "Reconnect"),
        SyncState::RunsElsewhere { owner } => ConnectorStatus::new(connector, runs_on(owner)),
    })
}

/// The Inbox row (V13 §10.4, V41 §10). Items waiting open the Inbox view;
/// the ritual is its `shift-r`. When Gmail already offers the Google connect
/// button, this row only points at it, so the button shows once.
pub fn status_for_inbox(
    state: &SyncState,
    queue_depth: usize,
    gmail_offers_connect: bool,
) -> Option<ConnectorStatus> {
    let connector = Connector::Inbox;
    let sync_now = ActionKind::SyncInboxNow;
    let connect = ActionKind::ConnectGoogleWorkspace;
    Some(match state {
        SyncState::NoConfig => return None,
        SyncState::NeverConnected if gmail_offers_connect => {
            ConnectorStatus::new(connector, "via Google Workspace")
        }
        SyncState::NeverConnected => ConnectorStatus::new(connector, "not connected")
            .attention(Attention::Warning)
            .action(connect, "Connect Google Workspace"),
        SyncState::Connecting => ConnectorStatus::new(connector, "connecting…").busy(),
        SyncState::Idle => {
            ConnectorStatus::new(connector, "waiting for first check").action(sync_now, "Sync now")
        }
        SyncState::Synced { .. } if queue_depth == 0 => {
            ConnectorStatus::new(connector, "empty").action(sync_now, "Sync now")
        }
        SyncState::Synced { .. } => {
            ConnectorStatus::new(connector, format!("{queue_depth} waiting"))
                .attention(Attention::Waiting)
                .action(ActionKind::OpenInbox, "Open")
                .action(sync_now, "Sync now")
        }
        SyncState::Holding { reason } => ConnectorStatus::new(connector, reason.summary())
            .attention(Attention::Warning)
            .action(sync_now, "Sync now"),
        SyncState::Failing { error } => ConnectorStatus::new(connector, "sync failed")
            .detail(error.clone())
            .attention(Attention::Error)
            .action(sync_now, "Retry"),
        SyncState::Disconnected => ConnectorStatus::new(connector, "sign-in expired")
            .attention(Attention::Error)
            .action(connect, "Reconnect"),
        SyncState::RunsElsewhere { owner } => ConnectorStatus::new(connector, runs_on(owner)),
    })
}

/// What the Readwise row needs beyond the sync state.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadwiseExtras<'a> {
    pub importing_library: bool,
    pub last_landed: usize,
    pub config_error: Option<&'a SharedString>,
}

/// The Readwise row (V31 §8.5). A config problem replaces the sync state.
pub fn status_for_readwise(state: &SyncState, extras: ReadwiseExtras) -> Option<ConnectorStatus> {
    let connector = Connector::Readwise;
    let sync_now = ActionKind::SyncReadwiseNow;
    let connect = ActionKind::ConnectReadwise;
    if matches!(state, SyncState::NoConfig) {
        return None;
    }
    if let Some(error) = extras.config_error {
        return Some(
            ConnectorStatus::new(connector, error.clone())
                .detail("Fix it in .thock/readwise.toml.")
                .attention(Attention::Warning),
        );
    }
    Some(match state {
        SyncState::NoConfig => return None,
        SyncState::NeverConnected => ConnectorStatus::new(connector, "not connected")
            .attention(Attention::Warning)
            .action(connect, "Connect Readwise"),
        SyncState::Connecting => ConnectorStatus::new(connector, "connecting…").busy(),
        SyncState::Idle if extras.importing_library => {
            ConnectorStatus::new(connector, "importing your library…").busy()
        }
        SyncState::Idle => ConnectorStatus::new(connector, "checking…"),
        SyncState::Synced { at } => {
            let mut summary = format!("synced {}", format_ago(at.elapsed()));
            match extras.last_landed {
                0 => {}
                1 => summary.push_str(" · +1 highlight"),
                landed => summary.push_str(&format!(" · +{landed} highlights")),
            }
            ConnectorStatus::new(connector, summary).action(sync_now, "Sync now")
        }
        SyncState::Holding { reason } => ConnectorStatus::new(connector, reason.summary())
            .attention(Attention::Warning)
            .action(sync_now, "Sync now"),
        SyncState::Failing { error } => ConnectorStatus::new(connector, "sync failed")
            .detail(error.clone())
            .attention(Attention::Error)
            .action(sync_now, "Retry"),
        SyncState::Disconnected => ConnectorStatus::new(connector, "token rejected")
            .attention(Attention::Error)
            .action(connect, "Reconnect"),
        SyncState::RunsElsewhere { owner } => ConnectorStatus::new(connector, runs_on(owner)),
    })
}

/// What the phone row needs beyond the sync state.
#[derive(Clone, Copy, Debug, Default)]
pub struct PhoneExtras<'a> {
    /// Writes from the phone the desk has not applied yet.
    pub writes_pending: u64,
    pub skipped: &'a [SkippedFile],
    /// Files over the vault's quota, not uploaded.
    pub held_back: &'a [String],
    /// The open note whose unsaved text the phone's next write waits for.
    pub waiting_for: Option<&'a str>,
}

/// The phone row (V34 §10.1). `None` until Thock Plus is connected. Pairing
/// is opt-in, so a phone never paired is not a warning; one that was paired
/// and is gone is.
pub fn status_for_phone(state: &PhoneSyncState, extras: PhoneExtras) -> Option<ConnectorStatus> {
    let connector = Connector::Phone;
    let sync_now = ActionKind::SyncVaultNow;
    let connect = ActionKind::ConnectPhone;
    Some(match state {
        PhoneSyncState::Hidden => return None,
        PhoneSyncState::RunsElsewhere { owner } => ConnectorStatus::new(connector, runs_on(owner)),
        PhoneSyncState::Off => {
            ConnectorStatus::new(connector, "not connected").action(connect, "Connect phone")
        }
        PhoneSyncState::PhoneNotConnected => ConnectorStatus::new(connector, "not connected")
            .attention(Attention::Warning)
            .action(connect, "Connect phone"),
        PhoneSyncState::Starting => ConnectorStatus::new(connector, "connecting…").busy(),
        PhoneSyncState::Working => match extras.waiting_for {
            Some(path) => ConnectorStatus::new(connector, waiting_summary(path))
                .detail(waiting_detail(path))
                .busy(),
            None => ConnectorStatus::new(connector, "syncing…").busy(),
        },
        PhoneSyncState::Paused => ConnectorStatus::new(connector, "paused, renew Thock Plus")
            .attention(Attention::Warning),
        PhoneSyncState::UpToDate { at } => {
            let mut summary = match extras.waiting_for {
                Some(path) => waiting_summary(path),
                None => format!("up to date · {}", format_ago(at.elapsed())),
            };
            match extras.writes_pending {
                0 => {}
                1 => summary.push_str(" · 1 waiting from your phone"),
                pending => summary.push_str(&format!(" · {pending} waiting from your phone")),
            }
            let not_sent = extras.skipped.len() + extras.held_back.len();
            let status = match not_sent {
                0 => {
                    let status = ConnectorStatus::new(connector, summary);
                    match extras.waiting_for {
                        Some(path) => status.detail(waiting_detail(path)),
                        None => status,
                    }
                }
                not_sent => {
                    if not_sent == 1 {
                        summary.push_str(" · 1 file not sent");
                    } else {
                        summary.push_str(&format!(" · {not_sent} files not sent"));
                    }
                    let detail =
                        extras
                            .waiting_for
                            .map(waiting_detail)
                            .into_iter()
                            .chain(
                                extras
                                    .skipped
                                    .iter()
                                    .map(|file| format!("{}: {}", file.path, file.reason)),
                            )
                            .chain(extras.held_back.iter().map(|path| {
                                format!("{path}: held back, the vault is at its quota")
                            }))
                            .collect::<Vec<_>>()
                            .join("\n");
                    ConnectorStatus::new(connector, summary)
                        .detail(detail)
                        .attention(Attention::Warning)
                }
            };
            status.action(sync_now, "Sync now")
        }
        PhoneSyncState::Failing { error } => ConnectorStatus::new(connector, "sync failed")
            .detail(error.clone())
            .attention(Attention::Error)
            .action(sync_now, "Retry"),
    })
}

fn waiting_summary(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    format!("waiting for {}", name.strip_suffix(".md").unwrap_or(name))
}

fn waiting_detail(path: &str) -> String {
    format!("{path}: a change from your phone goes in once this note is saved")
}

/// How long a second version asks to be looked at outside the popover.
const SECOND_VERSION_IS_NEW: Duration = Duration::from_secs(24 * 60 * 60);

/// What the computers row is made from.
#[derive(Debug, Default)]
pub struct ComputersState<'a> {
    /// The computers that edit the vault this one owns.
    pub computers: &'a [ComputerView],
    /// Why none of them can reach this one, if that is so.
    pub unreachable: Option<&'a str>,
    /// What went wrong last with a computer's change or the vault's record.
    pub failure: Option<String>,
    /// Why the Thock Agent is not on or off yet where the person chose that.
    pub agent_problem: Option<String>,
    /// The open note whose unsaved text a computer's change waits for.
    pub waiting_for: Option<&'a str>,
    pub new_second_versions: usize,
    /// The sentence about this vault's files having been restored or rebuilt.
    pub restored: Option<String>,
    /// The former owner whose history isn't here yet.
    pub history_from: Option<String>,
}

/// The row of the person's other computers (V65 §9.3). `None` when there is
/// nothing to say.
pub fn status_for_computers(state: ComputersState) -> Option<ConnectorStatus> {
    let connector = Connector::Computers;
    if let Some(error) = state.unreachable {
        return Some(
            ConnectorStatus::new(connector, "can't reach this one")
                .detail(error.to_string())
                .attention(Attention::Error),
        );
    }
    if let Some(failure) = state.failure {
        return Some(
            ConnectorStatus::new(connector, "a change couldn't be saved")
                .detail(failure)
                .attention(Attention::Error),
        );
    }
    if state.new_second_versions > 0 {
        return Some(status_for_second_versions(
            state.new_second_versions,
            state.restored,
        ));
    }
    if let Some(path) = state.waiting_for {
        return Some(
            ConnectorStatus::new(connector, waiting_summary(path))
                .detail(format!(
                    "{path}: a change from another computer goes in once this note is saved"
                ))
                .busy(),
        );
    }
    if let Some(restored) = state.restored {
        return Some(ConnectorStatus::new(connector, "restored or rebuilt").detail(restored));
    }
    // Also when the last computer is gone: its use may not have ended yet.
    if let Some(problem) = state.agent_problem {
        return Some(
            ConnectorStatus::new(connector, "the Thock Agent needs another try")
                .detail(problem)
                .attention(Attention::Warning),
        );
    }
    if let Some(former) = state.history_from {
        return Some(
            ConnectorStatus::new(connector, "earlier history on its way")
                .detail(history_to_come(&former)),
        );
    }
    let connected = state
        .computers
        .iter()
        .filter(|computer| computer.is_open)
        .count();
    let summary = match (state.computers.len(), connected) {
        (0, _) => return None,
        (_, 0) => "none connected".to_string(),
        (_, connected) => format!("{connected} connected"),
    };
    Some(ConnectorStatus::new(connector, summary))
}

/// What a new owner lacks until the former one has sent it (V65 §11.1).
pub(crate) fn history_to_come(former: &str) -> String {
    format!(
        "Until the history from {former} is here, time-travel reaches back only to the day this \
         computer joined."
    )
}

/// The row while the vault moves to another computer (V65 §11.1).
fn status_for_move(status: Option<&handover::Status>) -> ConnectorStatus {
    let row = |to: &str| {
        ConnectorStatus::new(
            Connector::Computers,
            format!("this vault is moving to {to}"),
        )
        .busy()
    };
    match status {
        Some(handover::Status::Moving { to, stage, detail }) => {
            let title = stage.title(to);
            row(to).detail(match detail {
                Some(detail) => format!("{title}: {detail}"),
                None => title,
            })
        }
        _ => row("another computer"),
    }
}

fn status_for_second_versions(count: usize, restored: Option<String>) -> ConnectorStatus {
    let summary = match count {
        1 => "a note has a second version".to_string(),
        count => format!("{count} notes have a second version"),
    };
    let detail = restored.unwrap_or_else(|| {
        "The same note was edited on two computers at once. Both texts are kept.".to_string()
    });
    ConnectorStatus::new(Connector::Computers, summary)
        .detail(detail)
        .attention(Attention::Warning)
        .action(ActionKind::ShowSecondVersions, "Show")
}

/// How long changes can wait before the person hears of it (V65 §9.3).
const WAITS_TOO_LONG: chrono::TimeDelta = chrono::TimeDelta::days(1);

/// The row on a computer that edits a copy (V65 §9.3).
pub fn status_for_copy(
    copy: &CopyStatus,
    new_second_versions: usize,
    now: chrono::DateTime<chrono::Utc>,
) -> ConnectorStatus {
    let row = ConnectorStatus::new(Connector::Computers, copy_detail(copy, now));
    let restored = copy
        .restored
        .as_ref()
        .map(|restored| restored.on_a_copy(&copy.owner));
    if copy.problem.is_some() {
        return row
            .attention(Attention::Error)
            .action(ActionKind::JoinVault, "Connect again");
    }
    if let Some(refusal) = &copy.refusal {
        return ConnectorStatus::new(Connector::Computers, format!("{} said no", copy.owner))
            .detail(refusal.clone())
            .attention(Attention::Error)
            .action(ActionKind::JoinVault, "Connect again")
            .action(ActionKind::AddOwnerAddress, "Add an address");
    }
    let listed = |files: &[(String, SharedString)]| {
        let lines: Vec<String> = files
            .iter()
            .take(MAX_LISTED)
            .map(|(path, sentence)| format!("{path}: {sentence}"))
            .collect();
        lines.join("\n")
    };
    if !copy.refused.is_empty() {
        let summary = match copy.refused.len() {
            1 => "1 file could not be sent".to_string(),
            count => format!("{count} files could not be sent"),
        };
        return ConnectorStatus::new(Connector::Computers, summary)
            .detail(listed(&copy.refused))
            .attention(Attention::Warning);
    }
    if new_second_versions > 0 {
        return status_for_second_versions(new_second_versions, restored);
    }
    if !copy.not_placed.is_empty() {
        let summary = match copy.not_placed.len() {
            1 => format!("1 file of {} can't be put here", copy.owner),
            count => format!("{count} files of {} can't be put here", copy.owner),
        };
        return ConnectorStatus::new(Connector::Computers, summary)
            .detail(listed(&copy.not_placed))
            .attention(Attention::Warning);
    }
    let waits_too_long = copy
        .oldest_waiting
        .is_some_and(|oldest| now - oldest > WAITS_TOO_LONG);
    let row = row.attention(if waits_too_long {
        Attention::Warning
    } else {
        Attention::None
    });
    if !copy.is_connected && !copy.is_looking {
        let row = match copy.silent_port {
            Some(port) => row.detail(format!(
                "Check that Thock is open on {owner}, that both computers are on the same \
                 network, and that the firewall of {owner} lets this computer in on port {port}.",
                owner = copy.owner
            )),
            None => row,
        };
        return row.action(ActionKind::AddOwnerAddress, "Add an address");
    }
    match restored {
        Some(restored) => ConnectorStatus::new(Connector::Computers, "restored or rebuilt")
            .detail(restored)
            .attention(row.attention),
        None if copy.is_connected && copy.waiting + copy.arriving > 0 => row.busy(),
        None => row,
    }
}

/// How many files a tooltip names.
const MAX_LISTED: usize = 10;

/// How a copy stands, in a few words.
pub(crate) fn copy_detail(copy: &CopyStatus, now: chrono::DateTime<chrono::Utc>) -> String {
    if let Some(sentence) = copy.problem.as_ref().or(copy.refusal.as_ref()) {
        return sentence.to_string();
    }
    let changes = match copy.waiting {
        1 => "1 change".to_string(),
        count => format!("{count} changes"),
    };
    if copy.is_connected {
        return match (copy.waiting, copy.arriving, copy.refused.len()) {
            (0, 0, 0) => "up to date".to_string(),
            (0, 0, 1) => "1 file could not be sent".to_string(),
            (0, 0, count) => format!("{count} files could not be sent"),
            (0, 1, _) => "getting 1 file".to_string(),
            (0, count, _) => format!("getting {count} files"),
            _ => format!("sending {changes}"),
        };
    }
    let owner = &copy.owner;
    let kept = match copy.waiting {
        0 => "your changes are kept here".to_string(),
        1 => "1 change is kept here".to_string(),
        _ => format!("{changes} are kept here"),
    };
    if copy.is_looking {
        return format!("looking for {owner}; {kept}");
    }
    let since = copy
        .last_connected
        .map(|last| format!(" since {}", day_or_time(last, now)))
        .unwrap_or_default();
    match copy.silent_port {
        Some(port) => format!(
            "{owner} hasn't answered on port {port}{since}: check that it is on and that its \
             firewall lets this computer in; {kept}"
        ),
        None => format!("{owner} not found{since}; {kept}"),
    }
}

/// `14:05` today, then `yesterday`, then `28 Dec`.
fn day_or_time(time: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let time = time.with_timezone(&chrono::Local);
    let today = now.with_timezone(&chrono::Local).date_naive();
    match (today - time.date_naive()).num_days() {
        ..=0 => time.format("%H:%M").to_string(),
        1 => "yesterday".to_string(),
        _ => time.format("%-d %b").to_string(),
    }
}

/// Whether a computer is connected, or when it last was.
pub(crate) fn computer_detail(
    computer: &ComputerView,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let called = chrono::DateTime::parse_from_rfc3339(&computer.last_called).ok();
    let seen = match called.and_then(|called| now.signed_duration_since(called).to_std().ok()) {
        _ if computer.is_open => "connected".to_string(),
        Some(ago) => format!("last seen {}", format_ago(ago)),
        None => "not seen yet".to_string(),
    };
    if computer.agent.is_allowed() {
        format!("{seen}, may use the Thock Agent")
    } else {
        seen
    }
}

/// The Reminders row (V45 §6.1): only while a write has failed.
pub fn status_for_reminders(status: &ReminderStatus) -> Option<ConnectorStatus> {
    match status {
        ReminderStatus::Idle => None,
        ReminderStatus::Failing { error } => Some(
            ConnectorStatus::new(Connector::Reminders, "couldn't save a change")
                .detail(error.clone())
                .attention(Attention::Error)
                .action(ActionKind::RetryReminders, "Retry"),
        ),
    }
}

/// The Reminders row while today's day section is on hold (V45 §7.2): the
/// same answers calendar sync's hold offers.
pub fn status_for_reminder_day(hold: &DayHold) -> ConnectorStatus {
    match hold {
        DayHold::NoPlannerHeading { heading } => {
            ConnectorStatus::new(Connector::Reminders, format!("waiting for “{heading}”"))
                .detail(format!(
                    "Today's note has no “{heading}” heading, so today's reminders can't be \
                     listed under it."
                ))
                .attention(Attention::Warning)
                .action(ActionKind::AddPlannerHeading, "Add heading")
                .action(ActionKind::ChoosePlannerHeading, "Use another…")
        }
        DayHold::PlannerHeadingTooDeep { heading } => {
            ConnectorStatus::new(Connector::Reminders, format!("“{heading}” is too deep"))
                .detail(format!(
                    "“{heading}” is a level-6 heading, so today's reminders have no room for \
                     a section under it."
                ))
                .attention(Attention::Warning)
                .action(ActionKind::ChoosePlannerHeading, "Use another…")
        }
    }
}

/// The Reminders row: a failed write of the index or of a day section
/// first, then today's hold.
pub fn reminder_day_status(service: &ReminderService, cx: &App) -> Option<ConnectorStatus> {
    match service.role(cx) {
        Some(VaultRole::Editor { owner }) => {
            return Some(ConnectorStatus::new(Connector::Reminders, runs_on(&owner)));
        }
        // The other Thock shows what is wrong with them.
        Some(VaultRole::Viewer) => return None,
        _ => {}
    }
    status_for_reminders(service.status()).or_else(|| {
        let day_sync = service.day_sync()?.read(cx);
        match day_sync.failure() {
            Some(error) => status_for_reminders(&ReminderStatus::Failing {
                error: error.clone(),
            }),
            None => day_sync.hold().map(status_for_reminder_day),
        }
    })
}

pub fn calendar_status(service: &CalendarService) -> Option<ConnectorStatus> {
    status_for_calendar(service.state())
}

pub fn gmail_status(service: &GmailService) -> Option<ConnectorStatus> {
    status_for_gmail(service.state(), &service.archive_status())
}

pub fn inbox_status(
    service: &InboxService,
    gmail: Option<&GmailService>,
    cx: &App,
) -> Option<ConnectorStatus> {
    let gmail_offers_connect =
        gmail.is_some_and(|gmail| matches!(gmail.state(), SyncState::NeverConnected));
    let status = status_for_inbox(service.state(), service.queue_depth(), gmail_offers_connect)?;
    if matches!(service.state(), SyncState::RunsElsewhere { .. }) {
        return Some(status);
    }
    let status = with_suggestion_report(
        status,
        service.month_cost(),
        service.decision_report().summary(),
    );
    Some(with_auto_archive(
        status,
        &service.auto_archive_status(cx),
        chrono::Local::now().date_naive(),
    ))
}

/// The morning run's line on the Inbox row (V57 §9): what it filed today, or
/// why it is waiting or stopped, with the fix as the row's first action.
fn with_auto_archive(
    mut status: ConnectorStatus,
    run: &RunStatus,
    today: chrono::NaiveDate,
) -> ConnectorStatus {
    let Some(line) = popover_line(run, today) else {
        return status;
    };
    status.summary = format!("{} · {line}", status.summary).into();
    let fix = match run {
        RunStatus::WaitingForPolicy => Some(ConnectorAction::new(
            ActionKind::RefreshInboxPolicy,
            "Refresh",
        )),
        RunStatus::Stopped {
            reason, retryable, ..
        } => {
            let detail = match status.detail.take() {
                Some(detail) => format!("Auto-archive stopped: {reason}\n{detail}"),
                None => format!("Auto-archive stopped: {reason}"),
            };
            status.detail = Some(detail.into());
            // Without a grant or allowance Retry can't work, so none is shown.
            retryable.then(|| ConnectorAction::new(ActionKind::RunInboxAutoArchive, "Retry"))
        }
        _ => None,
    };
    if let Some(fix) = fix {
        status.actions.insert(0, fix);
        status.attention = status.attention.max(Attention::Warning);
    }
    status
}

/// What the suggestions cost this month, on the row, and how often they were
/// taken, in its tooltip (V41 §7.5, §7.6). Nothing changes without a record.
fn with_suggestion_report(
    mut status: ConnectorStatus,
    month_cost: f64,
    report: Option<String>,
) -> ConnectorStatus {
    if month_cost > 0.0 {
        status.summary = format!(
            "{} · {} this month",
            status.summary,
            format_cost(month_cost)
        )
        .into();
    }
    if let Some(report) = report {
        status.detail = Some(format!("Inbox suggestion report: {report}").into());
    }
    status
}

pub fn readwise_status(service: &ReadwiseService) -> Option<ConnectorStatus> {
    status_for_readwise(
        service.state(),
        ReadwiseExtras {
            importing_library: service.importing_library(),
            last_landed: service.last_landed(),
            config_error: service.config_error(),
        },
    )
}

pub fn phone_status(service: &VaultSyncService) -> Option<ConnectorStatus> {
    status_for_phone(
        service.status(),
        PhoneExtras {
            writes_pending: service.info().map_or(0, |info| info.writes.pending),
            skipped: service.skipped(),
            held_back: service.held_back(),
            waiting_for: service.waiting_for(),
        },
    )
}

/// The rows a panel keeps at its top: only the ones the user has to act on.
pub fn inline_statuses(
    statuses: impl IntoIterator<Item = Option<ConnectorStatus>>,
) -> Vec<ConnectorStatus> {
    statuses
        .into_iter()
        .flatten()
        .filter(ConnectorStatus::needs_user)
        .collect()
}

pub fn worst_attention(statuses: &[ConnectorStatus]) -> Attention {
    statuses
        .iter()
        .map(|status| status.attention)
        .max()
        .unwrap_or_default()
}

/// What the status-bar icon says without opening anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glance {
    pub attention: Attention,
    pub busy: bool,
    /// "All synced", or the first connector that needs the user.
    pub tooltip: SharedString,
}

impl Glance {
    /// `None` when no connector is configured, which hides the icon.
    pub fn from_statuses(statuses: &[ConnectorStatus]) -> Option<Self> {
        if statuses.is_empty() {
            return None;
        }
        let tooltip = statuses
            .iter()
            .find(|status| status.needs_user())
            .map(|status| format!("{} · {}", status.connector.name(), status.summary).into())
            .unwrap_or_else(|| "All synced".into());
        Some(Self {
            attention: worst_attention(statuses),
            busy: statuses.iter().any(|status| status.busy),
            tooltip,
        })
    }
}

pub(crate) fn format_ago(elapsed: Duration) -> String {
    let minutes = elapsed.as_secs() / 60;
    match minutes {
        0 => "just now".to_string(),
        1..=59 => format!("{minutes}m ago"),
        _ => format!("{}h ago", minutes / 60),
    }
}

/// Where a popover row stands relative to the keyboard cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowPlacement {
    pub selected: bool,
    pub selected_action: usize,
}

type RunAction = Rc<dyn Fn(&ConnectorAction, &mut Window, &mut App)>;

fn attention_color(attention: Attention) -> Color {
    match attention {
        Attention::None => Color::Muted,
        Attention::Waiting => Color::Accent,
        Attention::Warning => Color::Warning,
        Attention::Error => Color::Error,
    }
}

/// What a panel says at its top about the connectors that need the user:
/// one line however many there are, so a broken sign-in never pushes the
/// panel's own content down a row per connector.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineBanner {
    pub text: SharedString,
    /// The tooltip: each connector's own sentence and detail.
    pub detail: Option<SharedString>,
    pub attention: Attention,
    /// The connector's actions, or for several the fix they share, or the
    /// popover that lists them all.
    pub actions: Vec<ConnectorAction>,
}

impl InlineBanner {
    /// `None` when nothing needs the user.
    pub fn from_statuses(statuses: &[ConnectorStatus]) -> Option<Self> {
        let statuses: Vec<&ConnectorStatus> = statuses
            .iter()
            .filter(|status| status.needs_user())
            .collect();
        match statuses.as_slice() {
            [] => None,
            [status] => Some(Self {
                text: format!("{} · {}", status.connector.name(), status.summary).into(),
                detail: status.detail.clone(),
                attention: status.attention,
                actions: status.actions.clone(),
            }),
            [first, .., last] => {
                let names: Vec<&str> = statuses
                    .iter()
                    .map(|status| status.connector.name())
                    .collect();
                let (head, _) = names.split_at(names.len() - 1);
                let text = format!("{} and {} need you", head.join(", "), last.connector.name());
                let detail = statuses
                    .iter()
                    .map(|status| {
                        let line = format!("{} · {}", status.connector.name(), status.summary);
                        match &status.detail {
                            Some(detail) => format!("{line}: {detail}"),
                            None => line,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let shared = first.primary_action().filter(|primary| {
                    statuses.iter().all(|status| {
                        status
                            .primary_action()
                            .is_some_and(|action| action.kind == primary.kind)
                    })
                });
                let action = match shared {
                    Some(action) => action.clone(),
                    None => ConnectorAction::new(ActionKind::ShowSyncStatus, "Review"),
                };
                Some(Self {
                    text: text.into(),
                    detail: Some(detail.into()),
                    attention: statuses
                        .iter()
                        .map(|status| status.attention)
                        .max()
                        .unwrap_or_default(),
                    actions: vec![action],
                })
            }
        }
    }
}

/// A panel's banner for the connectors that need the user (V32 §4.2):
/// a quiet line in the panel's own surface, the state carried by a small
/// warning mark rather than a red sentence. Its fix is a small outlined
/// button, so it reads as an action beside the muted text. The outline
/// takes the keycaps' placeholder ink, since the theme's soft rule all but
/// disappears on the dark dock. The text
/// truncates before the buttons do, so an action is never cut off at the
/// window's edge.
pub fn render_inline_banner(statuses: &[ConnectorStatus], cx: &App) -> Option<AnyElement> {
    let banner = InlineBanner::from_statuses(statuses)?;
    let mark = match banner.attention {
        Attention::Waiting => Color::Accent,
        _ => Color::Warning,
    };
    let text = div()
        .id("thock-sync-banner-text")
        .flex_1()
        .min_w_0()
        .child(
            Label::new(banner.text.clone())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(),
        )
        .tooltip(Tooltip::text(banner.detail.unwrap_or(banner.text)));
    let outline = cx.theme().colors().text_placeholder;
    let buttons = banner
        .actions
        .into_iter()
        .enumerate()
        .map(|(index, action)| {
            Button::new(
                SharedString::from(format!("thock-sync-banner-action-{index}")),
                action.label.clone(),
            )
            .style(ButtonStyle::OutlinedCustom(outline))
            .size(ButtonSize::Compact)
            .label_size(LabelSize::Small)
            .on_click(move |_, window, cx| action.dispatch(window, cx))
        });
    Some(
        // The Backlog's rows' vertical padding, so the banner isn't wedged
        // under the tabs; `h_flex` centres the button on the text.
        h_flex()
            .px_2()
            .py_1()
            .gap_1p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::XSmall)
                    .color(mark),
            )
            .child(text)
            .child(h_flex().flex_none().gap_1().children(buttons))
            .into_any_element(),
    )
}

/// One connector's row in the popover. `run` is what a button does with
/// its action, so the popover can close itself after.
pub fn render_connector_row(
    status: &ConnectorStatus,
    placement: RowPlacement,
    run: RunAction,
    cx: &App,
) -> AnyElement {
    let name = status.connector.name();
    let color = attention_color(status.attention);
    let selected_action = placement.selected.then_some(placement.selected_action);
    let summary = Label::new(status.summary.clone())
        .size(LabelSize::Small)
        .color(color);
    let summary = match &status.detail {
        Some(detail) => div()
            .id(SharedString::from(format!("thock-sync-{name}-summary")))
            .child(summary)
            .tooltip(Tooltip::text(detail.clone()))
            .into_any_element(),
        None => summary.into_any_element(),
    };
    let buttons = status.actions.iter().enumerate().map(|(index, action)| {
        let run = run.clone();
        let action = action.clone();
        Button::new(
            SharedString::from(format!("thock-sync-{name}-action-{index}")),
            action.label.clone(),
        )
        .label_size(LabelSize::Small)
        .toggle_state(selected_action == Some(index))
        .on_click(move |_, window, cx| run(&action, window, cx))
    });
    h_flex()
        .px_2()
        .py_1()
        .gap_2()
        .rounded_sm()
        .when(placement.selected, |this| {
            this.bg(cx.theme().colors().element_selected)
        })
        .child(
            div()
                .w(px(72.))
                .flex_none()
                .child(Label::new(name).size(LabelSize::Small)),
        )
        .child(div().flex_1().min_w_0().child(summary))
        .child(h_flex().flex_none().gap_1().children(buttons))
        .into_any_element()
}

/// The status-bar item: hidden until a connector has a config, then an icon
/// that spins while something is in flight and carries a dot for the worst
/// attention. Clicking it (or `thock::ToggleSyncStatus`) opens the popover.
pub struct SyncStatusIndicator {
    project: Entity<Project>,
    calendar: Option<Entity<CalendarService>>,
    gmail: Option<Entity<GmailService>>,
    inbox: Option<Entity<InboxService>>,
    readwise: Option<Entity<ReadwiseService>>,
    phone: Option<Entity<VaultSyncService>>,
    reminders: Option<Entity<ReminderService>>,
    computers: Option<Entity<ComputerService>>,
    second_versions: RefCell<FoundSecondVersions>,
    popover_handle: PopoverMenuHandle<SyncStatusPopover>,
    _subscriptions: Vec<Subscription>,
}

/// The second versions found last. Looking for them walks every file of the
/// vault, and the status bar renders with every frame.
#[derive(Default)]
struct FoundSecondVersions {
    /// Which state of the folders they were found in.
    seen: Option<Vec<(WorktreeId, usize, usize, usize)>>,
    found: Rc<Vec<SecondVersion>>,
}

impl SyncStatusIndicator {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        Self::for_project(workspace.project().clone(), cx)
    }

    pub fn for_project(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let project_subscription = cx.subscribe(&project, |this, _, event, cx| {
            if matches!(
                event,
                project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeRemoved(_)
                    | project::Event::WorktreeUpdatedEntries(..)
            ) {
                this.resolve_services(cx);
                cx.notify();
            }
        });
        let mut this = Self {
            project,
            calendar: None,
            gmail: None,
            inbox: None,
            readwise: None,
            phone: None,
            reminders: None,
            computers: None,
            second_versions: RefCell::default(),
            popover_handle: PopoverMenuHandle::default(),
            _subscriptions: vec![project_subscription],
        };
        this.resolve_services(cx);
        this
    }

    /// The services are created by their own workspace observers, which run
    /// after the status bar is built, so missing ones are looked up again on
    /// every later trigger until all of them are found.
    fn resolve_services(&mut self, cx: &mut Context<Self>) {
        let project = self.project.clone();
        Self::resolve(
            &mut self.calendar,
            calendar_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.gmail,
            gmail_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.inbox,
            inbox_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.readwise,
            readwise_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.phone,
            vault_sync::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.reminders,
            reminder_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
        Self::resolve(
            &mut self.computers,
            computer_service::service_for_project(&project, cx),
            &mut self._subscriptions,
            cx,
        );
    }

    fn resolve<T: 'static>(
        slot: &mut Option<Entity<T>>,
        found: Option<Entity<T>>,
        subscriptions: &mut Vec<Subscription>,
        cx: &mut Context<Self>,
    ) {
        if slot.is_some() {
            return;
        }
        if let Some(service) = found {
            subscriptions.push(cx.observe(&service, |_, _, cx| cx.notify()));
            *slot = Some(service);
        }
    }

    /// Every configured connector's row, in display order.
    pub fn statuses(&self, cx: &App) -> Vec<ConnectorStatus> {
        let gmail = self.gmail.as_ref().map(|service| service.read(cx));
        let mut statuses = Vec::new();
        statuses.extend(
            self.calendar
                .as_ref()
                .and_then(|service| calendar_status(service.read(cx))),
        );
        statuses.extend(gmail.and_then(gmail_status));
        statuses.extend(
            self.inbox
                .as_ref()
                .and_then(|service| inbox_status(service.read(cx), gmail, cx)),
        );
        statuses.extend(
            self.readwise
                .as_ref()
                .and_then(|service| readwise_status(service.read(cx))),
        );
        statuses.extend(
            self.phone
                .as_ref()
                .and_then(|service| phone_status(service.read(cx))),
        );
        statuses.extend(
            self.reminders
                .as_ref()
                .and_then(|service| reminder_day_status(service.read(cx), cx)),
        );
        statuses.extend(self.computers_status(cx));
        statuses
    }

    fn second_versions(&self, cx: &App) -> Rc<Vec<SecondVersion>> {
        let now = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (
                    worktree.id(),
                    worktree.scan_id(),
                    worktree.completed_scan_id(),
                    worktree.file_count(),
                )
            })
            .collect();
        let mut last = self.second_versions.borrow_mut();
        if last.seen.as_ref() != Some(&now) {
            last.found = Rc::new(second_versions(&self.project, cx));
            last.seen = Some(now);
        }
        last.found.clone()
    }

    fn computers_status(&self, cx: &App) -> Option<ConnectorStatus> {
        if !computer_service::is_switched_on(cx) {
            return None;
        }
        if vault_role::is_viewer(&self.project, cx) {
            return Some(
                ConnectorStatus::new(
                    Connector::Computers,
                    "another Thock on this computer does the syncing",
                )
                .detail("What you change here is saved in the vault as always."),
            );
        }
        if vault_role::is_unreadable(&self.project, cx) {
            return Some(
                ConnectorStatus::new(
                    Connector::Computers,
                    "whose vault this is can't be read, so nothing is synced",
                )
                .detail(format!(
                    "{} is damaged. Your notes are as they were.",
                    vault_sync::STATE_FILE
                ))
                .attention(Attention::Error),
            );
        }
        let service = self.computers.as_ref()?.read(cx);
        if vault_role::not_here(&self.project, cx) == Some(NotHere::HandingOver) {
            let handover = handover::for_project(&self.project, cx);
            let status = handover
                .as_ref()
                .and_then(|handover| handover.read(cx).status());
            return Some(status_for_move(status));
        }
        let is_owner = vault_role::runs_here(&self.project, cx);
        if !is_owner {
            return self.copy_status(cx);
        }
        let computers = service.computers();
        let owner = owner_sync::for_project(&self.project, cx);
        let now = std::time::SystemTime::now();
        let new_second_versions = if computers.is_empty() {
            0
        } else {
            self.second_versions(cx)
                .iter()
                .filter_map(|version| now.duration_since(version.changed_at?).ok())
                .filter(|age| *age < SECOND_VERSION_IS_NEW)
                .count()
        };
        status_for_computers(ComputersState {
            computers: &computers,
            unreachable: match service.listener_state() {
                ListenerState::Failed(error) => Some(error),
                _ => None,
            },
            failure: owner.as_ref().and_then(|owner| owner.read(cx).failure()),
            agent_problem: service.agent_problem().map(Into::into),
            waiting_for: owner
                .as_ref()
                .and_then(|owner| owner.read(cx).waiting_for()),
            new_second_versions,
            restored: owner
                .as_ref()
                .and_then(|owner| owner.read(cx).restored(chrono::Utc::now()))
                .map(|restored| restored.on_the_owner()),
            history_from: handover::histories_to_come(service).pop_first(),
        })
    }

    fn copy_status(&self, cx: &App) -> Option<ConnectorStatus> {
        let now = chrono::Utc::now();
        // Joining again is refused until this is over.
        if let Some(problem) = editor_sync::problem_of_taking(&self.project, cx) {
            return Some(
                ConnectorStatus::new(Connector::Computers, "this vault can't move here yet")
                    .detail(problem)
                    .attention(Attention::Error),
            );
        }
        let Some(copy) = editor_sync::for_project(&self.project, cx) else {
            let problem = editor_sync::problem_of_project(&self.project, cx)?;
            return Some(
                ConnectorStatus::new(Connector::Computers, problem)
                    .attention(Attention::Error)
                    .action(ActionKind::JoinVault, "Connect again"),
            );
        };
        // By the time in the name: a file of the owner's is new here even when
        // it is old.
        let new_second_versions = self
            .second_versions(cx)
            .iter()
            .filter_map(|version| (now - version.name.made_at.and_utc()).to_std().ok())
            .filter(|age| *age < SECOND_VERSION_IS_NEW)
            .count();
        let status = copy.read(cx).status(now);
        Some(status_for_copy(&status, new_second_versions, now))
    }

    /// The vault's computers, each with a few words about it: the owner first.
    /// Empty while only this one edits the vault.
    pub fn computers(&self, cx: &App) -> Vec<(String, String)> {
        let Some(service) = &self.computers else {
            return Vec::new();
        };
        if !computer_service::is_switched_on(cx) {
            return Vec::new();
        }
        let service = service.read(cx);
        let this_one = service.name().to_string();
        match vault_role::not_here(&self.project, cx) {
            Some(NotHere::NotKnownYet | NotHere::AnotherThock) => Vec::new(),
            Some(NotHere::RunsOn(owner)) => {
                let now = chrono::Utc::now();
                let this_computer = match editor_sync::for_project(&self.project, cx) {
                    Some(copy) => {
                        let status = copy.read(cx).status(now);
                        format!("this computer · {}", copy_detail(&status, now))
                    }
                    None => "this computer".to_string(),
                };
                vec![
                    (owner.to_string(), "owner".to_string()),
                    (this_one, this_computer),
                ]
            }
            None | Some(NotHere::HandingOver) => {
                let now = chrono::Utc::now();
                let others = service.computers();
                if others.is_empty() {
                    return Vec::new();
                }
                std::iter::once((this_one, "owner · this computer".to_string()))
                    .chain(others.into_iter().map(|computer| {
                        let detail = computer_detail(&computer, now);
                        (computer.name, detail)
                    }))
                    .collect()
            }
        }
    }

    pub fn glance(&self, cx: &App) -> Option<Glance> {
        Glance::from_statuses(&self.statuses(cx))
    }

    fn dot(attention: Attention) -> Option<Indicator> {
        match attention {
            Attention::None => None,
            attention => Some(Indicator::dot().color(attention_color(attention))),
        }
    }
}

impl Render for SyncStatusIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.resolve_services(cx);
        let Some(glance) = self.glance(cx) else {
            return div().hidden().into_any_element();
        };
        let icon = Icon::new(IconName::ArrowCircle)
            .size(IconSize::Small)
            .color(Color::Muted);
        let icon = if glance.busy {
            icon.with_rotate_animation(2).into_any_element()
        } else {
            IconWithIndicator::new(icon, Self::dot(glance.attention))
                .indicator_border_color(Some(cx.theme().colors().status_bar_background))
                .into_any_element()
        };
        let indicator = cx.weak_entity();
        let tooltip = glance.tooltip;
        div()
            .child(
                PopoverMenu::new("thock-sync-status")
                    .menu(move |window, cx| {
                        let indicator = indicator.upgrade()?;
                        Some(cx.new(|cx| SyncStatusPopover::new(indicator, window, cx)))
                    })
                    .anchor(Anchor::BottomRight)
                    .with_handle(self.popover_handle.clone())
                    .trigger_with_tooltip(
                        ButtonLike::new("thock-sync-status-button").child(icon),
                        move |_window, cx| {
                            Tooltip::for_action(tooltip.clone(), &ToggleSyncStatus, cx)
                        },
                    ),
            )
            .into_any_element()
    }
}

impl StatusItemView for SyncStatusIndicator {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolve_services(cx);
    }

    /// The icon already hides itself whenever no connector is configured.
    fn hide_setting(&self, _cx: &App) -> Option<HideStatusItem> {
        None
    }
}

/// The popover under the icon: one row per configured connector, with a
/// keyboard cursor that follows a connector rather than a position, so a
/// row appearing above it doesn't move it onto a different connector.
pub struct SyncStatusPopover {
    indicator: Entity<SyncStatusIndicator>,
    focus_handle: FocusHandle,
    selected: Option<Connector>,
    selected_action: usize,
    _subscriptions: Vec<Subscription>,
    _relative_time_refresh: Task<()>,
}

impl SyncStatusPopover {
    pub fn new(
        indicator: Entity<SyncStatusIndicator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.observe(&indicator, |_, _, cx| cx.notify()),
            cx.on_focus_out(&focus_handle, window, |_, _, _, cx| {
                cx.emit(DismissEvent);
            }),
        ];
        let relative_time_refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RELATIVE_TIME_REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            indicator,
            focus_handle,
            selected: None,
            selected_action: 0,
            _subscriptions: subscriptions,
            _relative_time_refresh: relative_time_refresh,
        }
    }

    fn statuses(&self, cx: &App) -> Vec<ConnectorStatus> {
        self.indicator.read(cx).statuses(cx)
    }

    /// The cursor's row: the selected connector if it is still listed, else
    /// the first row.
    fn selected_index(&self, statuses: &[ConnectorStatus]) -> Option<usize> {
        if statuses.is_empty() {
            return None;
        }
        Some(
            self.selected
                .and_then(|connector| {
                    statuses
                        .iter()
                        .position(|status| status.connector == connector)
                })
                .unwrap_or(0),
        )
    }

    pub fn selected_connector(&self, cx: &App) -> Option<Connector> {
        let statuses = self.statuses(cx);
        self.selected_index(&statuses)
            .and_then(|index| statuses.get(index))
            .map(|status| status.connector)
    }

    fn select(&mut self, statuses: &[ConnectorStatus], index: usize, cx: &mut Context<Self>) {
        let Some(status) = statuses.get(index) else {
            return;
        };
        if self.selected != Some(status.connector) {
            self.selected = Some(status.connector);
            self.selected_action = 0;
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        let statuses = self.statuses(cx);
        if let Some(index) = self.selected_index(&statuses) {
            self.select(&statuses, (index + 1).min(statuses.len() - 1), cx);
        }
    }

    fn select_previous(
        &mut self,
        _: &SelectPrevious,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let statuses = self.statuses(cx);
        if let Some(index) = self.selected_index(&statuses) {
            self.select(&statuses, index.saturating_sub(1), cx);
        }
    }

    fn select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        let statuses = self.statuses(cx);
        self.select(&statuses, 0, cx);
    }

    fn select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        let statuses = self.statuses(cx);
        self.select(&statuses, statuses.len().saturating_sub(1), cx);
    }

    fn selected_action_count(&self, cx: &App) -> usize {
        let statuses = self.statuses(cx);
        self.selected_index(&statuses)
            .map(|index| statuses[index].actions.len())
            .unwrap_or(0)
    }

    fn select_next_action(
        &mut self,
        _: &SelectChild,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.selected_action_count(cx);
        if count > 0 {
            self.selected_action = (self.selected_action + 1).min(count - 1);
            cx.notify();
        }
    }

    fn select_previous_action(
        &mut self,
        _: &SelectParent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_action = self.selected_action.saturating_sub(1);
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let statuses = self.statuses(cx);
        let Some(index) = self.selected_index(&statuses) else {
            return;
        };
        let actions = &statuses[index].actions;
        let Some(action) = actions
            .get(self.selected_action)
            .or_else(|| actions.first())
        else {
            return;
        };
        self.run(action, window, cx);
    }

    fn run(&mut self, action: &ConnectorAction, window: &mut Window, cx: &mut Context<Self>) {
        action.dispatch(window, cx);
        if !action.kind.keeps_popover_open() {
            cx.emit(DismissEvent);
        }
    }

    fn cancel(&mut self, _: &Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for SyncStatusPopover {}

impl Focusable for SyncStatusPopover {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SyncStatusPopover {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let statuses = self.statuses(cx);
        let computers = self.indicator.read(cx).computers(cx);
        let selected_index = self.selected_index(&statuses);
        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("ThockSyncStatus");
        key_context.add("menu");
        let popover = cx.weak_entity();
        let run: RunAction = Rc::new(move |action, window, cx| {
            popover
                .update(cx, |this, cx| this.run(action, window, cx))
                .log_err();
        });
        v_flex()
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .occlude()
            .elevation_2(cx)
            .min_w(px(340.))
            .p_1()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::select_next_action))
            .on_action(cx.listener(Self::select_previous_action))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .when(statuses.is_empty(), |this| {
                this.child(
                    div().px_2().py_1().child(
                        Label::new("Nothing is connected yet.")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
            .children(statuses.iter().enumerate().map(|(index, status)| {
                let selected = selected_index == Some(index);
                let selected_action = self
                    .selected_action
                    .min(status.actions.len().saturating_sub(1));
                render_connector_row(
                    status,
                    RowPlacement {
                        selected,
                        selected_action,
                    },
                    run.clone(),
                    cx,
                )
            }))
            .children(computers.into_iter().map(|(name, detail)| {
                h_flex()
                    .px_2()
                    .gap_2()
                    .child(Label::new(name).size(LabelSize::Small))
                    .child(
                        Label::new(detail)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_service::AgentAccess;
    use fs::{FakeFs, Fs as _};
    use gpui::{KeyBinding, TestAppContext, VisualTestContext};
    use settings::SettingsStore;
    use std::cell::Cell;
    use std::path::Path;
    use std::time::Instant;

    fn synced() -> SyncState {
        SyncState::Synced { at: Instant::now() }
    }

    fn failing(error: &str) -> SyncState {
        SyncState::Failing {
            error: error.into(),
        }
    }

    fn labels(status: &ConnectorStatus) -> Vec<&str> {
        status
            .actions
            .iter()
            .map(|action| action.label.as_ref())
            .collect()
    }

    #[test]
    fn gmail_archive_states_share_the_gmail_row() {
        let healthy = status_for_gmail(&synced(), &ArchiveStatus::Healthy).unwrap();
        assert_eq!(
            healthy.summary.as_ref(),
            "checked just now · archiving in Gmail"
        );
        assert!(!healthy.needs_user());

        let permission = status_for_gmail(&synced(), &ArchiveStatus::NeedsPermission).unwrap();
        assert_eq!(permission.summary.as_ref(), "archive needs permission");
        assert_eq!(permission.attention, Attention::Warning);
        assert_eq!(
            permission.primary_action().unwrap().kind,
            ActionKind::EnableGmailArchive
        );
        assert_eq!(labels(&permission), ["Allow"]);

        let two_failed = ArchiveStatus::Failing {
            emails: 2,
            error: "503".into(),
        };
        let row = status_for_gmail(&synced(), &two_failed).unwrap();
        assert_eq!(row.summary.as_ref(), "couldn't archive 2 emails in Gmail");
        assert_eq!(row.attention, Attention::Error);
        assert_eq!(row.detail.as_deref(), Some("503"));
        assert_eq!(row.primary_action().unwrap().kind, ActionKind::SyncGmailNow);
        assert_eq!(labels(&row), ["Retry"]);

        let unreadable = status_for_gmail(&synced(), &ArchiveStatus::Unreadable).unwrap();
        assert!(unreadable.summary.contains("gmail.toml"), "{unreadable:?}");
        assert_eq!(unreadable.attention, Attention::Error);

        // Capture's own trouble comes first: archive can't run without it.
        let disconnected =
            status_for_gmail(&SyncState::Disconnected, &ArchiveStatus::NeedsPermission).unwrap();
        assert_eq!(disconnected.summary.as_ref(), "sign-in needed");
        assert_eq!(
            status_for_gmail(&failing("boom"), &failing_archive())
                .unwrap()
                .summary
                .as_ref(),
            "sync failed"
        );
        // A label hold keeps its text and gains the archive's fix.
        let holding = SyncState::Holding {
            reason: HoldReason::Waiting("label \"thock/inbox\" not found in Gmail".into()),
        };
        let row = status_for_gmail(&holding, &ArchiveStatus::NeedsPermission).unwrap();
        assert!(row.summary.contains("thock/inbox"), "{row:?}");
        assert_eq!(labels(&row), ["Sync now", "Allow archive"]);
    }

    fn failing_archive() -> ArchiveStatus {
        ArchiveStatus::Failing {
            emails: 1,
            error: "boom".into(),
        }
    }

    #[test]
    fn no_config_hides_every_connector() {
        assert_eq!(status_for_calendar(&SyncState::NoConfig), None);
        assert_eq!(
            status_for_gmail(&SyncState::NoConfig, &ArchiveStatus::Off),
            None
        );
        assert_eq!(status_for_inbox(&SyncState::NoConfig, 3, false), None);
        assert_eq!(
            status_for_readwise(&SyncState::NoConfig, ReadwiseExtras::default()),
            None
        );
    }

    #[test]
    fn healthy_states_need_nothing_and_offer_a_sync() {
        let calendar = status_for_calendar(&synced()).unwrap();
        assert_eq!(calendar.summary.as_ref(), "synced just now");
        assert_eq!(calendar.attention, Attention::None);
        assert!(!calendar.busy);
        assert_eq!(
            calendar.primary_action().unwrap().kind,
            ActionKind::SyncCalendarNow
        );
        assert_eq!(labels(&calendar), ["Sync now"]);

        let gmail = status_for_gmail(&synced(), &ArchiveStatus::Off).unwrap();
        assert_eq!(gmail.summary.as_ref(), "checked just now");
        assert_eq!(gmail.attention, Attention::None);

        let inbox = status_for_inbox(&synced(), 0, false).unwrap();
        assert_eq!(inbox.summary.as_ref(), "empty");
        assert_eq!(inbox.attention, Attention::None);

        let readwise = status_for_readwise(
            &synced(),
            ReadwiseExtras {
                last_landed: 2,
                ..ReadwiseExtras::default()
            },
        )
        .unwrap();
        assert_eq!(readwise.summary.as_ref(), "synced just now · +2 highlights");
        assert_eq!(readwise.attention, Attention::None);
        assert_eq!(
            status_for_readwise(
                &synced(),
                ReadwiseExtras {
                    last_landed: 1,
                    ..ReadwiseExtras::default()
                },
            )
            .unwrap()
            .summary
            .as_ref(),
            "synced just now · +1 highlight"
        );
    }

    #[test]
    fn in_flight_states_spin_instead_of_dotting() {
        assert!(status_for_calendar(&SyncState::Connecting).unwrap().busy);
        assert!(
            status_for_gmail(&SyncState::Connecting, &ArchiveStatus::Off)
                .unwrap()
                .busy
        );
        let importing = status_for_readwise(
            &SyncState::Idle,
            ReadwiseExtras {
                importing_library: true,
                ..ReadwiseExtras::default()
            },
        )
        .unwrap();
        assert_eq!(importing.summary.as_ref(), "importing your library…");
        assert!(importing.busy);
        assert_eq!(importing.attention, Attention::None);
        assert!(
            !status_for_readwise(&SyncState::Idle, ReadwiseExtras::default())
                .unwrap()
                .busy
        );
    }

    #[test]
    fn failures_and_lost_sign_ins_are_errors_with_a_way_back() {
        let calendar = status_for_calendar(&failing("quota exceeded")).unwrap();
        assert_eq!(calendar.summary.as_ref(), "sync failed");
        assert_eq!(calendar.detail.as_deref(), Some("quota exceeded"));
        assert_eq!(calendar.attention, Attention::Error);
        assert_eq!(labels(&calendar), ["Retry"]);
        assert_eq!(
            calendar.primary_action().unwrap().kind,
            ActionKind::SyncCalendarNow
        );

        let gmail = status_for_gmail(&SyncState::Disconnected, &ArchiveStatus::Off).unwrap();
        assert_eq!(gmail.summary.as_ref(), "sign-in needed");
        assert_eq!(gmail.attention, Attention::Error);
        assert_eq!(
            gmail.primary_action().unwrap().kind,
            ActionKind::ConnectGoogleWorkspace
        );
        assert_eq!(labels(&gmail), ["Reconnect"]);

        let readwise =
            status_for_readwise(&SyncState::Disconnected, ReadwiseExtras::default()).unwrap();
        assert_eq!(readwise.summary.as_ref(), "token rejected");
        assert_eq!(
            readwise.primary_action().unwrap().kind,
            ActionKind::ConnectReadwise
        );
    }

    #[test]
    fn never_connected_is_a_warning_with_a_connect_button() {
        let calendar = status_for_calendar(&SyncState::NeverConnected).unwrap();
        assert_eq!(calendar.attention, Attention::Warning);
        assert_eq!(labels(&calendar), ["Connect Google Workspace"]);
        let readwise =
            status_for_readwise(&SyncState::NeverConnected, ReadwiseExtras::default()).unwrap();
        assert_eq!(readwise.attention, Attention::Warning);
        assert_eq!(labels(&readwise), ["Connect Readwise"]);
    }

    #[test]
    fn the_google_connect_button_shows_once() {
        let inbox = status_for_inbox(&SyncState::NeverConnected, 0, true).unwrap();
        assert_eq!(inbox.summary.as_ref(), "via Google Workspace");
        assert_eq!(inbox.attention, Attention::None);
        assert!(inbox.actions.is_empty());

        let alone = status_for_inbox(&SyncState::NeverConnected, 0, false).unwrap();
        assert_eq!(alone.attention, Attention::Warning);
        assert_eq!(labels(&alone), ["Connect Google Workspace"]);
    }

    #[test]
    fn inbox_items_waiting_open_the_view() {
        let inbox = status_for_inbox(&synced(), 3, false).unwrap();
        assert_eq!(inbox.summary.as_ref(), "3 waiting");
        assert_eq!(inbox.attention, Attention::Waiting);
        assert_eq!(inbox.primary_action().unwrap().kind, ActionKind::OpenInbox);
        assert_eq!(labels(&inbox), ["Open", "Sync now"]);
        assert_eq!(inbox.detail, None);

        let with_report = with_suggestion_report(
            inbox.clone(),
            0.0123,
            Some("suggestion taken 83% of the time, 212 decisions".to_string()),
        );
        assert_eq!(with_report.summary.as_ref(), "3 waiting · $0.01 this month");
        assert_eq!(
            with_report.detail.as_deref(),
            Some("Inbox suggestion report: suggestion taken 83% of the time, 212 decisions")
        );
        assert_eq!(labels(&with_report), ["Open", "Sync now"]);
        let quiet = with_suggestion_report(inbox, 0.0, None);
        assert_eq!(quiet.summary.as_ref(), "3 waiting");
    }

    #[test]
    fn the_inbox_row_says_what_auto_archive_did() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let inbox = status_for_inbox(&synced(), 3, false).unwrap();
        let ran = with_auto_archive(
            inbox.clone(),
            &RunStatus::Ran {
                day: today,
                archived: 7,
            },
            today,
        );
        assert_eq!(ran.summary.as_ref(), "3 waiting · Auto-archived 7 today");
        assert_eq!(labels(&ran), ["Open", "Sync now"]);
        let yesterday = today.pred_opt().unwrap();
        let old = with_auto_archive(
            inbox.clone(),
            &RunStatus::Ran {
                day: yesterday,
                archived: 7,
            },
            today,
        );
        assert_eq!(old.summary.as_ref(), "3 waiting");
        let nothing = with_auto_archive(
            inbox.clone(),
            &RunStatus::Ran {
                day: today,
                archived: 0,
            },
            today,
        );
        assert_eq!(
            nothing.summary.as_ref(),
            "3 waiting · Auto-archive ran · nothing to clear"
        );
        let stopped = with_auto_archive(
            inbox.clone(),
            &RunStatus::Stopped {
                processed: 4,
                candidates: 11,
                reason: "Thock Plus allowance spent for this cycle".to_string(),
                retryable: true,
            },
            today,
        );
        assert_eq!(
            stopped.summary.as_ref(),
            "3 waiting · Auto-archive stopped after 4 of 11"
        );
        assert_eq!(labels(&stopped), ["Retry", "Open", "Sync now"]);
        assert_eq!(
            stopped.detail.as_deref(),
            Some("Auto-archive stopped: Thock Plus allowance spent for this cycle")
        );
        let spent = with_auto_archive(
            inbox.clone(),
            &RunStatus::Stopped {
                processed: 4,
                candidates: 11,
                reason: "Thock Plus allowance spent for this cycle".to_string(),
                retryable: false,
            },
            today,
        );
        assert_eq!(
            spent.summary.as_ref(),
            "3 waiting · Auto-archive stopped after 4 of 11 · allowance spent"
        );
        assert_eq!(
            labels(&spent),
            ["Open", "Sync now"],
            "no Retry that can't work"
        );
        let waiting = with_auto_archive(inbox.clone(), &RunStatus::WaitingForPolicy, today);
        assert_eq!(
            waiting.summary.as_ref(),
            "3 waiting · Auto-archive waiting for a policy"
        );
        assert_eq!(labels(&waiting), ["Refresh", "Open", "Sync now"]);
        let off = with_auto_archive(inbox.clone(), &RunStatus::Off, today);
        assert_eq!(off, inbox);
    }

    #[test]
    fn calendar_holds_split_into_fixable_and_waiting() {
        let waiting = status_for_calendar(&SyncState::Holding {
            reason: HoldReason::Waiting("no note for today yet".into()),
        })
        .unwrap();
        assert_eq!(waiting.summary.as_ref(), "no note for today yet");
        assert_eq!(waiting.attention, Attention::None);
        assert_eq!(waiting.detail, None);

        let no_heading = status_for_calendar(&SyncState::Holding {
            reason: HoldReason::NoPlannerHeading {
                heading: "Day planner".into(),
            },
        })
        .unwrap();
        assert_eq!(no_heading.attention, Attention::Warning);
        assert!(no_heading.detail.is_some());
        assert_eq!(labels(&no_heading), ["Add heading", "Use another…"]);
        assert_eq!(
            no_heading.primary_action().unwrap().kind,
            ActionKind::AddPlannerHeading
        );

        let too_deep = status_for_calendar(&SyncState::Holding {
            reason: HoldReason::PlannerHeadingTooDeep {
                heading: "Day planner".into(),
            },
        })
        .unwrap();
        assert_eq!(too_deep.attention, Attention::Warning);
        assert!(too_deep.detail.is_some());
    }

    #[test]
    fn gmail_and_inbox_holds_are_always_fixable() {
        let holding = SyncState::Holding {
            reason: HoldReason::Waiting("label \"thock/backlog\" not found in Gmail".into()),
        };
        assert_eq!(
            status_for_gmail(&holding, &ArchiveStatus::Off)
                .unwrap()
                .attention,
            Attention::Warning
        );
        assert_eq!(
            status_for_inbox(&holding, 0, false).unwrap().attention,
            Attention::Warning
        );
    }

    #[test]
    fn a_readwise_config_problem_replaces_the_sync_state() {
        let error: SharedString = "unknown category \"podcasts\"".into();
        let readwise = status_for_readwise(
            &synced(),
            ReadwiseExtras {
                config_error: Some(&error),
                ..ReadwiseExtras::default()
            },
        )
        .unwrap();
        assert_eq!(readwise.summary, error);
        assert_eq!(readwise.attention, Attention::Warning);
        assert!(readwise.detail.is_some());
        assert!(readwise.actions.is_empty());
    }

    #[test]
    fn a_phone_never_paired_is_offered_quietly() {
        let extras = PhoneExtras::default();
        assert_eq!(status_for_phone(&PhoneSyncState::Hidden, extras), None);

        let off = status_for_phone(&PhoneSyncState::Off, extras).unwrap();
        assert_eq!(off.attention, Attention::None);
        assert_eq!(labels(&off), ["Connect phone"]);

        let gone = status_for_phone(&PhoneSyncState::PhoneNotConnected, extras).unwrap();
        assert_eq!(gone.attention, Attention::Warning);
        assert_eq!(labels(&gone), ["Connect phone"]);

        let paused = status_for_phone(&PhoneSyncState::Paused, extras).unwrap();
        assert_eq!(paused.attention, Attention::Warning);
        assert!(paused.actions.is_empty());

        assert!(
            status_for_phone(&PhoneSyncState::Working, extras)
                .unwrap()
                .busy
        );
        let failing = status_for_phone(
            &PhoneSyncState::Failing {
                error: "boom".into(),
            },
            extras,
        )
        .unwrap();
        assert_eq!(failing.attention, Attention::Error);
        assert_eq!(failing.detail.as_deref(), Some("boom"));
        assert_eq!(labels(&failing), ["Retry"]);
    }

    #[test]
    fn files_not_sent_to_the_phone_are_a_warning_listing_them() {
        let up_to_date = PhoneSyncState::UpToDate { at: Instant::now() };
        let healthy = status_for_phone(
            &up_to_date,
            PhoneExtras {
                writes_pending: 2,
                ..PhoneExtras::default()
            },
        )
        .unwrap();
        assert_eq!(
            healthy.summary.as_ref(),
            "up to date · just now · 2 waiting from your phone"
        );
        assert_eq!(healthy.attention, Attention::None);
        assert_eq!(labels(&healthy), ["Sync now"]);

        let skipped = [SkippedFile {
            path: "archives/big.md".into(),
            reason: "over 1 MB".into(),
        }];
        let held_back = ["daily/2026-10-02.md".to_string()];
        let not_sent = status_for_phone(
            &up_to_date,
            PhoneExtras {
                writes_pending: 0,
                skipped: &skipped,
                held_back: &held_back,
                waiting_for: None,
            },
        )
        .unwrap();
        assert_eq!(
            not_sent.summary.as_ref(),
            "up to date · just now · 2 files not sent"
        );
        assert_eq!(not_sent.attention, Attention::Warning);
        assert_eq!(
            not_sent.detail.as_deref(),
            Some(
                "archives/big.md: over 1 MB\n\
                 daily/2026-10-02.md: held back, the vault is at its quota"
            )
        );
    }

    #[test]
    fn a_change_held_by_unsaved_text_names_the_note() {
        let extras = PhoneExtras {
            writes_pending: 2,
            waiting_for: Some("daily/2026-10-02.md"),
            ..PhoneExtras::default()
        };
        let up_to_date = PhoneSyncState::UpToDate { at: Instant::now() };
        let waiting = status_for_phone(&up_to_date, extras).unwrap();
        assert_eq!(
            waiting.summary.as_ref(),
            "waiting for 2026-10-02 · 2 waiting from your phone"
        );
        assert_eq!(
            waiting.detail.as_deref(),
            Some("daily/2026-10-02.md: a change from your phone goes in once this note is saved")
        );
        assert_eq!(waiting.attention, Attention::None);

        let working = status_for_phone(&PhoneSyncState::Working, extras).unwrap();
        assert_eq!(working.summary.as_ref(), "waiting for 2026-10-02");
        assert!(working.busy);
    }

    #[test]
    fn the_banner_is_one_line_however_many_connectors_need_the_user() {
        assert_eq!(
            InlineBanner::from_statuses(&[
                status_for_gmail(&synced(), &ArchiveStatus::Off).unwrap()
            ]),
            None
        );

        let gmail = status_for_gmail(&SyncState::Disconnected, &ArchiveStatus::Off).unwrap();
        let single = InlineBanner::from_statuses(std::slice::from_ref(&gmail)).unwrap();
        assert_eq!(single.text.as_ref(), "Gmail · sign-in needed");
        assert_eq!(single.actions, gmail.actions);

        // Both lost the same Google sign-in, so one Reconnect fixes both.
        let inbox = status_for_inbox(&SyncState::Disconnected, 0, false).unwrap();
        let shared = InlineBanner::from_statuses(&[gmail.clone(), inbox]).unwrap();
        assert_eq!(shared.text.as_ref(), "Gmail and Inbox need you");
        assert_eq!(shared.attention, Attention::Error);
        assert_eq!(
            shared.detail.as_deref(),
            Some("Gmail · sign-in needed\nInbox · sign-in expired")
        );
        let kinds: Vec<_> = shared.actions.iter().map(|action| action.kind).collect();
        assert_eq!(kinds, [ActionKind::ConnectGoogleWorkspace]);

        // Different fixes: the banner points at the popover that lists them.
        let readwise = status_for_readwise(&failing("boom"), ReadwiseExtras::default()).unwrap();
        let mixed = InlineBanner::from_statuses(&[
            gmail,
            status_for_inbox(&synced(), 2, false).unwrap(),
            readwise,
        ])
        .unwrap();
        assert_eq!(mixed.text.as_ref(), "Gmail, Inbox and Readwise need you");
        let kinds: Vec<_> = mixed.actions.iter().map(|action| action.kind).collect();
        assert_eq!(kinds, [ActionKind::ShowSyncStatus]);
    }

    #[test]
    fn only_rows_needing_the_user_go_inline() {
        let inline = inline_statuses([
            status_for_gmail(&synced(), &ArchiveStatus::Off),
            None,
            status_for_inbox(&synced(), 2, false),
            status_for_readwise(&failing("boom"), ReadwiseExtras::default()),
        ]);
        let connectors: Vec<_> = inline.iter().map(|status| status.connector).collect();
        assert_eq!(connectors, [Connector::Inbox, Connector::Readwise]);
        assert!(
            inline_statuses([
                status_for_gmail(&synced(), &ArchiveStatus::Off),
                status_for_calendar(&synced())
            ])
            .is_empty()
        );
    }

    #[test]
    fn the_glance_folds_to_the_worst_attention() {
        assert_eq!(Glance::from_statuses(&[]), None);

        let healthy = [
            status_for_calendar(&synced()).unwrap(),
            status_for_gmail(&synced(), &ArchiveStatus::Off).unwrap(),
        ];
        assert_eq!(
            Glance::from_statuses(&healthy),
            Some(Glance {
                attention: Attention::None,
                busy: false,
                tooltip: "All synced".into(),
            })
        );

        let mixed = [
            status_for_calendar(&SyncState::Connecting).unwrap(),
            status_for_inbox(&synced(), 1, false).unwrap(),
            status_for_readwise(&failing("boom"), ReadwiseExtras::default()).unwrap(),
        ];
        assert_eq!(worst_attention(&mixed), Attention::Error);
        let glance = Glance::from_statuses(&mixed).unwrap();
        assert_eq!(glance.attention, Attention::Error);
        assert!(glance.busy);
        // The tooltip names the first row that needs the user, in row order.
        assert_eq!(glance.tooltip.as_ref(), "Inbox · 1 waiting");
    }

    #[test]
    fn relative_times_read_like_a_person_would_say_them() {
        assert_eq!(format_ago(Duration::from_secs(30)), "just now");
        assert_eq!(format_ago(Duration::from_secs(60 * 5)), "5m ago");
        assert_eq!(format_ago(Duration::from_secs(60 * 60 * 3)), "3h ago");
    }

    struct Services {
        calendar: Entity<CalendarService>,
        gmail: Entity<GmailService>,
        inbox: Entity<InboxService>,
        readwise: Entity<ReadwiseService>,
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            cx.bind_keys([
                KeyBinding::new("down", SelectNext, Some("ThockSyncStatus")),
                KeyBinding::new("up", SelectPrevious, Some("ThockSyncStatus")),
                KeyBinding::new("right", SelectChild, Some("ThockSyncStatus")),
                KeyBinding::new("left", SelectParent, Some("ThockSyncStatus")),
                KeyBinding::new("enter", Confirm, Some("ThockSyncStatus")),
                KeyBinding::new("escape", Cancel, Some("ThockSyncStatus")),
            ]);
        });
    }

    /// A project with every Google service and Readwise registered but
    /// unconfigured, the way a vault with no connector looks.
    async fn project_with_services(cx: &mut TestAppContext) -> (Entity<Project>, Services) {
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(Path::new("/vault")).await.unwrap();
        let project = Project::test(fs, [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let services = cx.update(|cx| {
            let calendar = calendar_service::new_for_test(&project, cx);
            let gmail = gmail_service::new_for_test(&project, cx);
            let inbox = inbox_service::new_for_test(&project, cx);
            let readwise = readwise_service::new_for_test(&project, cx);
            Services {
                calendar,
                gmail,
                inbox,
                readwise,
            }
        });
        cx.run_until_parked();
        (project, services)
    }

    #[gpui::test]
    async fn the_icon_hides_without_configs_and_dots_on_failure(cx: &mut TestAppContext) {
        init_test(cx);
        let (project, services) = project_with_services(cx).await;
        let indicator = cx.new(|cx| SyncStatusIndicator::for_project(project, cx));

        assert_eq!(
            indicator.read_with(cx, |indicator, cx| indicator.glance(cx)),
            None
        );

        services
            .gmail
            .update(cx, |gmail, cx| gmail.set_state_for_test(synced(), cx));
        services
            .inbox
            .update(cx, |inbox, cx| inbox.set_state_for_test(synced(), cx));
        let glance = indicator
            .read_with(cx, |indicator, cx| indicator.glance(cx))
            .unwrap();
        assert_eq!(glance.attention, Attention::None);
        assert_eq!(glance.tooltip.as_ref(), "All synced");
        assert_eq!(
            indicator.read_with(cx, |indicator, cx| indicator.statuses(cx).len()),
            2
        );

        services.gmail.update(cx, |gmail, cx| {
            gmail.set_state_for_test(failing("boom"), cx)
        });
        let glance = indicator
            .read_with(cx, |indicator, cx| indicator.glance(cx))
            .unwrap();
        assert_eq!(glance.attention, Attention::Error);
        assert_eq!(glance.tooltip.as_ref(), "Gmail · sync failed");

        services
            .gmail
            .update(cx, |gmail, cx| gmail.set_state_for_test(synced(), cx));
        let glance = indicator
            .read_with(cx, |indicator, cx| indicator.glance(cx))
            .unwrap();
        assert_eq!(glance.attention, Attention::None);
    }

    /// Stands in for the status bar: hosts the popover and catches what it
    /// dispatches, the way the workspace's registered actions would.
    struct Harness {
        popover: Entity<SyncStatusPopover>,
        ran: Rc<RefCell<Vec<&'static str>>>,
        dismissed: Rc<Cell<bool>>,
    }

    impl Render for Harness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let ran = self.ran.clone();
            let ran_again = self.ran.clone();
            let ran_a_third_time = self.ran.clone();
            div()
                .size_full()
                .on_action(move |_: &SyncGmailNow, _, _| ran.borrow_mut().push("sync gmail"))
                .on_action(move |_: &ConnectReadwise, _, _| {
                    ran_again.borrow_mut().push("connect readwise")
                })
                .on_action(move |_: &ChoosePlannerHeading, _, _| {
                    ran_a_third_time.borrow_mut().push("choose heading")
                })
                .child(self.popover.clone())
        }
    }

    async fn open_popover(
        cx: &mut TestAppContext,
    ) -> (
        Services,
        Entity<SyncStatusPopover>,
        Entity<Harness>,
        &mut VisualTestContext,
    ) {
        init_test(cx);
        let (project, services) = project_with_services(cx).await;
        services
            .gmail
            .update(cx, |gmail, cx| gmail.set_state_for_test(synced(), cx));
        services.readwise.update(cx, |readwise, cx| {
            readwise.set_state_for_test(SyncState::NeverConnected, cx)
        });
        let indicator = cx.new(|cx| SyncStatusIndicator::for_project(project, cx));
        let ran = Rc::new(RefCell::new(Vec::new()));
        let dismissed = Rc::new(Cell::new(false));
        let (harness, cx) = cx.add_window_view(|window, cx| {
            let popover = cx.new(|cx| SyncStatusPopover::new(indicator.clone(), window, cx));
            cx.subscribe(&popover, {
                let dismissed = dismissed.clone();
                move |_, _, _: &DismissEvent, _| dismissed.set(true)
            })
            .detach();
            Harness {
                popover,
                ran,
                dismissed,
            }
        });
        let popover = harness.read_with(cx, |harness, _| harness.popover.clone());
        cx.update(|window, cx| {
            let focus_handle = popover.read(cx).focus_handle.clone();
            window.focus(&focus_handle, cx);
        });
        cx.run_until_parked();
        (services, popover, harness, cx)
    }

    #[gpui::test]
    async fn enter_runs_the_selected_row_s_primary_action(cx: &mut TestAppContext) {
        let (_services, popover, harness, cx) = open_popover(cx).await;
        assert_eq!(
            popover.read_with(cx, |popover, cx| popover.selected_connector(cx)),
            Some(Connector::Gmail)
        );

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        harness.read_with(cx, |harness, _| {
            assert_eq!(*harness.ran.borrow(), ["sync gmail"]);
            assert!(!harness.dismissed.get(), "a sync keeps the popover open");
        });

        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        harness.read_with(cx, |harness, _| {
            assert_eq!(*harness.ran.borrow(), ["sync gmail", "connect readwise"]);
            assert!(harness.dismissed.get(), "a connect flow closes the popover");
        });
    }

    #[gpui::test]
    async fn left_and_right_pick_between_a_row_s_actions(cx: &mut TestAppContext) {
        let (services, popover, harness, cx) = open_popover(cx).await;
        services.calendar.update(cx, |calendar, cx| {
            calendar.set_state_for_test(
                SyncState::Holding {
                    reason: HoldReason::NoPlannerHeading {
                        heading: "Day planner".into(),
                    },
                },
                cx,
            )
        });
        cx.simulate_keystrokes("up up right enter");
        cx.run_until_parked();
        assert_eq!(
            popover.read_with(cx, |popover, cx| popover.selected_connector(cx)),
            Some(Connector::Calendar)
        );
        harness.read_with(cx, |harness, _| {
            assert_eq!(*harness.ran.borrow(), ["choose heading"]);
        });
    }

    #[gpui::test]
    async fn the_cursor_follows_its_connector_when_a_row_appears_above(cx: &mut TestAppContext) {
        let (services, popover, _harness, cx) = open_popover(cx).await;
        cx.simulate_keystrokes("down");
        assert_eq!(
            popover.read_with(cx, |popover, cx| popover.selected_connector(cx)),
            Some(Connector::Readwise)
        );

        services
            .calendar
            .update(cx, |calendar, cx| calendar.set_state_for_test(synced(), cx));
        cx.run_until_parked();
        assert_eq!(
            popover.read_with(cx, |popover, cx| popover.selected_connector(cx)),
            Some(Connector::Readwise)
        );
        cx.simulate_keystrokes("up up");
        assert_eq!(
            popover.read_with(cx, |popover, cx| popover.selected_connector(cx)),
            Some(Connector::Calendar)
        );
    }

    #[gpui::test]
    async fn escape_dismisses_the_popover(cx: &mut TestAppContext) {
        let (_services, _popover, harness, cx) = open_popover(cx).await;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        harness.read_with(cx, |harness, _| assert!(harness.dismissed.get()));
    }

    fn a_computer(name: &str, last_called: &str, is_open: bool) -> ComputerView {
        ComputerView {
            name: name.to_string(),
            connected_at: String::new(),
            last_called: last_called.to_string(),
            is_open,
            agent: Default::default(),
        }
    }

    #[test]
    fn the_computers_row_says_what_matters_most() {
        let computers = [
            a_computer("work-laptop", "2026-12-30T10:00:00Z", true),
            a_computer("old-laptop", "", false),
        ];
        let status = |unreachable, new_second_versions, waiting_for| {
            status_for_computers(ComputersState {
                computers: &computers,
                unreachable,
                failure: None,
                agent_problem: None,
                waiting_for,
                new_second_versions,
                restored: None,
                history_from: None,
            })
            .unwrap()
        };
        let calm = status(None, 0, None);
        assert_eq!(calm.summary.as_ref(), "1 connected");
        assert_eq!(calm.attention, Attention::None);
        let waiting = status(None, 0, Some("daily/2026-12-30.md"));
        assert!(waiting.detail.unwrap().contains("daily/2026-12-30.md"));
        let second = status(None, 2, Some("a.md"));
        assert_eq!(second.summary.as_ref(), "2 notes have a second version");
        assert_eq!(second.attention, Attention::Warning);
        assert_eq!(
            status(Some("port 1 is in use"), 2, None).attention,
            Attention::Error
        );
        assert!(
            status_for_computers(ComputersState {
                computers: &[],
                unreachable: None,
                failure: None,
                agent_problem: None,
                waiting_for: None,
                new_second_versions: 0,
                restored: None,
                history_from: None,
            })
            .is_none()
        );
        // The last computer is gone, and its use of the Thock Agent isn't.
        let ending = status_for_computers(ComputersState {
            computers: &[],
            unreachable: None,
            failure: None,
            agent_problem: Some("still being turned off".to_string()),
            waiting_for: None,
            new_second_versions: 0,
            restored: None,
            history_from: None,
        })
        .unwrap();
        assert_eq!(ending.attention, Attention::Warning);
        assert_eq!(ending.detail.as_deref(), Some("still being turned off"));
        let failed = status_for_computers(ComputersState {
            computers: &computers,
            failure: Some("a.md: no space left".to_string()),
            new_second_versions: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(failed.attention, Attention::Error);
        assert_eq!(failed.detail.as_deref(), Some("a.md: no space left"));
        let history = status_for_computers(ComputersState {
            computers: &computers,
            history_from: Some("home-server".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert!(history.detail.unwrap().contains("home-server"));
        let moving = status_for_move(Some(&handover::Status::Moving {
            to: "work-laptop".into(),
            stage: handover::Stage::Accept,
            detail: None,
        }));
        assert_eq!(moving.summary, "this vault is moving to work-laptop");

        let now = "2026-12-30T12:00:00Z".parse().unwrap();
        assert_eq!(computer_detail(&computers[0], now), "connected");
        assert_eq!(computer_detail(&computers[1], now), "not seen yet");
        let seen = a_computer("work-laptop", "2026-12-30T10:00:00Z", false);
        assert!(computer_detail(&seen, now).starts_with("last seen "));
        let allowed = ComputerView {
            agent: AgentAccess::Yes,
            ..seen
        };
        assert!(computer_detail(&allowed, now).ends_with(", may use the Thock Agent"));
    }

    #[test]
    fn a_copys_row_says_how_it_stands() {
        let noon = "2026-12-30T12:00:00Z".parse().unwrap();
        let hours_ago = |hours| Some(noon - chrono::TimeDelta::hours(hours));
        let row = |copy: &CopyStatus| status_for_copy(copy, 0, noon);
        let calm = CopyStatus {
            owner: "home-server".into(),
            is_connected: true,
            is_looking: true,
            last_connected: hours_ago(1),
            ..CopyStatus::default()
        };
        assert_eq!(row(&calm).summary.as_ref(), "up to date");
        assert!(!row(&calm).needs_user());
        let sending = CopyStatus {
            waiting: 3,
            oldest_waiting: hours_ago(0),
            ..calm.clone()
        };
        assert_eq!(row(&sending).summary.as_ref(), "sending 3 changes");
        assert!(!row(&sending).needs_user());

        let away = CopyStatus {
            is_connected: false,
            is_looking: false,
            last_connected: hours_ago(24),
            ..sending
        };
        assert_eq!(
            row(&away).summary.as_ref(),
            "home-server not found since yesterday; 3 changes are kept here"
        );
        assert!(!row(&away).needs_user());
        assert_eq!(
            row(&away).primary_action().map(|action| action.kind),
            Some(ActionKind::AddOwnerAddress)
        );
        let never = CopyStatus {
            last_connected: None,
            waiting: 0,
            ..away.clone()
        };
        assert_eq!(
            row(&never).summary.as_ref(),
            "home-server not found; your changes are kept here"
        );
        let silent = CopyStatus {
            silent_port: Some(7558),
            ..away.clone()
        };
        assert_eq!(
            row(&silent).summary.as_ref(),
            "home-server hasn't answered on port 7558 since yesterday: check that it is on and \
             that its firewall lets this computer in; 3 changes are kept here"
        );
        let detail = row(&silent).detail.unwrap();
        assert!(detail.contains("that Thock is open on home-server"));
        assert!(!row(&silent).needs_user());

        // What the person has to know of.
        let old = CopyStatus {
            oldest_waiting: hours_ago(25),
            ..away
        };
        assert!(row(&old).needs_user());
        let refused = CopyStatus {
            refused: vec![("a.md".to_string(), "There is a link in its place.".into())],
            ..calm.clone()
        };
        assert_eq!(row(&refused).summary.as_ref(), "1 file could not be sent");
        let detail = row(&refused).detail.unwrap();
        assert_eq!(detail.as_ref(), "a.md: There is a link in its place.");
        assert!(row(&refused).needs_user());
        let second = status_for_copy(&calm, 1, noon);
        assert!(second.needs_user());
        assert_eq!(second.summary.as_ref(), "a note has a second version");
        let turned_away = CopyStatus {
            is_connected: false,
            is_looking: false,
            refusal: Some("This computer was disconnected.".into()),
            ..calm.clone()
        };
        assert_eq!(
            row(&turned_away).primary_action().map(|action| action.kind),
            Some(ActionKind::JoinVault)
        );

        let restored = CopyStatus {
            restored: Some(crate::owner_sync::Restored {
                at: noon,
                second_versions: 0,
            }),
            ..calm
        };
        assert!(row(&restored).detail.unwrap().contains("home-server"));
        assert!(!row(&restored).needs_user());
    }

    /// The status bar renders with every frame, so it may not walk the vault
    /// each time, and with one computer never (V65 G9).
    #[gpui::test]
    async fn the_vault_is_only_walked_when_it_changed(cx: &mut TestAppContext) {
        use crate::vault_role::tests::vault_as;
        let first = "a (second version, work-laptop, 2026-12-30 14.05).md";
        let another = "b (second version, work-laptop, 2026-12-30 14.06).md";
        for role in [VaultRole::Solo, VaultRole::Owner] {
            let files = [(".thock/config.toml", "schema = 1\n"), (first, "a\n")];
            let vault = vault_as(&role, &files, cx).await;
            let project = vault.project.clone();
            let service = cx
                .update(|cx| computer_service::service_for_project(&project, cx))
                .unwrap();
            crate::computer_link::tests::wait_until(cx, "the list is read", || {
                role != VaultRole::Owner
                    || service.read_with(cx, |service, _| !service.computers().is_empty())
            })
            .await;
            cx.run_until_parked();
            let indicator = cx.new(|cx| SyncStatusIndicator::for_project(project, cx));
            indicator.read_with(cx, |indicator, cx| {
                let row = indicator.computers_status(cx);
                assert_eq!(row.is_none(), role == VaultRole::Solo);
                let has_looked = indicator.second_versions.borrow().seen.is_some();
                assert_eq!(has_looked, role == VaultRole::Owner);
            });
            let count = |cx: &TestAppContext| {
                indicator.read_with(cx, |indicator, cx| indicator.second_versions(cx).len())
            };
            assert_eq!(count(cx), 1);
            // What isn't in the folder shows that nothing looked again.
            indicator.read_with(cx, |indicator, _| {
                let mut found = indicator.second_versions.borrow_mut();
                let version = found.found[0].clone();
                found.found = Rc::new(vec![version; 5]);
            });
            assert_eq!(count(cx), 5);
            let path = vault.root.join(another);
            vault.fs.write(&path, b"b\n").await.unwrap();
            cx.run_until_parked();
            assert_eq!(count(cx), 2);
        }
    }

    #[gpui::test]
    async fn the_popover_names_the_owner_among_the_computers(cx: &mut TestAppContext) {
        use crate::vault_role::VaultRole;
        use crate::vault_role::tests::{all_roles, vault_as};
        for role in all_roles().into_iter().chain([VaultRole::Viewer]) {
            let vault = vault_as(&role, &[(".thock/config.toml", "schema = 1\n")], cx).await;
            let project = vault.project.clone();
            let service = cx
                .update(|cx| computer_service::service_for_project(&project, cx))
                .unwrap();
            crate::computer_link::tests::wait_until(cx, "the list is read", || {
                role != crate::vault_role::VaultRole::Owner
                    || service.read_with(cx, |service, _| !service.computers().is_empty())
            })
            .await;
            cx.run_until_parked();
            let indicator = cx.new(|cx| SyncStatusIndicator::for_project(project, cx));
            let computers = indicator.read_with(cx, |indicator, cx| indicator.computers(cx));
            let computers: Vec<(&str, &str)> = computers
                .iter()
                .map(|(name, detail)| (name.as_str(), detail.as_str()))
                .collect();
            let row = indicator.read_with(cx, |indicator, cx| indicator.computers_status(cx));
            assert_eq!(
                row.is_some_and(|row| row.summary.contains("another Thock on this computer")),
                role == VaultRole::Viewer
            );
            let expected: &[(&str, &str)] = match role {
                VaultRole::Viewer => &[],
                crate::vault_role::VaultRole::Solo => &[],
                crate::vault_role::VaultRole::Owner => &[
                    ("home-server", "owner · this computer"),
                    ("work-laptop", "not seen yet"),
                ],
                crate::vault_role::VaultRole::Editor { .. } => {
                    &[("home-server", "owner"), ("home-server", "this computer")]
                }
            };
            assert_eq!(computers, expected);
        }
    }
}
