//! The Thock Agent chat (V25 §3 items 3 to 7, refined by V26 and V44): the
//! hosted agent (Pi over ACP) in a chat that reads as a conversation, not a
//! build log. A turn shows one reply, the last message before it stopped for
//! you, and everything the agent said or did before that folds into one
//! receipt that expands in place (V44 decision 5); a ritual's kickoff is a
//! marker, not a message you typed; paths are vault-relative; per-call
//! failures never surface as errors (the agent's prose carries them); and the
//! allowance balance lives in the footer. There are no per-change approval
//! prompts (V25 decision 16): every permission the harness asks for is
//! granted. The process is not OS-confined yet (the V25 decision 11 sandbox
//! is Stage 2); safety is the prompt and the vault-guard extension keeping
//! writes inside the vault and append-only, plus the checkpoint taken before
//! each session.

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentConnection, AgentThreadEntry, AssistantMessageChunk,
    ElicitationEntryId, ElicitationStatus, PermissionOptions, SelectedPermissionOutcome,
    ThreadStatus, ToolCall, ToolCallStatus,
};
use agent_client_protocol::schema::v1 as acp;
use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeDelta};
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use editor::{
    DisplayPoint, Editor, EditorEvent, HighlightKey, SelectionEffects, display_map::DisplayRow,
    scroll::Autoscroll,
};
use gpui::{
    Action, AnyWindowHandle, App, AsyncApp, Bounds, Context, Entity, EntityId, FocusHandle,
    Focusable, FontFeatures, FontWeight, HighlightStyle, KeyContext, Pixels, ScrollHandle,
    SharedString, Subscription, Task, TextStyleRefinement, UnderlineStyle, WeakEntity, Window,
    actions, div, point, px, relative, size,
};
use language::language_settings::SoftWrap;
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use multi_buffer::Anchor;
use project::Project;
use pulldown_cmark::{Event as MarkdownEvent, Parser as MarkdownParser, Tag, TagEnd};
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{OpenerFrequency, Settings as _};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use text::{Bias, Point};
use ui::prelude::*;
use ui::{IconButton, KeyBinding, Label, ProgressBar, SpinnerLabel, Tooltip};
use util::ResultExt as _;
use workspace::{OpenOptions, OpenVisible, ThreadRoom, Workspace};

use crate::ThockSettings;
use crate::agent::{self, ConnectionMode, ModelTier};
use crate::agent_credential::{self, AgentCredentialEpoch};
use crate::agent_panel::{AgentPanel, ConnectionEpoch, LaunchRequest, RunSkill};
use crate::computer_link::Secret;
use crate::computer_service::agent_access;
use crate::hosted_agent;
use crate::nudges::{self, Ledger, Moment, NudgeOffer, VaultSnapshot};
use crate::plus::{self, Entitlement, PlusError};
use crate::vault::{Vault, VaultStatus};
use crate::{computer_service, vault_role};

const CHAT_PANEL_KEY: &str = "ThockChatPanel";

actions!(
    thock,
    [
        /// Toggles focus on the Thock Agent chat panel.
        ToggleChatFocus,
        /// Starts a fresh chat with the Thock Agent.
        NewChat,
        /// Sends the message you typed to the Thock Agent.
        SendChatMessage,
        /// Stops what the Thock Agent is doing right now.
        StopChatTurn,
        /// Moves the keyboard focus into the chat message box.
        FocusChatInput,
        /// Opens the note the selected chat step touched.
        OpenChatEntry,
        /// Connects the Thock Agent with a Thock Plus invite code.
        ConnectThockAgent,
        /// Disconnects the Thock Agent and forgets its Thock Plus credential.
        DisconnectThockAgent,
        /// Runs skills with the Thock Agent instead of your own CLI agent.
        UseThockAgent,
        /// Runs skills with your own CLI agent in the terminal panel instead
        /// of the Thock Agent.
        UseOwnAgent,
        /// Shows the details of what the Thock Agent did in the selected
        /// step.
        ExpandChatActivity,
        /// Hides the details of the selected Thock Agent step.
        CollapseChatActivity,
        /// Sends your last message to the Thock Agent again after a turn
        /// that couldn't finish.
        RetryChatTurn,
        /// Shows or hides how much of the Thock Agent's allowance this
        /// cycle has used.
        ToggleChatUsage,
        /// Answers "not now" to Thock's offer to file what it has noted
        /// about you, until it has noted more.
        DismissMemoryNudge,
        /// Opens or closes the details of what the Thock Agent did in the
        /// selected step.
        ToggleChatActivity,
        /// Moves the keyboard focus from the message box to the chat's last
        /// message.
        FocusChatThread,
        /// Go for it: runs the ritual the Thock Agent just offered.
        AcceptNudge,
        /// Not now: keeps the Thock Agent's offer away until tomorrow.
        DismissNudge,
    ]
);

/// Answers the Thock Agent's question with one of its choices.
#[derive(Clone, PartialEq, Deserialize, JsonSchema, Action)]
#[action(namespace = thock)]
pub struct AnswerChatChoice(pub usize);

/// Mounts the chat over every workspace's centre (V44 §7.1) and routes its
/// workspace-level actions to it.
pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let chat = ChatPanel::new(workspace, window, cx);
        workspace.set_center_overlay(Some(chat.clone().into()), cx);
        for_action::<ToggleChatFocus>(workspace, &chat, |chat, window, cx| {
            chat.toggle_focus(window, cx)
        });
        for_action::<ConnectThockAgent>(workspace, &chat, |chat, window, cx| {
            chat.open_thread(window, cx);
            chat.open_connect(window, cx);
        });
        for_action::<DisconnectThockAgent>(workspace, &chat, |chat, _, cx| chat.disconnect(cx));
        for_action::<UseThockAgent>(workspace, &chat, |chat, window, cx| {
            chat.set_mode(ConnectionMode::Hosted, cx);
            chat.open_thread(window, cx);
        });
        for_action::<UseOwnAgent>(workspace, &chat, |chat, _, cx| {
            chat.set_mode(ConnectionMode::Byo, cx)
        });
        for_action::<AcceptNudge>(workspace, &chat, |chat, window, cx| {
            chat.accept_nudge_action(&AcceptNudge, window, cx)
        });
        for_action::<DismissNudge>(workspace, &chat, |chat, window, cx| {
            chat.dismiss_nudge_action(&DismissNudge, window, cx)
        });
        workspace.register_action(|workspace, _: &NewChat, window, cx| {
            ChatPanel::launch_in_workspace(workspace, LaunchRequest::conversation(), window, cx);
        });
    })
    .detach();
}

fn for_action<A: Action>(
    workspace: &mut Workspace,
    chat: &Entity<ChatPanel>,
    handler: impl Fn(&mut ChatPanel, &mut Window, &mut Context<ChatPanel>) + Copy + 'static,
) {
    let chat = chat.clone();
    workspace.register_action(move |_, _: &A, window, cx| {
        chat.update(cx, |chat, cx| handler(chat, window, cx));
    });
}

/// True when Run actions should go to the hosted chat instead of the
/// terminal panel: an explicit `[agent] mode`, or, when nothing was chosen,
/// whether a Thock Plus connection exists on this machine.
pub fn hosted_mode_active(workspace: &Workspace, cx: &App) -> bool {
    ChatPanel::in_workspace(workspace)
        .map(|chat| chat.read(cx).effective_mode() == ConnectionMode::Hosted)
        .unwrap_or(false)
}

/// Where the chat stands (V44 §5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Presence {
    /// The pebble, and nothing else.
    Resting,
    /// The pebble types: a turn is running.
    Working,
    /// A bubble floats up from the pebble.
    NeedsYou,
    /// The thread is open and the page has made room.
    Talking,
}

/// What waits for you while the thread is folded (§5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Waiting {
    /// An `ask` request or an elicitation.
    Question,
    /// A reply that arrived while the thread was folded.
    Reply,
    /// A turn that couldn't finish.
    Failure,
    /// Thock Plus isn't connected and you summoned the chat (§5.11).
    Connect,
    /// A conversation Thock started (§5.8).
    Opener,
}

/// A conversation Thock starts (§5.8): one thing it says and one question,
/// with two chips. The first is the Reflect nudge (V28); the rest are the
/// ritual nudges (V52).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Opener {
    Reflect,
    Nudge(NudgeOffer),
}

impl Opener {
    fn text(&self) -> SharedString {
        match self {
            Opener::Reflect => {
                "I've noted a few things about you that I haven't filed yet. File them now?".into()
            }
            Opener::Nudge(offer) => offer.text.clone(),
        }
    }

    fn choices(&self) -> [SharedString; 2] {
        match self {
            Opener::Reflect => ["File them".into(), "Not now".into()],
            Opener::Nudge(_) => ["Go for it".into(), "Not now".into()],
        }
    }

    fn nudge_id(&self) -> Option<&'static str> {
        match self {
            Opener::Reflect => None,
            Opener::Nudge(offer) => Some(offer.id),
        }
    }
}

/// The pebble's size and its distance from the centre's corner (§5.1).
const PEBBLE: f32 = 44.;
const PEBBLE_RIGHT: f32 = 24.;
const PEBBLE_BOTTOM: f32 = 20.;
/// The thread's column, the composer in it, and the room they take (§5.3).
const THREAD_WIDTH: f32 = 360.;
const COMPOSER_WIDTH: f32 = 300.;
const INSET: f32 = 408.;
/// How far above the bottom a Needs-you bubble sits (§5.3).
const BUBBLE_BOTTOM: f32 = 72.;
/// A bubble leaves this much air above the caret's line (§5.3).
const CARET_CLEARANCE: f32 = 8.;
/// The pause rule (§5.2): what waits floats up only this long after your
/// last edit, and a reply that floated up folds into the dot after the
/// second.
const EDIT_PAUSE: Duration = Duration::from_secs(2);
const REPLY_LINGER: Duration = Duration::from_secs(8);
/// An opener floats up only after this long without an edit, and left
/// alone for the second it folds into the dot (§5.8).
const OPENER_PAUSE: Duration = Duration::from_secs(8);
const OPENER_LINGER: Duration = Duration::from_secs(60);
/// The highlight slots the underlines take (§7.3), above the conceal
/// layer's so it never touches them: the latest message's lines, and the
/// earlier messages' at 35%.
const MENTION_SLOT: usize = crate::markdown_conceal::HIGHLIGHT_SLOTS;
const MENTION_PAST_SLOT: usize = crate::markdown_conceal::HIGHLIGHT_SLOTS + 1;
const PAST_MENTION_ALPHA: f32 = 0.35;

/// A line a message is about (§5.6): a link Thock wrote with a
/// vault-relative path and a line, or the line a tool call changed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mention {
    /// The entry it belongs to: a reply, or a tool call.
    entry: usize,
    /// The note, relative to the vault.
    path: PathBuf,
    /// The 1-based line Thock read or changed.
    line: u32,
    /// The words Thock linked, which find the line again when the note has
    /// changed since; a tool call has none.
    text: Option<String>,
}

/// A mention found in an open note, as anchors that follow your edits.
struct Underline {
    entry: usize,
    editor: WeakEntity<Editor>,
    range: Range<Anchor>,
}

/// `daily/2026-10-19.md#L12` → the note and the line. Anything else isn't
/// a mention and draws nothing (§5.6).
fn parse_mention(url: &str) -> Option<(PathBuf, u32)> {
    let (path, line) = url.rsplit_once("#L")?;
    let line: u32 = line.parse().ok().filter(|line| *line > 0)?;
    Some((vault_relative(path)?, line))
}

/// A path that stays inside the vault and names a Markdown note: relative,
/// made only of plain components, ending in `.md`.
fn vault_relative(path: &str) -> Option<PathBuf> {
    // A colon means a URL scheme or a drive, never a note.
    if path.is_empty() || path.contains(':') {
        return None;
    }
    let path = Path::new(path);
    let plain = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    let note = path.extension().is_some_and(|extension| extension == "md");
    (plain && note).then(|| path.to_path_buf())
}

/// The links a reply carries, as (text, url). The chat's rendered parse
/// isn't readable outside tests, so this runs the same parser over the
/// same source, minus the smart punctuation: the words have to match the
/// note's straight quotes, not the chat's curly ones.
fn links_in(source: &str) -> Vec<(String, String)> {
    let options = markdown::parser::PARSE_OPTIONS
        .difference(pulldown_cmark::Options::ENABLE_SMART_PUNCTUATION);
    let mut links = Vec::new();
    let mut open: Option<(String, String)> = None;
    for event in MarkdownParser::new_ext(source, options) {
        match event {
            MarkdownEvent::Start(Tag::Link { dest_url, .. }) => {
                open = Some((dest_url.to_string(), String::new()));
            }
            MarkdownEvent::Text(piece) | MarkdownEvent::Code(piece) => {
                if let Some((_, text)) = &mut open {
                    text.push_str(&piece);
                }
            }
            MarkdownEvent::End(TagEnd::Link) => {
                if let Some((url, text)) = open.take() {
                    links.push((text, url));
                }
            }
            _ => {}
        }
    }
    links
}

/// Whether a bubble's Markdown needs the bubble's full width. List items,
/// tables and code blocks size their text against the container, so a
/// bubble that shrinks to its content would collapse them to a letter wide.
fn needs_full_width(source: &str) -> bool {
    MarkdownParser::new_ext(source, markdown::parser::PARSE_OPTIONS).any(|event| {
        matches!(
            event,
            MarkdownEvent::Start(
                Tag::List(_) | Tag::Table(_) | Tag::CodeBlock(_) | Tag::FootnoteDefinition(_)
            )
        )
    })
}

/// Splits a line into its Markdown markers (indentation, a list or task
/// marker, a heading's hashes) and the words after them: the byte offset
/// where the words start, and the words.
fn split_markers(line: &str) -> (usize, &str) {
    let mut rest = line.trim_start();
    for marker in [
        "- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "* [X] ", "- ", "* ", "+ ", "> ",
    ] {
        if let Some(after) = rest.strip_prefix(marker) {
            rest = after;
            break;
        }
    }
    let hashes = rest.trim_start_matches('#');
    if hashes.len() < rest.len() && hashes.starts_with(' ') {
        rest = hashes.trim_start();
    }
    (line.len() - rest.len(), rest)
}

/// A line's words as they compare with a link's text: markers dropped,
/// emphasis and code marks dropped, whitespace folded, case folded.
fn comparable(text: &str) -> String {
    let (_, words) = split_markers(text);
    words
        .replace(['*', '_', '`'], "")
        .replace(['‘', '’'], "'")
        .replace(['“', '”'], "\"")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Finds a mention's line in `text` (§5.6), 0-based: the line Thock read
/// when its words are still there; otherwise the one line in the note that
/// holds them; otherwise nothing. A tool call's line is taken as it is.
fn resolve_line(words: Option<&str>, line: u32, text: &str) -> Option<u32> {
    let lines: Vec<&str> = text.lines().collect();
    let index = (line as usize).checked_sub(1)?;
    let Some(words) = words else {
        return (index < lines.len()).then_some(index as u32);
    };
    let words = comparable(words);
    if words.is_empty() {
        return None;
    }
    let holds = |candidate: &&str| comparable(candidate).contains(&words);
    if lines.get(index).is_some_and(holds) {
        return Some(index as u32);
    }
    let mut matches = lines
        .iter()
        .enumerate()
        .filter(|(_, candidate)| holds(candidate));
    match (matches.next(), matches.next()) {
        (Some((only, _)), None) => Some(only as u32),
        _ => None,
    }
}

/// A `#` or `##` heading is drawn as a block (V43 §7.2) and can't take a
/// text highlight (R7); a mention of one is quoted instead.
fn is_block_heading(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("# ") || line.starts_with("## ")
}

/// Where a Needs-you bubble sits (§5.3).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Placement {
    /// This far above the centre's bottom edge.
    Above(Pixels),
    /// It can't clear the lines it must, so it takes the thread's room.
    Room,
}

/// Places a bubble of `height` in `centre`: 72px above the bottom, stepped
/// up to clear the caret's line and the lines it is about, and into the
/// thread's room when that would push it off the top (§5.3).
fn bubble_placement(
    centre: Bounds<Pixels>,
    height: Pixels,
    keep_clear: &[Bounds<Pixels>],
) -> Placement {
    let mut bottom = px(BUBBLE_BOTTOM);
    // Every rect in the way pushes the bubble above itself; one round per
    // rect settles it.
    for _ in 0..=keep_clear.len() {
        let bubble_bottom = centre.bottom() - bottom;
        let bubble_top = bubble_bottom - height;
        let blocking = keep_clear
            .iter()
            .filter(|rect| rect.bottom() > bubble_top && rect.top() < bubble_bottom)
            .map(|rect| rect.top())
            .fold(None, |lowest: Option<Pixels>, top| {
                Some(lowest.map_or(top, |lowest| lowest.min(top)))
            });
        match blocking {
            Some(top) => bottom = centre.bottom() - top + px(CARET_CLEARANCE),
            None => break,
        }
    }
    if centre.bottom() - bottom - height < centre.top() {
        Placement::Room
    } else {
        Placement::Above(bottom)
    }
}

/// Where the Thock Plus connection stands, as the panel last learned it.
enum PlusConnection {
    /// The keychain is still being read.
    Loading,
    Disconnected,
    Connected {
        credential: Credential,
        entitlement: Entitlement,
        /// The "running low" toast fires once per crossing, not per poll.
        warned_low: bool,
    },
    /// The backend turned this credential off; the message is its sentence.
    Revoked(SharedString),
}

/// What the entitlement is read with.
#[derive(Clone)]
enum Credential {
    Plus(String),
    /// An editing computer's, which is good for the Thock Agent only (V65
    /// §7.8).
    Agent {
        secret: Secret,
        vault_id: String,
    },
}

impl Credential {
    fn as_str(&self) -> &str {
        match self {
            Self::Plus(credential) => credential,
            Self::Agent { secret, .. } => secret.as_str(),
        }
    }
}

struct ChatSession {
    title: SharedString,
    thread: Entity<AcpThread>,
    /// Kept alive for the session: dropping the last handle ends the agent
    /// process.
    connection: Rc<dyn AgentConnection>,
    /// The model tier the process was launched with; a new chat reuses the
    /// process only when it runs the conversation tier.
    tier: ModelTier,
    turns: u32,
    max_turns: u32,
    /// V26 §5.5: per-call failures are invisible, but a turn that could not
    /// finish gets one plain-language line, with a retry when we still hold
    /// the message that started it.
    turn_failure: Option<TurnFailure>,
    /// The last message sent, kept for the retry affordance.
    last_sent: Option<String>,
    /// Whether the first message is a ritual's kickoff prompt, which shows
    /// as a marker rather than as your bubble (V44 decision 7).
    kickoff: bool,
    /// Where a sheet's answers go for the `sort` tool to read (V47 §5.2).
    answers_dir: PathBuf,
    _subscriptions: Vec<Subscription>,
}

struct TurnFailure {
    message: SharedString,
    retryable: bool,
}

/// One row of the thread after the fold (V44 decision 5). The rows are
/// derived on every read — the thread stays the source of truth — and a
/// receipt is keyed by its first tool call so expansion and selection
/// survive a run that grows while a turn streams.
enum ChatItem {
    /// "You started Wrap Today": a ritual's kickoff prompt, which you never
    /// typed (decision 7).
    Kickoff(usize),
    /// Your bubble.
    User(usize),
    /// Thock's reply: the last message before the turn stopped for you.
    Reply(usize),
    /// What the turn did, as one line that expands in place.
    Receipt {
        key: acp::ToolCallId,
        calls: Vec<(usize, acp::ToolCallId)>,
    },
    /// One row of an open receipt: a call, selectable so `enter` opens its
    /// note at its line (decision 14).
    Row {
        receipt: acp::ToolCallId,
        index: usize,
        id: acp::ToolCallId,
    },
    /// A question that stopped the turn for you.
    Question(usize),
    /// The turn is still running: its calls so far feed the live line, and
    /// its prose waits for the stop (decision 6).
    Typing {
        calls: Vec<(usize, acp::ToolCallId)>,
    },
}

impl ChatItem {
    /// The selection key; the typing bubble can't be selected.
    fn key(&self) -> Option<ItemKey> {
        match self {
            ChatItem::Kickoff(index)
            | ChatItem::User(index)
            | ChatItem::Reply(index)
            | ChatItem::Question(index) => Some(ItemKey::Entry(*index)),
            ChatItem::Receipt { key, .. } => Some(ItemKey::Receipt(key.clone())),
            ChatItem::Row { id, .. } => Some(ItemKey::Call(id.clone())),
            ChatItem::Typing { .. } => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum ItemKey {
    Entry(usize),
    Receipt(acp::ToolCallId),
    Call(acp::ToolCallId),
}

/// How one thread entry takes part in the fold.
enum EntryShape {
    User,
    /// Prose from Thock.
    Assistant,
    Tool(acp::ToolCallId),
    /// A question that stops the turn until it is answered.
    Question {
        answered: bool,
    },
    /// Renders nothing and folds into nothing: a thought-only message, a
    /// plan, a compaction note.
    Hidden,
}

/// A question still waiting for you: an elicitation, an `ask` request, or a
/// `sort` request, keyed by its `pi-ui-*` request id.
#[derive(Clone)]
enum PendingQuestion {
    Elicitation(ElicitationEntryId),
    Ask(acp::ToolCallId),
    Sort(acp::ToolCallId),
}

/// pi-acp carries a Pi extension's `select` as a permission request whose
/// tool call id starts with this; the chat shows it as chips (V44 §5.5).
const ASK_REQUEST_PREFIX: &str = "pi-ui-";

fn is_ask_request(id: &acp::ToolCallId) -> bool {
    id.0.starts_with(ASK_REQUEST_PREFIX)
}

/// The model's own `ask` tool call, which the request above answers for it.
/// It has nothing to show and nothing to count.
fn is_ask_call(tool_call: &ToolCall) -> bool {
    tool_call
        .raw_input
        .as_ref()
        .is_some_and(|input| input.get("question").is_some() && input.get("options").is_some())
}

/// The chips an `ask` request offers, in order.
fn ask_options(options: &PermissionOptions) -> Vec<&acp::PermissionOption> {
    match options {
        PermissionOptions::Flat(options) => options.iter().collect(),
        _ => Vec::new(),
    }
}

/// The `select` title the `sort` tool raises, `sort:<toolCallId>`, which
/// ties the request to the call carrying the sheet (V47 §5.2).
const SORT_REQUEST_PREFIX: &str = "sort:";

/// The model's own `sort` tool call, whose arguments are the sheet. Like
/// `ask`'s, it has nothing to show and nothing to count.
fn is_sort_call(tool_call: &ToolCall) -> bool {
    tool_call
        .raw_input
        .as_ref()
        .is_some_and(|input| input.get("question").is_some() && input.get("groups").is_some())
}

/// The `sort` call a `pi-ui-*` request holds the turn for, read from the
/// request's title.
fn sort_call_id(request: &ToolCall) -> Option<acp::ToolCallId> {
    if !is_ask_request(&request.id) {
        return None;
    }
    let title = request.raw_input.as_ref()?.get("title")?.as_str()?;
    let id = title.strip_prefix(SORT_REQUEST_PREFIX)?;
    (!id.is_empty()).then(|| acp::ToolCallId::from(id.to_string()))
}

/// The `select` title the `tagged` tool raises, `tagged:<toolCallId>`: the
/// chat answers it from the tag index without showing it (V59 §5.4).
const TAGGED_REQUEST_PREFIX: &str = "tagged:";

/// The model's own `tagged` tool call, whose arguments are the query. The
/// lines it gets back are the tool's result, so it shows nothing.
fn is_tagged_call(tool_call: &ToolCall) -> bool {
    tool_call.raw_input.as_ref().is_some_and(|input| {
        input.get("tag").is_some_and(serde_json::Value::is_string)
            && input.get("question").is_none()
    })
}

/// The `tagged` call a `pi-ui-*` request holds the turn for. The title
/// alone is not enough: only a request naming a real `tagged` call in the
/// thread is answered silently, so a question the model happens to title
/// `tagged:…` still reaches the person.
fn tagged_call_id(thread: &AcpThread, request: &ToolCall) -> Option<acp::ToolCallId> {
    if !is_ask_request(&request.id) {
        return None;
    }
    let title = request.raw_input.as_ref()?.get("title")?.as_str()?;
    let id = title.strip_prefix(TAGGED_REQUEST_PREFIX)?;
    if id.is_empty() {
        return None;
    }
    let id = acp::ToolCallId::from(id.to_string());
    let (_, call) = thread.tool_call(&id)?;
    is_tagged_call(call).then_some(id)
}

/// Picks the `tagged` request's one option, so the tool reads its answers
/// file (or finds none and says the index didn't answer).
fn release_tagged_request(
    thread: &mut AcpThread,
    request_id: &acp::ToolCallId,
    cx: &mut Context<AcpThread>,
) {
    let outcome = thread.tool_call(request_id).and_then(|(_, request)| {
        let ToolCallStatus::WaitingForConfirmation { options, .. } = &request.status else {
            return None;
        };
        ask_options(options)
            .first()
            .map(|option| SelectedPermissionOutcome::new(option.option_id.clone(), option.kind))
    });
    if let Some(outcome) = outcome {
        thread.authorize_tool_call(request_id.clone(), outcome, cx);
    }
}

/// The answers file the `sort` tool reads for a call, inside the session's
/// answers folder. The id comes from the model's provider, so anything but
/// `[A-Za-z0-9_-]` becomes `_`, exactly as `ask.ts` names it; that also keeps
/// the file inside the folder.
fn sort_answers_file(answers_dir: &Path, call_id: &acp::ToolCallId) -> PathBuf {
    let name: String = call_id
        .0
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    answers_dir.join(format!("{name}.json"))
}

/// A `sort` sheet (V47 §5.1), as the model called the tool.
#[derive(Clone, Debug, Deserialize, PartialEq)]
struct SortSheet {
    question: String,
    groups: Vec<SortGroup>,
    #[serde(default)]
    footnote: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct SortGroup {
    title: String,
    choices: Vec<String>,
    items: Vec<SortItem>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct SortItem {
    id: String,
    text: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    suggested: Option<String>,
}

/// One row of a sheet: its group and the item.
struct SheetRow<'a> {
    group: &'a SortGroup,
    item: &'a SortItem,
}

impl SortSheet {
    /// The sheet in a call's arguments, once they form a whole one the tool
    /// would accept. Arguments still streaming in, or a call the tool will
    /// refuse, show nothing (R1b).
    fn parse(raw_input: &serde_json::Value) -> Option<Self> {
        let sheet: SortSheet = serde_json::from_value(raw_input.clone()).ok()?;
        let mut ids = HashSet::default();
        let groups_valid = (1..=3).contains(&sheet.groups.len())
            && sheet.groups.iter().all(|group| {
                (2..=6).contains(&group.choices.len())
                    && group.items.iter().all(|item| {
                        ids.insert(item.id.as_str())
                            && item
                                .suggested
                                .as_ref()
                                .is_none_or(|suggested| group.choices.contains(suggested))
                    })
            });
        (groups_valid && (1..=40).contains(&ids.len())).then_some(sheet)
    }

    fn rows(&self) -> Vec<SheetRow<'_>> {
        self.groups
            .iter()
            .flat_map(|group| group.items.iter().map(move |item| SheetRow { group, item }))
            .collect()
    }

    /// Each row's choice: what you set, or else what the agent suggested.
    fn answers(&self, set: &HashMap<String, usize>) -> Vec<Option<usize>> {
        self.rows()
            .iter()
            .map(|row| {
                set.get(&row.item.id).copied().or_else(|| {
                    let suggested = row.item.suggested.as_ref()?;
                    row.group
                        .choices
                        .iter()
                        .position(|choice| choice == suggested)
                })
            })
            .collect()
    }

    /// What the tool reads back: every item's id and the label of its
    /// choice. `None` while a row still needs you.
    fn answers_json(&self, set: &HashMap<String, usize>) -> Option<String> {
        let answers = self
            .rows()
            .iter()
            .zip(self.answers(set))
            .map(|(row, answer)| {
                let label = row.group.choices.get(answer?)?;
                Some((row.item.id.clone(), label.clone()))
            })
            .collect::<Option<BTreeMap<String, String>>>()?;
        serde_json::to_string(&answers).ok()
    }

    /// The line the sheet folds into once applied (§4.3): how many rows
    /// took each choice, in the order the choices are listed.
    fn receipt(&self, set: &HashMap<String, usize>) -> String {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for group in &self.groups {
            for choice in &group.choices {
                if !counts.iter().any(|(label, _)| *label == choice.as_str()) {
                    counts.push((choice.as_str(), 0));
                }
            }
        }
        let rows = self.rows();
        for (row, answer) in rows.iter().zip(self.answers(set)) {
            let Some(label) = answer.and_then(|answer| row.group.choices.get(answer)) else {
                continue;
            };
            if let Some((_, count)) = counts.iter_mut().find(|(seen, _)| *seen == label) {
                *count += 1;
            }
        }
        let counted = counts
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(label, count)| format!("{count} {label}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Sorted {}: {counted}", rows.len())
    }
}

/// The sheet's last line: how many rows are set and how many need you.
fn sheet_tally(answers: &[Option<usize>]) -> String {
    let set = answers.iter().filter(|answer| answer.is_some()).count();
    match answers.len() - set {
        0 => format!("{set} set"),
        needs_you => format!("{set} set · {needs_you} needs you"),
    }
}

/// Where you are in a pending sheet: the selected row, and the rows you set
/// yourself, by item id. A row you haven't touched keeps the agent's
/// suggestion, so nothing is copied out of the call and nothing goes stale
/// while its arguments finish arriving.
#[derive(Default)]
struct SheetState {
    selected: usize,
    set: HashMap<String, usize>,
    /// The answers are being written; a second `enter` must not send twice.
    applying: bool,
}

fn entry_shape(entry: &AgentThreadEntry, thread: &AcpThread) -> EntryShape {
    match entry {
        AgentThreadEntry::UserMessage(_) => EntryShape::User,
        AgentThreadEntry::AssistantMessage(message) => {
            if message
                .chunks
                .iter()
                .any(|chunk| matches!(chunk, AssistantMessageChunk::Message { .. }))
            {
                EntryShape::Assistant
            } else {
                EntryShape::Hidden
            }
        }
        AgentThreadEntry::ToolCall(tool_call) if tagged_call_id(thread, tool_call).is_some() => {
            EntryShape::Hidden
        }
        AgentThreadEntry::ToolCall(tool_call) if is_ask_request(&tool_call.id) => {
            EntryShape::Question {
                answered: !matches!(
                    tool_call.status,
                    ToolCallStatus::WaitingForConfirmation { .. }
                ),
            }
        }
        AgentThreadEntry::ToolCall(tool_call)
            if is_ask_call(tool_call) || is_sort_call(tool_call) || is_tagged_call(tool_call) =>
        {
            EntryShape::Hidden
        }
        AgentThreadEntry::ToolCall(tool_call) => EntryShape::Tool(tool_call.id.clone()),
        AgentThreadEntry::Elicitation(id) => EntryShape::Question {
            answered: thread.elicitation(id).is_none_or(|(_, elicitation)| {
                !matches!(elicitation.status, ElicitationStatus::Pending { .. })
            }),
        },
        AgentThreadEntry::CompletedPlan(_) | AgentThreadEntry::ContextCompaction(_) => {
            EntryShape::Hidden
        }
    }
}

/// Folds the thread into rows (V44 §5.4). A turn runs from your message (or
/// the kickoff) until it stops for you: your next message, a question, or
/// the end of the thread. Only its last message is the reply; every earlier
/// message and every tool call folds into its receipt. While the thread is
/// `live` the open turn shows the typing bubble instead, and nothing before
/// your first message renders (decision 8).
fn build_items(
    shapes: impl IntoIterator<Item = EntryShape>,
    ritual_kickoff: bool,
    live: bool,
) -> Vec<ChatItem> {
    let mut items = Vec::new();
    let mut started = false;
    let mut reply = None;
    let mut calls: Vec<(usize, acp::ToolCallId)> = Vec::new();
    let mut waiting = false;
    let flush = |items: &mut Vec<ChatItem>,
                 reply: &mut Option<usize>,
                 calls: &mut Vec<(usize, acp::ToolCallId)>| {
        if let Some(index) = reply.take() {
            items.push(ChatItem::Reply(index));
        }
        if let Some((_, first)) = calls.first() {
            items.push(ChatItem::Receipt {
                key: first.clone(),
                calls: std::mem::take(calls),
            });
        }
    };
    for (index, shape) in shapes.into_iter().enumerate() {
        match shape {
            EntryShape::User => {
                flush(&mut items, &mut reply, &mut calls);
                let kickoff = ritual_kickoff && !started;
                started = true;
                waiting = false;
                items.push(if kickoff {
                    ChatItem::Kickoff(index)
                } else {
                    ChatItem::User(index)
                });
            }
            _ if !started => {}
            EntryShape::Assistant => {
                reply = Some(index);
                waiting = false;
            }
            EntryShape::Tool(id) => {
                calls.push((index, id));
                waiting = false;
            }
            EntryShape::Question { answered } => {
                flush(&mut items, &mut reply, &mut calls);
                items.push(ChatItem::Question(index));
                waiting = !answered;
            }
            EntryShape::Hidden => {}
        }
    }
    if live && started && !waiting {
        items.push(ChatItem::Typing { calls });
    } else {
        flush(&mut items, &mut reply, &mut calls);
    }
    items
}

/// The tool calls of a receipt, as the summary line needs them.
fn summary_calls(
    calls: &[(usize, acp::ToolCallId)],
    entries: &[AgentThreadEntry],
    vault_root: Option<&Path>,
) -> Vec<SummaryCall> {
    calls
        .iter()
        .filter_map(|(index, _)| match entries.get(*index) {
            Some(AgentThreadEntry::ToolCall(tool_call)) => Some(SummaryCall {
                kind: tool_call.kind,
                note: tool_call
                    .locations
                    .first()
                    .map(|location| vault_relative_label(&location.path, vault_root)),
            }),
            _ => None,
        })
        .collect()
}

/// What the summary line needs from one tool call: its kind and the
/// vault-relative note it touched, if any.
struct SummaryCall {
    kind: acp::ToolKind,
    note: Option<String>,
}

/// Composes the activity line (V26 §5.2): deterministic, from the run's
/// tool kinds, with a small closed vocabulary written for a note-taker.
/// Writes win over looks, looks over everything else; `live` switches the
/// line to present tense while the run is still going.
fn summarize_activity(calls: &[SummaryCall], live: bool) -> String {
    let is_write = |kind: &acp::ToolKind| {
        matches!(
            kind,
            acp::ToolKind::Edit | acp::ToolKind::Delete | acp::ToolKind::Move
        )
    };
    let writes: Vec<&SummaryCall> = calls.iter().filter(|call| is_write(&call.kind)).collect();
    if !writes.is_empty() {
        let mut notes: Vec<&str> = writes
            .iter()
            .filter_map(|call| call.note.as_deref())
            .collect();
        notes.sort_unstable();
        notes.dedup();
        let all_deletes = writes
            .iter()
            .all(|call| matches!(call.kind, acp::ToolKind::Delete));
        return match notes.as_slice() {
            [note] if all_deletes => {
                if live {
                    format!("Removing {note}…")
                } else {
                    format!("Removed {note}")
                }
            }
            [note] => {
                if live {
                    format!("Updating {note}…")
                } else {
                    format!("Updated {note}")
                }
            }
            [] => {
                if live {
                    "Updating your notes…".to_string()
                } else {
                    "Updated your notes".to_string()
                }
            }
            notes => {
                if live {
                    "Updating your notes…".to_string()
                } else {
                    format!("Updated {} notes", notes.len())
                }
            }
        };
    }
    let looks: Vec<&SummaryCall> = calls
        .iter()
        .filter(|call| {
            matches!(
                call.kind,
                acp::ToolKind::Read | acp::ToolKind::Search | acp::ToolKind::Fetch
            )
        })
        .collect();
    if !looks.is_empty() {
        let mut notes: Vec<&str> = looks
            .iter()
            .filter_map(|call| call.note.as_deref())
            .collect();
        notes.sort_unstable();
        notes.dedup();
        let only_reads = looks
            .iter()
            .all(|call| matches!(call.kind, acp::ToolKind::Read));
        if let ([note], true) = (notes.as_slice(), only_reads) {
            return if live {
                format!("Looking at {note}…")
            } else {
                format!("Looked at {note}")
            };
        }
        return if live {
            "Looking through your notes…".to_string()
        } else {
            "Looked through your notes".to_string()
        };
    }
    if live {
        "Working behind the scenes…".to_string()
    } else {
        "Worked behind the scenes".to_string()
    }
}

/// V26 §5.3: every path shown is vault-relative. Outside-vault paths (which
/// the sandbox should prevent) fall back to the file name alone so an
/// absolute path never reaches the transcript.
fn vault_relative_label(path: &Path, vault_root: Option<&Path>) -> String {
    if let Some(relative) = vault_root.and_then(|root| path.strip_prefix(root).ok()) {
        return relative.display().to_string();
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "a file".to_string())
}

/// The verb of a receipt row (V44 §5.4) and whether the call changed a
/// note, which sets the verb in amber.
fn row_verb(kind: &acp::ToolKind) -> (&'static str, bool) {
    match kind {
        acp::ToolKind::Read => ("read", false),
        acp::ToolKind::Search => ("searched", false),
        acp::ToolKind::Fetch => ("looked up", false),
        acp::ToolKind::Edit => ("changed", true),
        acp::ToolKind::Delete => ("removed", true),
        acp::ToolKind::Move => ("moved", true),
        acp::ToolKind::Execute => ("ran", false),
        acp::ToolKind::Think => ("thought", false),
        _ => ("did", false),
    }
}

fn is_change(entry: Option<&AgentThreadEntry>) -> bool {
    matches!(
        entry,
        Some(AgentThreadEntry::ToolCall(tool_call)) if row_verb(&tool_call.kind).1
    )
}

/// The face Thock speaks in (V44 §5.7); yours is the UI face.
const THOCK_FACE: &str = "Petrona";

/// The text of a reply: its prose chunks, in order.
fn reply_text(message: &acp_thread::AssistantMessage, cx: &App) -> String {
    message
        .chunks
        .iter()
        .filter_map(|chunk| match chunk {
            AssistantMessageChunk::Message { block, .. } => block.text_content(cx),
            _ => None,
        })
        .collect::<Vec<_>>()
        .concat()
}

/// A reply split at blank lines, one bubble each (V44 §5.4). Blank lines
/// inside a fenced code block don't split.
fn paragraphs(source: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let mut in_fence = false;
    for line in source.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if line.trim().is_empty() && !in_fence {
            if !current.trim().is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            current.clear();
            continue;
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    if !current.trim().is_empty() {
        paragraphs.push(current);
    }
    paragraphs
}

/// The bubbles of one reply, rebuilt when its text changes.
struct ReplyBubbles {
    source: String,
    paragraphs: Vec<Entity<Markdown>>,
}

/// The day marks above turns (V44 §5.4): the first turn, a turn more than
/// thirty minutes after the previous one, and a turn on a new day. Turns
/// are keyed by the entry that started them.
fn day_marks(
    turn_times: &BTreeMap<usize, DateTime<Local>>,
    today: NaiveDate,
) -> BTreeMap<usize, String> {
    let mut marks = BTreeMap::new();
    let mut previous: Option<DateTime<Local>> = None;
    for (&index, &time) in turn_times {
        let gap = previous.is_none_or(|previous| {
            time.date_naive() != previous.date_naive() || time - previous > TimeDelta::minutes(30)
        });
        if gap {
            let day = if time.date_naive() == today {
                "TODAY".to_string()
            } else {
                time.format("%A").to_string().to_uppercase()
            };
            marks.insert(index, format!("{day} · {}", time.format("%H:%M")));
        }
        previous = Some(time);
    }
    marks
}

/// Lining-up digits for the day marks.
fn tabular_numerals() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
}

/// The shapes of elicitation this panel can answer inline (V26 §5.7). Pi
/// asks single questions, so a one-property form covers the real traffic;
/// anything richer degrades to a plain accept/decline.
enum ElicitationShape {
    Choice {
        property: String,
        options: Vec<(String, String)>,
    },
    Text {
        property: String,
    },
    Link {
        url: String,
    },
    Confirm,
}

fn elicitation_shape(request: &acp::CreateElicitationRequest) -> ElicitationShape {
    match &request.mode {
        acp::ElicitationMode::Url(url_mode) => ElicitationShape::Link {
            url: url_mode.url.clone(),
        },
        acp::ElicitationMode::Form(form) => {
            let schema = &form.requested_schema;
            let mut properties = schema.properties.iter();
            match (properties.next(), properties.next()) {
                (Some((name, acp::ElicitationPropertySchema::String(string_schema))), None) => {
                    if let Some(one_of) = &string_schema.one_of {
                        ElicitationShape::Choice {
                            property: name.clone(),
                            options: one_of
                                .iter()
                                .map(|option| (option.value.clone(), option.title.clone()))
                                .collect(),
                        }
                    } else if let Some(values) = &string_schema.enum_values {
                        ElicitationShape::Choice {
                            property: name.clone(),
                            options: values
                                .iter()
                                .map(|value| (value.clone(), value.clone()))
                                .collect(),
                        }
                    } else {
                        ElicitationShape::Text {
                            property: name.clone(),
                        }
                    }
                }
                _ => ElicitationShape::Confirm,
            }
        }
        _ => ElicitationShape::Confirm,
    }
}

struct ConnectFlow {
    code_editor: Entity<Editor>,
    busy: bool,
    error: Option<SharedString>,
}

enum PanelView {
    Chat,
    Connect(ConnectFlow),
}

/// What `launch` decided from the connection state, resolved before any
/// mutation so the borrow of the state ends first.
enum LaunchPlan {
    Wait,
    Connect,
    Refuse(String),
    FallBack(String),
    Go { api_key: String, model: String },
}

pub struct ChatPanel {
    workspace: WeakEntity<Workspace>,
    /// The window the panel lives in, for launches that resume from an async
    /// completion (the keychain read, the connect flow) without a caller's
    /// window in hand.
    window_handle: AnyWindowHandle,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    /// The thread is open: Talking (§5.2).
    thread_open: bool,
    /// What waits for you while the thread is folded (§5.2).
    waiting: Option<Waiting>,
    /// Whether what waits floats as a bubble, or sits folded in the
    /// pebble's dot.
    bubble_up: bool,
    /// Where focus was before the chat took it, given back on fold.
    previous_focus: Option<FocusHandle>,
    /// The centre group's bounds from the last paint, for the room rules
    /// (§5.3).
    centre_bounds: Bounds<Pixels>,
    /// The active note, whose edits drive the pause rule (§5.2).
    active_editor: Option<WeakEntity<Editor>>,
    editor_subscription: Option<Subscription>,
    /// Set while you type: from an edit until two seconds pass without one.
    typing: Option<Task<()>>,
    /// Counts what has waited for you, so a bubble you folded stays folded
    /// until something new arrives.
    waiting_generation: u64,
    suppressed: Option<u64>,
    /// Folds a reply's bubble into the dot once it has lingered (§5.2).
    reply_linger: Option<Task<()>>,
    /// Whether the window is in front; a reply lingers only while it is.
    window_active: bool,
    /// The Needs-you bubble's height from its last paint, to place it.
    bubble_height: Pixels,
    /// The bubble couldn't clear the caret's line and took the thread's
    /// room (§5.3).
    bubble_needs_room: bool,
    /// The lines the thread is about (§5.6), from every reply and change.
    mentions: Vec<Mention>,
    /// Where those lines are in the open notes.
    underlines: Vec<Underline>,
    /// The notes open somewhere in the centre, vault-relative, so a mention
    /// of a closed one can be quoted instead (§5.5).
    open_notes: HashSet<PathBuf>,
    /// The editors last told to underline, so they can be told to stop.
    underlined_editors: Vec<WeakEntity<Editor>>,
    /// What the editors were last told, (the entry at full strength, whether
    /// anything shows), so they are told again only on a change.
    underline_state: Option<(Option<usize>, bool)>,
    /// The bubble under the mouse, whose lines light up (§5.6).
    hovered_entry: Option<usize>,
    vault_status: VaultStatus,
    connection: PlusConnection,
    /// Dropped when the connection is read again, so that an old answer can't
    /// replace a newer one.
    connection_load: Option<Task<()>>,
    /// The owner's name when the vault is a copy, whose Thock Plus is the
    /// owner's. `None` until that is known.
    copied_from: Option<Option<SharedString>>,
    /// An agent credential is kept here, whether or not the server could be
    /// asked with it.
    has_agent_credential: bool,
    /// The explicit `[agent] mode` choice, if any.
    mode: Option<ConnectionMode>,
    view: PanelView,
    session: Option<ChatSession>,
    /// What the launch is doing while there is no session to show yet.
    starting: Option<SharedString>,
    /// The launch being set up, shown in the thread straight away: starting
    /// the agent takes seconds, and what you sent must not vanish meanwhile.
    /// It gives way once the thread has rows of its own.
    opening: Option<LaunchRequest>,
    message_editor: Entity<Editor>,
    scroll_handle: ScrollHandle,
    /// The selected row, keyed so it survives the re-fold while a turn
    /// streams: receipts by tool call id, everything else by its entry index
    /// (entries only append while a turn streams).
    selected: Option<ItemKey>,
    /// The receipts whose rows are open, by receipt key.
    expanded_receipts: HashSet<acp::ToolCallId>,
    /// The highlighted option per pending choice elicitation.
    elicitation_choices: HashMap<ElicitationEntryId, usize>,
    /// Single-line editors for pending free-text elicitations.
    elicitation_editors: HashMap<ElicitationEntryId, Entity<Editor>>,
    /// The highlighted chip per pending `ask` request.
    ask_choices: HashMap<acp::ToolCallId, usize>,
    /// The label you picked per answered `ask` request, shown as your
    /// bubble, and the receipt line of each applied sheet.
    ask_answers: HashMap<acp::ToolCallId, SharedString>,
    /// Where you are in each pending `sort` sheet, by request id.
    sheets: HashMap<acp::ToolCallId, SheetState>,
    /// The sheet's own scroll, so a long one keeps its selected row in view.
    sheet_scroll: ScrollHandle,
    /// Thock's replies as bubbles (§5.4), by entry index.
    bubbles: HashMap<usize, ReplyBubbles>,
    /// When each turn started, by the entry that started it: your message,
    /// or the question you answered. The thread keeps no times of its own.
    turn_times: BTreeMap<usize, DateTime<Local>>,
    /// Whether the allowance bar is showing; off by default so the balance
    /// is a glance away, not a permanent fixture.
    show_usage: bool,
    /// A launch that is waiting on the connect flow or the keychain read.
    pending_launch: Option<LaunchRequest>,
    /// The highlighted chip of a pair without a question behind it: the
    /// connect bubble's (§5.11) or an opener's (§5.8).
    pair_choice: usize,
    /// How many chips the last frame's key context gave keys to. A chip's
    /// keycap is looked up in the frame before, so a change draws one more.
    keyed_chips: Option<usize>,
    /// The conversation Thock wants to start, until it is answered (§5.8).
    opener: Option<Opener>,
    /// Set while the page isn't quiet enough for the opener: eight seconds
    /// from its offer or the last edit.
    opener_pause: Option<Task<()>>,
    /// Folds an opener left alone into the dot (§5.8).
    opener_linger: Option<Task<()>>,
    /// The day's nudge offers and snoozes (V52 §4.2), once the vault's
    /// ledger is loaded.
    nudge_ledger: Option<Ledger>,
    /// The hourly evaluation (V52 §4.3).
    nudge_tick: Option<Task<()>>,
    /// The ledger write in flight; the newest state owns the record.
    nudge_save: Option<Task<()>>,
    /// A pinned clock for the nudges, so tests can set the day and hour.
    nudge_now: Option<NaiveDateTime>,
    _subscriptions: Vec<Subscription>,
}

impl ChatPanel {
    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let workspace_entity = cx.entity();
        cx.new(|cx| {
            let project_subscription = cx.subscribe(&project, |this: &mut Self, _, event, cx| {
                if matches!(
                    event,
                    project::Event::WorktreeAdded(_)
                        | project::Event::WorktreeRemoved(_)
                        | project::Event::WorktreeUpdatedEntries(..)
                ) {
                    this.refresh_vault_status(cx);
                }
            });
            let workspace_subscription = cx.subscribe(
                &workspace_entity,
                |this: &mut Self, _, event: &workspace::Event, cx| match event {
                    workspace::Event::ActiveItemChanged => {
                        this.track_active_editor(cx);
                        this.resolve_underlines(cx);
                    }
                    // The set of open notes changed: the underlines follow.
                    workspace::Event::ItemAdded { .. }
                    | workspace::Event::ItemRemoved { .. }
                    | workspace::Event::PaneAdded(_)
                    | workspace::Event::PaneRemoved => this.resolve_underlines(cx),
                    _ => {}
                },
            );
            let message_editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(1, 8, window, cx);
                editor.set_placeholder_text("Message Thock", window, cx);
                editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
                editor
            });
            let focus_handle = cx.focus_handle();
            // Focus leaving for a note folds a bubble into the dot (§5.2). The
            // thread stays open so you can write beside it; only the summon
            // key, the pebble or `escape` fold it.
            let focus_out =
                cx.on_focus_out(&focus_handle, window, |this: &mut Self, _, window, cx| {
                    if this.bubble_up && !this.focus_handle.contains_focused(window, cx) {
                        this.fold_quietly(cx);
                    }
                });
            // A reply that lands while you're in another app waits for you to
            // come back before its seconds start (§5.2).
            let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                this.window_active = window.is_window_active();
                if this.window_active {
                    this.linger_reply(cx);
                } else {
                    this.reply_linger = None;
                }
            });
            let mut this = Self {
                workspace: weak_workspace,
                window_handle: window.window_handle(),
                project,
                focus_handle,
                thread_open: false,
                waiting: None,
                bubble_up: false,
                previous_focus: None,
                centre_bounds: Bounds::default(),
                active_editor: None,
                editor_subscription: None,
                typing: None,
                waiting_generation: 0,
                suppressed: None,
                reply_linger: None,
                window_active: window.is_window_active(),
                bubble_height: px(160.),
                bubble_needs_room: false,
                mentions: Vec::new(),
                underlines: Vec::new(),
                open_notes: HashSet::default(),
                underlined_editors: Vec::new(),
                underline_state: None,
                hovered_entry: None,
                vault_status: VaultStatus::NotAVault,
                connection: PlusConnection::Loading,
                connection_load: None,
                copied_from: None,
                has_agent_credential: false,
                mode: None,
                view: PanelView::Chat,
                session: None,
                starting: None,
                opening: None,
                message_editor,
                scroll_handle: ScrollHandle::new(),
                selected: None,
                expanded_receipts: HashSet::default(),
                elicitation_choices: HashMap::default(),
                elicitation_editors: HashMap::default(),
                ask_choices: HashMap::default(),
                ask_answers: HashMap::default(),
                sheets: HashMap::default(),
                sheet_scroll: ScrollHandle::new(),
                bubbles: HashMap::default(),
                turn_times: BTreeMap::new(),
                show_usage: false,
                pending_launch: None,
                pair_choice: 0,
                keyed_chips: None,
                opener: None,
                opener_pause: None,
                opener_linger: None,
                nudge_ledger: None,
                nudge_tick: None,
                nudge_save: None,
                nudge_now: None,
                _subscriptions: vec![
                    project_subscription,
                    workspace_subscription,
                    focus_out,
                    activation,
                    cx.observe_global::<AgentCredentialEpoch>(Self::load_connection),
                ],
            };
            this.refresh_vault_status(cx);
            this.load_connection(cx);
            let observed = this.project.clone();
            vault_role::observe(&observed, cx, |this, cx| {
                if this.copied_from != vault_role::copied_from(&this.project, cx) {
                    this.load_connection(cx);
                }
            });
            // The workspace is still leased by the observer constructing this
            // view; look at its active note once that lease is returned.
            let chat = cx.weak_entity();
            cx.defer(move |cx| {
                chat.update(cx, |this, cx| this.track_active_editor(cx))
                    .log_err();
            });
            this
        })
    }

    /// Follows the active note (§5.2): its edits fold what floats and drive
    /// the pause timer. The composer is an editor too, but it is never the
    /// workspace's active item.
    fn track_active_editor(&mut self, cx: &mut Context<Self>) {
        let editor = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx));
        let Some(editor) = editor else {
            self.active_editor = None;
            self.editor_subscription = None;
            return;
        };
        if self
            .active_editor
            .as_ref()
            .is_some_and(|active| active.entity_id() == editor.entity_id())
        {
            return;
        }
        self.editor_subscription = Some(cx.subscribe(&editor, |this, _, event, cx| {
            // `Edited` is the editor's own transaction. `BufferEdited` also
            // fires when a note reloads after the agent wrote to it, and
            // Thock's own tick must never read as you typing.
            if let EditorEvent::Edited { .. } = event {
                this.note_edited(cx);
            }
        }));
        self.active_editor = Some(editor.downgrade());
    }

    /// You typed in the note (§5.2): a bubble that was up folds into the dot
    /// and stays folded, and whatever waits floats up only after two seconds
    /// without another edit. An open thread stays open beside the note.
    fn note_edited(&mut self, cx: &mut Context<Self>) {
        if self.bubble_up {
            self.fold_quietly(cx);
        }
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(EDIT_PAUSE).await;
            this.update(cx, |this, cx| this.paused(cx)).ok();
        }));
        // An opener's eight quiet seconds start over.
        self.wait_to_open(cx);
    }

    fn paused(&mut self, cx: &mut Context<Self>) {
        self.typing = None;
        self.float_if_due(cx);
    }

    /// Floats what waits, unless you are typing, folded it yourself, or have
    /// the thread open (§5.2). A reply lingers eight seconds, then folds into
    /// the dot by itself.
    fn float_if_due(&mut self, cx: &mut Context<Self>) {
        if self.thread_open || self.bubble_up || self.typing.is_some() {
            return;
        }
        if self.waiting.is_none() || self.suppressed == Some(self.waiting_generation) {
            return;
        }
        self.bubble_up = true;
        self.linger_reply(cx);
        cx.notify();
    }

    /// Starts a floating reply's eight seconds, counted only while the
    /// window is in front so the reply is never folded before you saw it.
    fn linger_reply(&mut self, cx: &mut Context<Self>) {
        if self.waiting != Some(Waiting::Reply) || !self.bubble_up || !self.window_active {
            return;
        }
        self.reply_linger = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REPLY_LINGER).await;
            this.update(cx, |this, cx| {
                if this.waiting == Some(Waiting::Reply) && this.bubble_up {
                    this.bubble_up = false;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// The caret's line in the active note, in window coordinates, for a
    /// bubble to clear (§5.3).
    fn caret_line(&self, window: &mut Window, cx: &mut App) -> Option<Bounds<Pixels>> {
        let editor = self.active_editor.as_ref()?.upgrade()?;
        editor.update(cx, |editor, cx| {
            let bounds = *editor.last_bounds()?;
            let snapshot = editor.snapshot(window, cx);
            let head = editor
                .selections
                .newest_display(&snapshot.display_snapshot)
                .head();
            let top = editor.display_to_pixel_point(head, &snapshot, window, cx)?;
            let next_row = DisplayPoint::new(DisplayRow(head.row().0 + 1), 0);
            let below = editor.display_to_pixel_point(next_row, &snapshot, window, cx)?;
            let line_height = (below.y - top.y).max(px(1.));
            Some(Bounds::new(
                point(bounds.origin.x, bounds.origin.y + top.y),
                size(bounds.size.width, line_height),
            ))
        })
    }

    /// Collects the lines the thread is about (§5.6): the links in every
    /// reply, and the lines every change touched, then finds them in the
    /// open notes.
    fn sync_mentions(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            self.mentions.clear();
            self.resolve_underlines(cx);
            return;
        };
        let Some(vault_root) = self.vault().map(|vault| vault.root.clone()) else {
            return;
        };
        let thread = session.thread.read(cx);
        let mut mentions = Vec::new();
        for (entry, item) in thread.entries().iter().enumerate() {
            match item {
                AgentThreadEntry::AssistantMessage(message) => {
                    for chunk in &message.chunks {
                        let AssistantMessageChunk::Message { block, .. } = chunk else {
                            continue;
                        };
                        let Some(markdown) = block.markdown() else {
                            continue;
                        };
                        for (text, url) in links_in(markdown.read(cx).source()) {
                            if let Some((path, line)) = parse_mention(&url) {
                                mentions.push(Mention {
                                    entry,
                                    path,
                                    line,
                                    text: Some(text),
                                });
                            }
                        }
                    }
                }
                AgentThreadEntry::ToolCall(tool_call) if row_verb(&tool_call.kind).1 => {
                    for location in &tool_call.locations {
                        let Some(line) = location.line else {
                            continue;
                        };
                        let Ok(relative) = location.path.strip_prefix(&vault_root) else {
                            continue;
                        };
                        if let Some(path) = vault_relative(&relative.to_string_lossy()) {
                            mentions.push(Mention {
                                entry,
                                path,
                                line,
                                text: None,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        self.mentions = mentions;
        self.resolve_underlines(cx);
    }

    /// Finds each mention's line in every open note that shows its path, as
    /// anchors in that note's buffer. A deleted line's anchors collapse, so
    /// its underline goes with it.
    fn resolve_underlines(&mut self, cx: &mut Context<Self>) {
        let Some(vault_root) = self.vault().map(|vault| vault.root.clone()) else {
            return;
        };
        let editors: Vec<Entity<Editor>> = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).items_of_type::<Editor>(cx).collect())
            .unwrap_or_default();
        let mut underlines = Vec::new();
        let mut open_notes = HashSet::default();
        for editor in editors {
            let buffer = editor.read(cx).buffer().read(cx);
            let Some(absolute) = buffer.as_singleton().and_then(|buffer| {
                let file = project::File::from_dyn(buffer.read(cx).file())?;
                Some(
                    file.worktree
                        .read(cx)
                        .abs_path()
                        .join(file.path.as_std_path()),
                )
            }) else {
                continue;
            };
            let Ok(relative) = absolute.strip_prefix(&vault_root) else {
                continue;
            };
            let relative = relative.to_path_buf();
            let snapshot = buffer.snapshot(cx);
            let text = snapshot.text();
            open_notes.insert(relative.clone());
            for mention in self
                .mentions
                .iter()
                .filter(|mention| mention.path == relative)
            {
                let Some(row) = resolve_line(mention.text.as_deref(), mention.line, &text) else {
                    continue;
                };
                let Some(line) = text.lines().nth(row as usize) else {
                    continue;
                };
                if is_block_heading(line) {
                    continue;
                }
                let (start, _) = split_markers(line);
                let range = snapshot.anchor_before(Point::new(row, start as u32))
                    ..snapshot.anchor_after(Point::new(row, line.len() as u32));
                underlines.push(Underline {
                    entry: mention.entry,
                    editor: editor.downgrade(),
                    range,
                });
            }
        }
        self.underlines = underlines;
        self.open_notes = open_notes;
        self.underline_state = None;
        self.apply_underlines(cx);
    }

    /// The message whose lines are at full strength (§5.6): the bubble under
    /// the mouse, else the selected one, else the latest with lines.
    fn underline_focus(&self) -> Option<usize> {
        self.hovered_entry
            .or(match self.selected {
                Some(ItemKey::Entry(index)) => Some(index),
                _ => None,
            })
            .or_else(|| {
                self.underlines
                    .iter()
                    .map(|underline| underline.entry)
                    .max()
            })
    }

    /// Tells the open notes which lines to underline (§5.6): the focused
    /// message's at full strength, the rest at 35%, and none while the chat
    /// rests.
    fn apply_underlines(&mut self, cx: &mut Context<Self>) {
        let showing = self.thread_open || self.bubble_up;
        let focus = self.underline_focus();
        let state = (focus, showing);
        if self.underline_state == Some(state) {
            return;
        }
        self.underline_state = Some(state);
        let accent = cx.theme().colors().text_accent;
        let style = |alpha: f32| HighlightStyle {
            underline: Some(UnderlineStyle {
                thickness: px(1.5),
                color: Some(accent.opacity(alpha)),
                wavy: false,
            }),
            ..Default::default()
        };
        for editor in std::mem::take(&mut self.underlined_editors) {
            if let Some(editor) = editor.upgrade() {
                editor.update(cx, |editor, cx| {
                    editor.clear_highlights(HighlightKey::ThockMarkdownConceal(MENTION_SLOT), cx);
                    editor.clear_highlights(
                        HighlightKey::ThockMarkdownConceal(MENTION_PAST_SLOT),
                        cx,
                    );
                });
            }
        }
        if !showing {
            return;
        }
        let mut by_editor: HashMap<
            EntityId,
            (Entity<Editor>, Vec<Range<Anchor>>, Vec<Range<Anchor>>),
        > = HashMap::default();
        for underline in &self.underlines {
            let Some(editor) = underline.editor.upgrade() else {
                continue;
            };
            let (_, current, past) = by_editor
                .entry(editor.entity_id())
                .or_insert_with(|| (editor.clone(), Vec::new(), Vec::new()));
            if Some(underline.entry) == focus {
                current.push(underline.range.clone());
            } else {
                past.push(underline.range.clone());
            }
        }
        for (editor, current, past) in by_editor.into_values() {
            editor.update(cx, |editor, cx| {
                if !current.is_empty() {
                    editor.highlight_text(
                        HighlightKey::ThockMarkdownConceal(MENTION_SLOT),
                        current,
                        style(1.),
                        cx,
                    );
                }
                if !past.is_empty() {
                    editor.highlight_text(
                        HighlightKey::ThockMarkdownConceal(MENTION_PAST_SLOT),
                        past,
                        style(PAST_MENTION_ALPHA),
                        cx,
                    );
                }
            });
            self.underlined_editors.push(editor.downgrade());
        }
    }

    /// The line a reply is about that isn't on screen, to quote at the top
    /// of its bubble (§5.5): the first of its mentions whose note isn't
    /// open.
    fn quote_for(&self, entry: usize) -> Option<&Mention> {
        self.mentions.iter().find(|mention| {
            mention.entry == entry
                && mention.text.is_some()
                && !self.open_notes.contains(&mention.path)
        })
    }

    /// The ritual whose session is Working or Needs you (§5.13), for the
    /// rail's running dot.
    pub fn running_ritual(&self, cx: &App) -> Option<SharedString> {
        let session = self.session.as_ref().filter(|session| session.kickoff)?;
        let busy = self.is_generating(cx)
            || self.starting.is_some()
            || matches!(
                self.waiting,
                Some(Waiting::Question | Waiting::Reply | Waiting::Failure)
            );
        busy.then(|| session.title.clone())
    }

    /// The chat mounted over `workspace`'s centre, once `init` has run.
    pub fn in_workspace(workspace: &Workspace) -> Option<Entity<Self>> {
        workspace.center_overlay()?.downcast::<Self>().ok()
    }

    /// Launches `request` with the hosted agent, routing through the connect
    /// flow first when Thock Plus isn't connected. A ritual runs behind the
    /// pebble; a conversation opens the thread.
    pub fn launch_in_workspace(
        workspace: &mut Workspace,
        request: LaunchRequest,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(chat) = Self::in_workspace(workspace) else {
            log::warn!("Thock: the chat isn't mounted yet; launch dropped");
            return;
        };
        chat.update(cx, |chat, cx| {
            if !request.is_ritual() {
                chat.open_thread(window, cx);
            }
            chat.launch(request, window, cx);
        });
    }

    pub fn effective_mode(&self) -> ConnectionMode {
        match self.mode {
            Some(mode) => mode,
            None => match self.connection {
                PlusConnection::Connected { .. } => ConnectionMode::Hosted,
                _ => ConnectionMode::Byo,
            },
        }
    }

    fn presence(&self, cx: &App) -> Presence {
        if self.thread_open {
            Presence::Talking
        } else if self.bubble_up && self.waiting.is_some() {
            Presence::NeedsYou
        } else if self.is_generating(cx) || self.starting.is_some() {
            Presence::Working
        } else {
            Presence::Resting
        }
    }

    /// `cmd-?` (§5.12): opens the thread, focuses a waiting bubble, or
    /// folds the chat when it already has focus.
    pub fn toggle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus_handle.contains_focused(window, cx);
        match self.presence(cx) {
            Presence::Talking if focused => self.fold(window, cx),
            Presence::Talking => self.focus_thread(window, cx),
            Presence::NeedsYou if focused => self.open_thread(window, cx),
            Presence::NeedsYou => self.focus_bubble(window, cx),
            Presence::Resting | Presence::Working => {
                let unconnected = matches!(
                    self.connection,
                    PlusConnection::Disconnected | PlusConnection::Revoked(_)
                );
                if unconnected && self.session.is_none() {
                    // Not connected (§5.11): the bubble offers the ways in.
                    self.float_now(Waiting::Connect, cx);
                    self.focus_bubble(window, cx);
                } else {
                    self.open_thread(window, cx);
                }
            }
        }
    }

    /// Clicking the pebble folds an open thread even while you write in the
    /// note beside it; otherwise it acts like `cmd-?`.
    fn pebble_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.thread_open {
            self.fold(window, cx);
        } else {
            self.toggle_focus(window, cx);
        }
    }

    /// Opens the thread (Talking): the page makes room once it shows a
    /// message (V54 §4.3), and the keys land where they are useful, on a
    /// waiting question or in the composer.
    pub fn open_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        self.thread_open = true;
        self.bubble_up = false;
        self.bubble_needs_room = false;
        // The thread shows a reply, the ways in and an opener; the dot
        // clears (§5.2).
        if matches!(
            self.waiting,
            Some(Waiting::Connect | Waiting::Reply | Waiting::Opener)
        ) {
            self.waiting = None;
        }
        self.focus_thread(window, cx);
        self.scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    fn focus_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.view {
            PanelView::Connect(flow) => window.focus(&flow.code_editor.focus_handle(cx), cx),
            PanelView::Chat if self.latest_pending_question(cx).is_some() => {
                window.focus(&self.focus_handle, cx)
            }
            PanelView::Chat => window.focus(&self.message_editor.focus_handle(cx), cx),
        }
    }

    fn focus_bubble(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        match &self.view {
            PanelView::Connect(flow) => window.focus(&flow.code_editor.focus_handle(cx), cx),
            PanelView::Chat => window.focus(&self.focus_handle, cx),
        }
        cx.notify();
    }

    /// Where to give focus back on fold: wherever it is now, unless the chat
    /// already has it.
    fn remember_focus(&mut self, window: &Window, cx: &App) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.previous_focus = window.focused(cx);
        }
    }

    /// Folds the thread or a bubble and hands focus back to the page (§5.2).
    fn fold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.focus_handle.contains_focused(window, cx);
        self.fold_quietly(cx);
        if had_focus && let Some(previous) = self.previous_focus.take() {
            window.focus(&previous, cx);
        }
    }

    /// Folds without touching focus: the thread closes, a bubble becomes the
    /// pebble's dot and doesn't float up again by itself, and the page takes
    /// its width back.
    fn fold_quietly(&mut self, cx: &mut Context<Self>) {
        if self.bubble_up {
            self.suppressed = Some(self.waiting_generation);
        }
        // An opener that was showing in the thread waits for quiet again
        // rather than popping up the moment the thread folds (§5.8).
        if self.thread_open && self.opener.is_some() {
            self.wait_to_open(cx);
        }
        self.thread_open = false;
        self.bubble_up = false;
        self.bubble_needs_room = false;
        if self.waiting == Some(Waiting::Connect) {
            self.waiting = None;
        }
        cx.notify();
    }

    /// Something waits for you (§5.2): the pebble gets its dot, and with the
    /// thread folded it floats up as a bubble at the next pause.
    fn needs_you(&mut self, waiting: Waiting, cx: &mut Context<Self>) {
        // An opener up gives way; it floats again once this is settled.
        if self.waiting == Some(Waiting::Opener) {
            self.bubble_up = false;
            self.opener_linger = None;
        }
        self.waiting = Some(waiting);
        self.waiting_generation += 1;
        self.reply_linger = None;
        self.float_if_due(cx);
        cx.notify();
    }

    /// Something you asked for floats up at once, pause or no pause.
    fn float_now(&mut self, waiting: Waiting, cx: &mut Context<Self>) {
        self.waiting = Some(waiting);
        self.waiting_generation += 1;
        self.reply_linger = None;
        self.pair_choice = 0;
        if !self.thread_open {
            self.bubble_up = true;
        }
        cx.notify();
    }

    /// Nothing waits any more: a turn started, or you answered. An opener
    /// that was waiting its turn gets another look.
    fn settled(&mut self, cx: &mut Context<Self>) {
        self.waiting = None;
        self.bubble_up = false;
        self.bubble_needs_room = false;
        self.reply_linger = None;
        self.float_opener_if_due(cx);
        cx.notify();
    }

    /// The room the thread asks the page for (V54 §4.3): its column while
    /// it shows a message, or while a bubble can't clear the caret's line.
    /// The composer alone floats over the page and takes none.
    pub fn thread_room(&self, cx: &App) -> Option<ThreadRoom> {
        if self.thread_open && self.shows_messages(cx) {
            Some(ThreadRoom {
                width: px(INSET),
                moves_page: true,
            })
        } else {
            // A bubble takes the room only when it's free; it never moves
            // the page or ebbs the Desk (§4.3).
            self.bubble_needs_room.then_some(ThreadRoom {
                width: px(INSET),
                moves_page: false,
            })
        }
    }

    /// Whether the open thread's column has anything above the composer:
    /// the ways in, a kickoff, a message or a failed turn. Asked on every
    /// notify, so rather than build the chat's items it asks what they
    /// start from: nothing renders before the first message you sent.
    fn shows_messages(&self, cx: &App) -> bool {
        match &self.view {
            PanelView::Connect(_) => true,
            PanelView::Chat if !matches!(self.connection, PlusConnection::Connected { .. }) => true,
            PanelView::Chat => {
                self.opening.is_some()
                    || self.session.as_ref().is_some_and(|session| {
                        session.turn_failure.is_some()
                            || session
                                .thread
                                .read(cx)
                                .entries()
                                .iter()
                                .any(|entry| matches!(entry, AgentThreadEntry::UserMessage(_)))
                    })
            }
        }
    }

    fn vault(&self) -> Option<&Vault> {
        match &self.vault_status {
            VaultStatus::Valid(vault) => Some(vault),
            _ => None,
        }
    }

    fn entitlement(&self) -> Option<&Entitlement> {
        match &self.connection {
            PlusConnection::Connected { entitlement, .. } => Some(entitlement),
            _ => None,
        }
    }

    fn is_generating(&self, cx: &App) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.thread.read(cx).status() == ThreadStatus::Generating)
    }

    fn refresh_vault_status(&mut self, cx: &mut Context<Self>) {
        let root = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        let status = match root {
            Some(root) => Vault::detect(&root),
            None => VaultStatus::NotAVault,
        };
        if status != self.vault_status {
            let previous_root = self.vault().map(|vault| vault.root.clone());
            self.vault_status = status;
            // Nudges start with a vault, not with every config change on
            // the way: those are file events (V52 G2).
            if self.vault().map(|vault| &vault.root) != previous_root.as_ref() {
                self.start_nudges(cx);
            }
            cx.notify();
        }
    }

    fn show_error(&self, message: String, cx: &mut Context<Self>) {
        // Deferred: `launch` runs while the workspace is already being
        // updated, and a nested update would panic.
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| workspace.show_error(message, cx))
                .log_err();
        });
    }

    /// Reads the keychain and the mode setting, then the entitlement when a
    /// credential exists. Runs at construction and after every change.
    fn load_connection(&mut self, cx: &mut Context<Self>) {
        let was_copy = self.vault_owner().is_some();
        self.copied_from = vault_role::copied_from(&self.project, cx);
        let is_copy = self.copied_from.as_ref().map(Option::is_some);
        if is_copy != Some(was_copy) {
            // What was connected was another part's.
            self.connection = PlusConnection::Loading;
        }
        let mode = cx.background_spawn(async move { agent::load_global_connection_mode() });
        let http = cx.http_client();
        let load = cx.spawn(async move |this, cx| {
            let mode = mode.await;
            this.update(cx, |this, _| this.mode = mode)?;
            // Which credential to read isn't known before that. This runs again
            // when it is.
            let Some(is_copy) = is_copy else {
                return Ok(());
            };
            let credential = match Self::read_credential(&this, is_copy, cx).await {
                Ok(credential) => credential,
                Err(error) => {
                    log::error!("Thock: couldn't read the Thock Plus credential: {error:#}");
                    None
                }
            };
            this.update(cx, |this, _| {
                this.has_agent_credential = matches!(credential, Some(Credential::Agent { .. }))
            })?;
            let Some(credential) = credential else {
                return this.update(cx, |this, cx| {
                    this.connection = PlusConnection::Disconnected;
                    this.publish_entitlement(cx);
                    this.continue_pending_launch(cx);
                    cx.notify();
                });
            };
            let base_url = cx
                .background_spawn(async move { plus::backend_url() })
                .await;
            let fetched = plus::fetch_entitlement(&http, &base_url, credential.as_str()).await;
            this.update(cx, |this, cx| {
                this.apply_entitlement_result(credential, fetched, cx);
                this.continue_pending_launch(cx);
            })
        });
        self.connection_load = Some(cx.spawn(async move |_, _| {
            load.await.log_err();
        }));
    }

    /// What this computer reads the entitlement with. A copy never touches the
    /// Thock Plus credential, which is the owner's. A vault that was a copy and
    /// is this computer's own now keeps what it was allowed.
    async fn read_credential(
        this: &WeakEntity<Self>,
        is_copy: bool,
        cx: &mut AsyncApp,
    ) -> Result<Option<Credential>> {
        if !is_copy {
            if let Some(credential) = plus::read_credential(cx).await? {
                return Ok(Some(Credential::Plus(credential)));
            }
            if !cx.update(|cx| computer_service::is_switched_on(cx)) {
                return Ok(None);
            }
        }
        let (fs, root) = this.read_with(cx, |this, cx| {
            let project = this.project.read(cx);
            let root = project.visible_worktrees(cx).next();
            let root = root.map(|worktree| worktree.read(cx).abs_path().to_path_buf());
            (project.fs().clone(), root)
        })?;
        let Some(root) = root else {
            return Ok(None);
        };
        let Some(vault_id) = agent_credential::vault_id(&fs, &root).await? else {
            return Ok(None);
        };
        let secret = agent_credential::read_own(&vault_id, cx).await?;
        Ok(secret.map(|secret| Credential::Agent { secret, vault_id }))
    }

    /// The computer that owns the vault, when this one has a copy of it.
    fn vault_owner(&self) -> Option<&SharedString> {
        self.copied_from.as_ref()?.as_ref()
    }

    /// Folds a `GET /v1/entitlement` result into the connection state: a
    /// balance, a revocation (credential dropped, so the app falls back to
    /// the free path), or a transient failure that keeps what we had.
    fn apply_entitlement_result(
        &mut self,
        credential: Credential,
        fetched: Result<Entitlement>,
        cx: &mut Context<Self>,
    ) {
        if matches!(credential, Credential::Plus(_)) && self.vault_owner().is_some() {
            // It was asked for before this vault became a copy.
            return;
        }
        match fetched {
            Ok(entitlement) => {
                let warned_low = match &self.connection {
                    PlusConnection::Connected { warned_low, .. } => *warned_low,
                    _ => false,
                };
                let crossed_low = entitlement.is_running_low() && !warned_low;
                if crossed_low {
                    self.show_error(
                        format!(
                            "The Thock Agent has used {}% of this cycle's allowance.",
                            entitlement.used_percent()
                        ),
                        cx,
                    );
                }
                self.connection = PlusConnection::Connected {
                    credential,
                    entitlement,
                    warned_low: warned_low || crossed_low,
                };
            }
            Err(error) => match error.downcast::<PlusError>() {
                Ok(error) if error.invalidates_credential() => {
                    match credential {
                        Credential::Plus(_) => {
                            self.connection =
                                PlusConnection::Revoked(error.message().to_string().into());
                            // With a vault that is on offer it goes to the other
                            // computer, which finds out by itself what it is worth.
                            if !vault_role::is_any_moving(cx) {
                                cx.spawn(async move |_, cx| plus::delete_credential(cx).await)
                                    .detach_and_log_err(cx);
                            }
                        }
                        // Not a revoked connection: this computer is where it
                        // was before it was allowed.
                        Credential::Agent { secret, vault_id } => {
                            self.connection = PlusConnection::Disconnected;
                            self.has_agent_credential = false;
                            cx.spawn(async move |_, cx| {
                                agent_credential::delete_own_if(&vault_id, &secret, cx).await?;
                                cx.update(agent_credential::changed);
                                anyhow::Ok(())
                            })
                            .detach_and_log_err(cx);
                        }
                    }
                }
                Ok(error) => {
                    log::warn!("Thock Plus refused the entitlement read: {error}");
                    if !matches!(self.connection, PlusConnection::Connected { .. }) {
                        self.connection = PlusConnection::Disconnected;
                    }
                }
                Err(error) => {
                    log::warn!("Thock Plus couldn't be reached: {error:#}");
                    if !matches!(self.connection, PlusConnection::Connected { .. }) {
                        // Offline with a stored credential: keep the
                        // credential, show the empty state, retry on use.
                        self.connection = PlusConnection::Disconnected;
                    }
                }
            },
        }
        self.publish_entitlement(cx);
        cx.notify();
    }

    /// Shares the entitlement with the surfaces that ride the same grant
    /// (V41 §7.3) whenever the connection changes.
    fn publish_entitlement(&self, cx: &mut App) {
        plus::set_current_entitlement(self.entitlement().cloned(), cx);
    }

    /// Re-reads the balance; called after every turn so the footer keeps up
    /// with the backend's ledger.
    fn refresh_entitlement(&mut self, cx: &mut Context<Self>) {
        let PlusConnection::Connected { credential, .. } = &self.connection else {
            return;
        };
        let credential = credential.clone();
        let http = cx.http_client();
        cx.spawn(async move |this, cx| {
            let base_url = cx
                .background_spawn(async move { plus::backend_url() })
                .await;
            let fetched = plus::fetch_entitlement(&http, &base_url, credential.as_str()).await;
            this.update(cx, |this, cx| {
                this.apply_entitlement_result(credential, fetched, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn continue_pending_launch(&mut self, cx: &mut Context<Self>) {
        if matches!(self.connection, PlusConnection::Loading) {
            return;
        }
        let Some(request) = self.pending_launch.take() else {
            return;
        };
        let this = cx.weak_entity();
        let window_handle = self.window_handle;
        cx.defer(move |cx| {
            window_handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.launch(request, window, cx))
                        .log_err();
                })
                .log_err();
        });
    }

    pub fn set_mode(&mut self, mode: ConnectionMode, cx: &mut Context<Self>) {
        self.mode = Some(mode);
        let save = cx.background_spawn(async move { agent::save_global_connection_mode(mode) });
        cx.spawn(async move |this, cx| {
            if let Err(error) = save.await {
                this.update(cx, |this, cx| {
                    this.show_error(format!("Couldn't save the agent choice: {error}"), cx)
                })?;
            }
            this.update(cx, |_, cx| {
                cx.update_global::<ConnectionEpoch, ()>(|epoch, _| epoch.0 += 1);
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    pub fn launch(&mut self, request: LaunchRequest, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault().is_none() {
            self.show_error(
                "Open a Thock vault to use the Thock Agent; it works inside your notes folder."
                    .to_string(),
                cx,
            );
            return;
        }
        let plan = match &self.connection {
            PlusConnection::Loading => LaunchPlan::Wait,
            PlusConnection::Disconnected => LaunchPlan::Connect,
            PlusConnection::Revoked(message) => LaunchPlan::FallBack(message.to_string()),
            PlusConnection::Connected { entitlement, .. } => {
                if entitlement.is_exhausted() {
                    LaunchPlan::Refuse(
                        "The Thock Agent has used all of this cycle's allowance. It comes back \
                         with the next cycle, or sooner with a top-up."
                            .to_string(),
                    )
                } else if let Some(gateway) = &entitlement.gateway {
                    LaunchPlan::Go {
                        api_key: gateway.api_key.clone(),
                        model: gateway.models.for_tier(request.tier).to_string(),
                    }
                } else {
                    LaunchPlan::Refuse(
                        "Thock Plus didn't hand out an agent key. Try reconnecting.".to_string(),
                    )
                }
            }
        };
        match plan {
            LaunchPlan::Wait => self.pending_launch = Some(request),
            LaunchPlan::Connect => {
                self.pending_launch = Some(request);
                self.open_connect(window, cx);
            }
            LaunchPlan::Refuse(message) => self.show_error(message, cx),
            LaunchPlan::FallBack(message) => {
                // The free path is always there (item 8: fall back cleanly).
                self.show_error(
                    format!("{message} Running this with your own agent instead."),
                    cx,
                );
                self.mode = Some(ConnectionMode::Byo);
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            AgentPanel::launch_in_workspace(workspace, request, window, cx)
                        })
                        .log_err();
                });
            }
            LaunchPlan::Go { api_key, model } => {
                // Pre-session checkpoint (V5 §6.5, V25 item 5): the undo point
                // every gate-free session relies on. Soft dependency; never
                // waits.
                crate::history::checkpoint_before_ai_write(&self.project, cx);
                self.note_session_for_memory_nudge(cx);
                self.start_session(request, api_key, model, cx);
            }
        }
    }

    /// Counts this launch toward the Reflect nudge (V28 decision 5) and,
    /// when it is due, has Thock open the conversation (§5.8). The count
    /// lives in the vault's `.thock/state/` so it survives restarts.
    fn note_session_for_memory_nudge(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault() else {
            return;
        };
        let root = vault.root.clone();
        let nudge_after = vault.config.memory.nudge_after_sessions;
        let fs = self.project.read(cx).fs().clone();
        cx.spawn(async move |this, cx| {
            let due = cx
                .background_spawn(async move {
                    crate::memory::note_session_started(&fs, &root, nudge_after).await
                })
                .await;
            this.update(cx, |this, cx| {
                if due {
                    this.offer_opener(Opener::Reflect, cx);
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Thock has something to start a conversation about (§5.8). It floats
    /// only after eight quiet seconds and with nothing else up; a newer one
    /// replaces an unanswered older one; `openers` set to off drops it.
    fn offer_opener(&mut self, opener: Opener, cx: &mut Context<Self>) {
        if ThockSettings::get_global(cx).openers == OpenerFrequency::Off {
            return;
        }
        if self.waiting == Some(Waiting::Opener) {
            self.waiting = None;
            self.bubble_up = false;
        }
        self.opener = Some(opener);
        self.opener_linger = None;
        self.wait_to_open(cx);
        cx.notify();
    }

    /// Starts the opener's quiet time over: from its offer, or your last
    /// edit.
    fn wait_to_open(&mut self, cx: &mut Context<Self>) {
        if self.opener.is_none() {
            return;
        }
        self.opener_pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OPENER_PAUSE).await;
            this.update(cx, |this, cx| {
                this.opener_pause = None;
                this.float_opener_if_due(cx);
            })
            .ok();
        }));
    }

    /// Floats the opener when the page is quiet (§5.8): the chat at rest
    /// with nothing waiting, no typing, the quiet time over and no modal
    /// up. Left alone for a minute it folds into the dot.
    fn float_opener_if_due(&mut self, cx: &mut Context<Self>) {
        if self.opener.is_none()
            || self.waiting.is_some()
            || self.opener_pause.is_some()
            || self.typing.is_some()
            || self.presence(cx) != Presence::Resting
        {
            return;
        }
        if self.modal_open(cx) {
            self.wait_to_open(cx);
            return;
        }
        self.waiting = Some(Waiting::Opener);
        self.waiting_generation += 1;
        self.bubble_up = true;
        self.pair_choice = 0;
        self.opener_linger = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OPENER_LINGER).await;
            this.update(cx, |this, cx| {
                if this.waiting == Some(Waiting::Opener) && this.bubble_up {
                    this.bubble_up = false;
                    this.suppressed = Some(this.waiting_generation);
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn modal_open(&self, cx: &App) -> bool {
        self.workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).has_modal(cx))
    }

    /// Answers the opener (§5.8): the first chip does what it offered, the
    /// second is "not now", and either way it is gone.
    fn answer_opener(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(opener) = self.opener.take() else {
            return;
        };
        self.opener_pause = None;
        self.opener_linger = None;
        if self.waiting == Some(Waiting::Opener) {
            self.settled(cx);
        }
        self.fold(window, cx);
        match (opener, index) {
            (Opener::Reflect, 0) => self.reflect_now(window, cx),
            (Opener::Reflect, _) => self.dismiss_nudge(cx),
            (Opener::Nudge(offer), 0) => self.accept_nudge(offer, window, cx),
            (Opener::Nudge(offer), _) => self.snooze_nudge(offer.id, cx),
        }
    }

    fn accept_nudge_action(
        &mut self,
        _: &AcceptNudge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.opener, Some(Opener::Nudge(_))) {
            self.answer_opener(0, window, cx);
        }
    }

    fn dismiss_nudge_action(
        &mut self,
        _: &DismissNudge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.opener, Some(Opener::Nudge(_))) {
            self.answer_opener(1, window, cx);
        }
    }

    /// Go for it (V52 §6.3): the ritual runs through `thock::RunSkill`, the
    /// rail's own path, once this update is over.
    fn accept_nudge(&mut self, offer: NudgeOffer, window: &mut Window, cx: &mut Context<Self>) {
        self.snooze_nudge(offer.id, cx);
        let action = RunSkill {
            skill: Some(offer.skill.to_string()),
            mode: None,
        };
        window.defer(cx, move |window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
        });
    }

    /// Keeps the nudge away for the rest of the day, across restarts.
    fn snooze_nudge(&mut self, id: &str, cx: &mut Context<Self>) {
        let today = self.nudge_moment().today;
        if let Some(ledger) = &mut self.nudge_ledger {
            ledger.snooze(id, today);
            self.save_nudge_ledger(cx);
        }
    }

    fn nudge_moment(&self) -> Moment {
        self.nudge_now.map_or_else(Moment::now, Moment::at)
    }

    fn nudge_clock(&self) -> NaiveDateTime {
        self.nudge_now.unwrap_or_else(|| Local::now().naive_local())
    }

    /// A vault opened (V52 §4.3): load its ledger, evaluate once and start
    /// the hourly tick. Without a vault, everything stops.
    fn start_nudges(&mut self, cx: &mut Context<Self>) {
        self.nudge_ledger = None;
        self.nudge_tick = None;
        let Some(vault) = self.vault() else {
            return;
        };
        let key = Ledger::store_key(&vault.root);
        let store = KeyValueStore::global(cx);
        cx.spawn(async move |this, cx| {
            let ledger = cx
                .background_spawn(async move { Ledger::load(&store, &key) })
                .await;
            this.update(cx, |this, cx| {
                this.nudge_ledger = Some(ledger);
                this.evaluate_nudges(cx);
                this.arm_nudge_tick(cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn arm_nudge_tick(&mut self, cx: &mut Context<Self>) {
        let wait = nudges::next_tick(self.nudge_clock());
        self.nudge_tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                this.evaluate_nudges(cx);
                this.arm_nudge_tick(cx);
            })
            .ok();
        }));
    }

    /// One reading of the vault, then the ledger's pick becomes the opener
    /// (V52 §4.3). Skipped without reading when openers are off or the chat
    /// is hidden.
    fn evaluate_nudges(&mut self, cx: &mut Context<Self>) {
        if self.nudge_ledger.is_none()
            || self.mode == Some(ConnectionMode::Byo)
            || ThockSettings::get_global(cx).openers == OpenerFrequency::Off
        {
            return;
        }
        let Some(vault) = self.vault().cloned() else {
            return;
        };
        let moment = self.nudge_moment();
        let fs = self.project.read(cx).fs().clone();
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_spawn(VaultSnapshot::read(fs, vault, moment.today))
                .await;
            this.update(cx, |this, cx| this.apply_nudges(moment, &snapshot, cx))
        })
        .detach_and_log_err(cx);
    }

    fn apply_nudges(&mut self, moment: Moment, snapshot: &VaultSnapshot, cx: &mut Context<Self>) {
        let offers = nudges::evaluate(nudges::REGISTRY, &moment, snapshot);
        let pending = self.opener.as_ref().and_then(Opener::nudge_id);
        // A nudge whose moment passed (the ritual ran by hand) is withdrawn.
        if let Some(pending_id) = pending
            && !offers.iter().any(|offer| offer.id == pending_id)
        {
            self.opener = None;
            self.opener_pause = None;
            self.opener_linger = None;
            if self.waiting == Some(Waiting::Opener) {
                self.settled(cx);
            }
            cx.notify();
        }
        let Some(ledger) = &mut self.nudge_ledger else {
            return;
        };
        if let Some(offer) = ledger.pick(offers, moment.today, pending) {
            self.save_nudge_ledger(cx);
            self.offer_opener(Opener::Nudge(offer), cx);
        }
    }

    fn save_nudge_ledger(&mut self, cx: &mut Context<Self>) {
        let (Some(ledger), Some(vault)) = (&self.nudge_ledger, self.vault()) else {
            return;
        };
        let Some(payload) = ledger.to_json().log_err() else {
            return;
        };
        let key = Ledger::store_key(&vault.root);
        let store = KeyValueStore::global(cx);
        self.nudge_save = Some(cx.background_spawn(async move {
            if let Err(error) = store.write_kvp(key, payload).await {
                log::error!("couldn't save the nudge ledger: {error}");
            }
        }));
    }

    fn dismiss_memory_nudge(
        &mut self,
        _: &DismissMemoryNudge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.opener == Some(Opener::Reflect) {
            self.answer_opener(1, window, cx);
        } else {
            self.dismiss_nudge(cx);
        }
    }

    /// "Not now": the nudge starts counting sessions again from zero.
    fn dismiss_nudge(&mut self, cx: &mut Context<Self>) {
        let Some(vault) = self.vault() else {
            return;
        };
        let root = vault.root.clone();
        let fs = self.project.read(cx).fs().clone();
        cx.background_spawn(async move { crate::memory::dismiss_nudge(&fs, &root).await })
            .detach_and_log_err(cx);
    }

    fn reflect_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.launch(
            LaunchRequest::run_skill(
                "Reflect",
                crate::memory::REFLECT_SKILL_PATH,
                ModelTier::Fast,
            ),
            window,
            cx,
        );
    }

    /// A conversation Thock started (§5.8): one thing, one question, two
    /// chips.
    fn render_opener(&self, cx: &Context<Self>) -> AnyElement {
        let Some(opener) = self.opener.as_ref() else {
            return div().into_any_element();
        };
        v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(self.thock_bubble(div().child(opener.text()).into_any_element(), cx))
            .child(self.render_chips(
                &opener.choices(),
                self.pair_choice,
                |this, index, window, cx| this.answer_opener(index, window, cx),
                cx,
            ))
            .into_any_element()
    }

    /// *Thock* · Wrap Today, or *Thock* · 17:40 (§5.4).
    fn render_caption(&self, detail: SharedString, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .gap_1()
            .items_baseline()
            .child(
                div()
                    .font_family(THOCK_FACE)
                    .font_weight(FontWeight::MEDIUM)
                    .italic()
                    .text_size(rems_from_px(13.5))
                    .child("Thock"),
            )
            .child(
                div()
                    .text_size(rems_from_px(11.))
                    .text_color(cx.theme().colors().text_placeholder)
                    .child(format!("· {detail}")),
            )
            .into_any_element()
    }

    fn start_session(
        &mut self,
        request: LaunchRequest,
        api_key: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        // Fresh process per action (V5 decision 3): the previous session's
        // handles drop here and its process ends with them.
        self.session = None;
        self.reset_transcript_state();
        self.opening = request.kickoff.is_some().then(|| request.clone());
        self.starting = Some("Setting up the Thock Agent…".into());
        self.view = PanelView::Chat;
        cx.notify();

        let project = self.project.clone();
        let vault = self.vault().cloned();
        let window_handle = self.window_handle;
        let max_turns = self
            .entitlement()
            .map(|entitlement| entitlement.limits.max_turns_per_session)
            .unwrap_or(0);
        let tier = request.tier;
        cx.spawn(async move |this, cx| {
            let started = async {
                let (command, answers_dir) =
                    hosted_agent::prepare_launch(&project, vault, tier, &model, &api_key, cx)
                        .await?;
                this.update(cx, |this, cx| {
                    this.starting = Some("Starting the Thock Agent…".into());
                    cx.notify();
                })?;
                let connection = hosted_agent::connect(project.clone(), command, cx).await?;
                let work_dirs = project.read_with(cx, |project, cx| project.default_path_list(cx));
                let thread = cx
                    .update(|cx| {
                        connection
                            .clone()
                            .new_session(project.clone(), work_dirs, cx)
                    })
                    .await?;
                anyhow::Ok((connection, thread, answers_dir))
            }
            .await;
            window_handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.starting = None;
                    match started {
                        Ok((connection, thread, answers_dir)) => {
                            this.attach_session(
                                request,
                                connection,
                                thread,
                                answers_dir,
                                max_turns,
                                window,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.opening = None;
                            // A message typed into a new chat goes back to
                            // the composer, so it can be sent again.
                            if !request.is_ritual()
                                && let Some(text) = request.kickoff
                                && this.message_editor.read(cx).is_empty(cx)
                            {
                                this.message_editor
                                    .update(cx, |editor, cx| editor.set_text(text, window, cx));
                            }
                            let message = match error.downcast_ref::<acp_thread::AuthRequired>() {
                                Some(_) => "The Thock Agent couldn't sign in to its model \
                                            gateway. Reconnect Thock Plus and try again."
                                    .to_string(),
                                None => format!("Couldn't start the Thock Agent: {error:#}"),
                            };
                            this.show_error(message, cx);
                            cx.notify();
                        }
                    }
                })
            })?
        })
        .detach_and_log_err(cx);
    }

    fn attach_session(
        &mut self,
        request: LaunchRequest,
        connection: Rc<dyn AgentConnection>,
        thread: Entity<AcpThread>,
        answers_dir: PathBuf,
        max_turns: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(&thread, window, Self::handle_thread_event);
        self.session = Some(ChatSession {
            title: request.title.clone().into(),
            thread,
            connection,
            tier: request.tier,
            turns: 0,
            max_turns,
            turn_failure: None,
            last_sent: None,
            kickoff: request.is_ritual(),
            answers_dir,
            _subscriptions: vec![subscription],
        });
        let is_ritual = request.is_ritual();
        if let Some(kickoff) = request.kickoff {
            let kickoff = match self.vault() {
                Some(vault) if is_ritual => agent::kickoff_in_vault(&kickoff, &vault.root),
                _ => kickoff,
            };
            self.send_text(kickoff, cx);
        }
        if self.thread_open {
            self.focus_thread(window, cx);
        }
        cx.notify();
    }

    /// Drops everything keyed to a session's transcript when it goes away.
    fn reset_transcript_state(&mut self) {
        self.opening = None;
        self.bubbles.clear();
        self.turn_times.clear();
        self.mentions.clear();
        self.underlines.clear();
        self.underline_state = None;
        self.hovered_entry = None;
        self.selected = None;
        self.expanded_receipts.clear();
        self.elicitation_choices.clear();
        self.elicitation_editors.clear();
        self.ask_choices.clear();
        self.ask_answers.clear();
        self.sheets.clear();
    }

    fn handle_thread_event(
        &mut self,
        thread: &Entity<AcpThread>,
        event: &AcpThreadEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AcpThreadEvent::ToolAuthorizationRequested(id) => {
                let tagged = thread
                    .read(cx)
                    .tool_call(id)
                    .and_then(|(_, request)| tagged_call_id(thread.read(cx), request));
                if let Some(call_id) = tagged {
                    self.answer_tagged(thread, id, call_id, cx);
                } else if is_ask_request(id) {
                    self.prepare_ask(thread, id, window, cx);
                } else {
                    self.authorize_tool_call(thread, id, cx);
                }
            }
            AcpThreadEvent::NewEntry | AcpThreadEvent::EntryUpdated(_) => {
                self.sync_bubbles(thread, cx);
                self.sync_mentions(cx);
                if thread.read(cx).status() == ThreadStatus::Generating {
                    self.scroll_handle.scroll_to_bottom();
                }
            }
            AcpThreadEvent::ElicitationRequested(id) => {
                self.prepare_elicitation(thread, id, window, cx);
            }
            AcpThreadEvent::Stopped(_) => {
                // Streamed text reaches the reply after its `EntryUpdated`,
                // and the thread flushes the rest just before stopping.
                self.sync_bubbles(thread, cx);
                self.refresh_entitlement(cx);
                self.sync_mentions(cx);
                // A reply that lands while the thread is folded floats up
                // (§5.2); a turn that stopped on a question already has.
                let replied = matches!(
                    self.items(cx).last(),
                    Some(ChatItem::Reply(_) | ChatItem::Receipt { .. })
                );
                if replied && !self.thread_open && self.waiting.is_none() {
                    self.needs_you(Waiting::Reply, cx);
                }
                self.float_opener_if_due(cx);
            }
            // V26 decision 8 has a floor (§5.5): failures never get error
            // styling or raw detail, but a turn that could not finish says
            // so in plain language. The mechanics go to the log.
            AcpThreadEvent::Error => {
                self.sync_bubbles(thread, cx);
                self.turn_failed("The Thock Agent couldn't finish that.", true, cx);
            }
            AcpThreadEvent::LoadError(error) => {
                log::error!("Thock: the agent session failed to load: {error}");
                self.turn_failed("The Thock Agent couldn't finish that.", true, cx);
            }
            AcpThreadEvent::Refusal => {
                self.sync_bubbles(thread, cx);
                self.turn_failed("The Thock Agent decided not to do that.", false, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn turn_failed(&mut self, message: &'static str, retryable: bool, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.session {
            session.turn_failure = Some(TurnFailure {
                message: message.into(),
                retryable,
            });
        }
        if !self.thread_open {
            self.needs_you(Waiting::Failure, cx);
        }
    }

    /// A question arrived (§5.5): it is selected and, when the chat has
    /// focus, the list takes it so the chips' keys work. Otherwise it floats
    /// up and focus stays where it is (§5.2).
    fn question_arrived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        self.needs_you(Waiting::Question, cx);
        self.scroll_handle.scroll_to_bottom();
    }

    /// A question from the agent blocks the turn, so it arrives selected and
    /// ready to answer from the keyboard (V26 §5.7): free-text questions get
    /// a focused editor, everything else focuses the list so `left`/`right`
    /// move the highlighted option and `enter` answers.
    fn prepare_elicitation(
        &mut self,
        thread: &Entity<AcpThread>,
        id: &ElicitationEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((entry_index, elicitation)) = thread.read(cx).elicitation(id) else {
            return;
        };
        let shape = elicitation_shape(&elicitation.request);
        self.selected = Some(ItemKey::Entry(entry_index));
        match shape {
            ElicitationShape::Choice { .. } => {
                self.elicitation_choices.insert(id.clone(), 0);
            }
            ElicitationShape::Text { .. } => {
                let editor = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text("Type your answer…", window, cx);
                    editor
                });
                if self.focus_handle.contains_focused(window, cx) {
                    window.focus(&editor.focus_handle(cx), cx);
                }
                self.elicitation_editors.insert(id.clone(), editor);
            }
            ElicitationShape::Link { .. } | ElicitationShape::Confirm => {}
        }
        self.question_arrived(window, cx);
    }

    /// An `ask` request blocks the turn like an elicitation does, so it
    /// arrives selected with its first chip highlighted and the list
    /// focused; it is never answered on the person's behalf. A request
    /// without flat options can't be shown as chips, so it falls back to
    /// decision 16.
    fn prepare_ask(
        &mut self,
        thread: &Entity<AcpThread>,
        id: &acp::ToolCallId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry_index = thread
            .read(cx)
            .tool_call(id)
            .and_then(|(index, tool_call)| {
                let ToolCallStatus::WaitingForConfirmation { options, .. } = &tool_call.status
                else {
                    return None;
                };
                (!ask_options(options).is_empty()).then_some(index)
            });
        let Some(entry_index) = entry_index else {
            self.authorize_tool_call(thread, id, cx);
            return;
        };
        self.selected = Some(ItemKey::Entry(entry_index));
        self.ask_choices.insert(id.clone(), 0);
        self.question_arrived(window, cx);
    }

    /// The `tagged` tool's request (V59 §5.4): the lines come from the
    /// vault's tag index, are written where the tool reads them, and only
    /// then is the request's one option picked. A desk agent is not behind
    /// the bridge's wall, so every tag answers here, `health` included.
    fn answer_tagged(
        &mut self,
        thread: &Entity<AcpThread>,
        request_id: &acp::ToolCallId,
        call_id: acp::ToolCallId,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            // Nowhere to put the lines; picking the option still lets the
            // tool tell the agent the index didn't answer, instead of
            // leaving the turn waiting.
            thread.update(cx, |thread, cx| {
                release_tagged_request(thread, &request_id, cx)
            });
            return;
        };
        let path = sort_answers_file(&session.answers_dir, &call_id);
        let answers_dir = session.answers_dir.clone();
        let query = thread
            .read(cx)
            .tool_call(&call_id)
            .and_then(|(_, call)| call.raw_input.clone())
            .map(|input| crate::tag_service::AgentQuery::from_arguments(&input))
            .unwrap_or_else(|| Err("the tagged call's arguments didn't arrive".into()));
        let service = crate::tag_service::service_for_project(&self.project, cx);
        let fs = self.project.read(cx).fs().clone();
        let thread = thread.downgrade();
        let request_id = request_id.clone();
        cx.spawn(async move |_, cx| {
            let answer = match (query, service) {
                (Err(error), _) => error,
                (Ok(_), None) => "This workspace isn't a Thock vault, so it has no tags.".into(),
                (Ok(query), Some(service)) => {
                    service
                        .update(cx, |service, cx| service.when_loaded(cx))
                        .await;
                    service.read_with(cx, |service, _| query.answer(service))
                }
            };
            let written = async {
                fs.create_dir(&answers_dir).await?;
                fs.atomic_write(path, answer).await
            }
            .await;
            if let Err(error) = written {
                // The tool finds no file and tells the agent the index didn't
                // answer, so the turn goes on without the lines.
                log::error!("Thock: couldn't hand the tagged lines to the agent: {error:#}");
            }
            thread.update(cx, |thread, cx| {
                release_tagged_request(thread, &request_id, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    /// Decision 16: no approval prompts. Whatever the harness asks, the
    /// broadest "allow" it offers is the answer.
    fn authorize_tool_call(
        &mut self,
        thread: &Entity<AcpThread>,
        id: &acp::ToolCallId,
        cx: &mut Context<Self>,
    ) {
        let outcome = thread.read(cx).tool_call(id).and_then(|(_, tool_call)| {
            let ToolCallStatus::WaitingForConfirmation { options, .. } = &tool_call.status else {
                return None;
            };
            options
                .first_option_of_kind(acp::PermissionOptionKind::AllowAlways)
                .or_else(|| options.first_option_of_kind(acp::PermissionOptionKind::AllowOnce))
                .map(|option| SelectedPermissionOutcome::new(option.option_id.clone(), option.kind))
        });
        match outcome {
            Some(outcome) => thread.update(cx, |thread, cx| {
                thread.authorize_tool_call(id.clone(), outcome, cx);
            }),
            None => log::warn!("Thock: a tool call asked for permission without an allow option"),
        }
    }

    /// Keeps a bubble per paragraph of every reply (§5.4), rebuilt only when
    /// a reply's text changed since the last look.
    fn sync_bubbles(&mut self, thread: &Entity<AcpThread>, cx: &mut Context<Self>) {
        let languages = self.project.read(cx).languages().clone();
        let replies: Vec<(usize, String)> = thread
            .read(cx)
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                AgentThreadEntry::AssistantMessage(message) => {
                    Some((index, reply_text(message, cx)))
                }
                _ => None,
            })
            .collect();
        for (index, source) in replies {
            if self
                .bubbles
                .get(&index)
                .is_some_and(|bubbles| bubbles.source == source)
            {
                continue;
            }
            let paragraphs = paragraphs(&source)
                .into_iter()
                .map(|paragraph| {
                    cx.new(|cx| Markdown::new(paragraph.into(), Some(languages.clone()), None, cx))
                })
                .collect();
            self.bubbles
                .insert(index, ReplyBubbles { source, paragraphs });
        }
    }

    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self
            .entitlement()
            .is_some_and(|entitlement| entitlement.is_exhausted())
        {
            self.show_error(
                "The Thock Agent has used all of this cycle's allowance.".to_string(),
                cx,
            );
            return;
        }
        let (over_limit, generating) = match &self.session {
            Some(session) => (
                session.max_turns > 0 && session.turns >= session.max_turns,
                session.thread.read(cx).status() == ThreadStatus::Generating,
            ),
            None => return,
        };
        if over_limit {
            self.show_error(
                "This chat has reached its length limit. Start a new chat to keep going."
                    .to_string(),
                cx,
            );
            return;
        }
        if generating {
            self.show_error(
                "The Thock Agent is still working. Wait for it, or stop it first.".to_string(),
                cx,
            );
            return;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        session.turns += 1;
        session.turn_failure = None;
        session.last_sent = Some(text.clone());
        let turn_start = session.thread.read(cx).entries().len();
        let turn = session
            .thread
            .update(cx, |thread, cx| thread.send(vec![text.as_str().into()], cx));
        self.turn_times.insert(turn_start, Local::now());
        self.settled(cx);
        self.scroll_handle.scroll_to_bottom();
        cx.spawn(async move |this, cx| {
            let result = turn.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result
                    && let Some(session) = &mut this.session
                {
                    log::error!("Thock: the agent turn failed: {error:#}");
                    session.turn_failure = Some(TurnFailure {
                        message: "The Thock Agent couldn't finish that.".into(),
                        retryable: true,
                    });
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn toggle_usage(&mut self, _: &ToggleChatUsage, _window: &mut Window, cx: &mut Context<Self>) {
        self.show_usage = !self.show_usage;
        cx.notify();
    }

    fn retry_turn(&mut self, _: &RetryChatTurn, _window: &mut Window, cx: &mut Context<Self>) {
        let last_sent = self
            .session
            .as_ref()
            .filter(|session| session.turn_failure.as_ref().is_some_and(|f| f.retryable))
            .and_then(|session| session.last_sent.clone());
        if let Some(text) = last_sent {
            self.send_text(text, cx);
        }
    }

    fn send_message(&mut self, _: &SendChatMessage, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.message_editor.read(cx).text(cx);
        if text.trim().is_empty() {
            return;
        }
        self.message_editor
            .update(cx, |editor, cx| editor.clear(window, cx));
        if self.session.is_some() {
            self.send_text(text, cx);
        } else {
            // The first message of an ad-hoc chat is its kickoff.
            self.launch(
                LaunchRequest {
                    title: "Chat".to_string(),
                    kickoff: Some(text),
                    tier: ModelTier::Default,
                },
                window,
                cx,
            );
        }
    }

    fn stop_turn(&mut self, _: &StopChatTurn, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session
                .thread
                .update(cx, |thread, cx| thread.cancel(cx))
                .detach();
        }
    }

    /// Clears the conversation without folding the thread or ending the
    /// agent: the running process starts a fresh session, so nothing said
    /// before carries over.
    fn new_chat(&mut self, _: &NewChat, window: &mut Window, cx: &mut Context<Self>) {
        self.open_thread(window, cx);
        let request = LaunchRequest::conversation();
        let has_allowance = self
            .entitlement()
            .is_some_and(|entitlement| !entitlement.is_exhausted());
        let running = self
            .session
            .as_ref()
            .filter(|session| session.tier == request.tier && has_allowance)
            .map(|session| (session.connection.clone(), session.answers_dir.clone()));
        match running {
            Some((connection, answers_dir)) => {
                self.restart_session(request, connection, answers_dir, window, cx)
            }
            None => self.launch(request, window, cx),
        }
    }

    fn restart_session(
        &mut self,
        request: LaunchRequest,
        connection: Rc<dyn AgentConnection>,
        answers_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.session.take() {
            let session_id = previous.thread.read(cx).session_id().clone();
            previous
                .thread
                .update(cx, |thread, cx| thread.cancel(cx))
                .detach();
            if connection.supports_close_session() {
                connection
                    .clone()
                    .close_session(&session_id, cx)
                    .detach_and_log_err(cx);
            }
        }
        self.reset_transcript_state();
        crate::history::checkpoint_before_ai_write(&self.project, cx);
        self.note_session_for_memory_nudge(cx);
        self.starting = Some("Starting a new chat…".into());
        self.view = PanelView::Chat;
        cx.notify();

        let max_turns = self
            .entitlement()
            .map(|entitlement| entitlement.limits.max_turns_per_session)
            .unwrap_or(0);
        let work_dirs = self.project.read(cx).default_path_list(cx);
        let new_session = connection
            .clone()
            .new_session(self.project.clone(), work_dirs, cx);
        cx.spawn_in(window, async move |this, cx| {
            let started = new_session.await;
            this.update_in(cx, |this, window, cx| {
                this.starting = None;
                match started {
                    Ok(thread) => this.attach_session(
                        request,
                        connection,
                        thread,
                        answers_dir,
                        max_turns,
                        window,
                        cx,
                    ),
                    Err(error) => {
                        this.show_error(format!("Couldn't start a new chat: {error:#}"), cx)
                    }
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn focus_input(&mut self, _: &FocusChatInput, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.message_editor.focus_handle(cx), cx);
    }

    /// `shift-tab` from the composer: the selection lands on the last row.
    fn focus_thread_list(
        &mut self,
        _: &FocusChatThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.select_last(&menu::SelectLast, window, cx);
    }

    /// `.`: opens or closes the selected receipt.
    fn toggle_activity(&mut self, _: &ToggleChatActivity, _: &mut Window, cx: &mut Context<Self>) {
        let Some(ItemKey::Receipt(selected_id)) = self.selected.clone() else {
            return;
        };
        let items = self.items(cx);
        let key = items.iter().find_map(|item| match item {
            ChatItem::Receipt { key, calls }
                if calls.iter().any(|(_, call_id)| *call_id == selected_id) =>
            {
                Some(key.clone())
            }
            _ => None,
        });
        let Some(key) = key else {
            return;
        };
        if !self.expanded_receipts.remove(&key) {
            self.expanded_receipts.insert(key);
        }
        cx.notify();
    }

    /// The thread as you see it (V44 §5.4), folded fresh from the thread on
    /// every use so it can never desynchronize.
    fn items(&self, cx: &App) -> Vec<ChatItem> {
        let Some(session) = &self.session else {
            return Vec::new();
        };
        let thread = session.thread.read(cx);
        let entries = thread.entries();
        let mut items = build_items(
            entries.iter().map(|entry| entry_shape(entry, thread)),
            session.kickoff,
            thread.status() == ThreadStatus::Generating,
        );
        // An open receipt shows its rows, reads before changes (§5.4).
        let mut position = 0;
        while position < items.len() {
            if let Some(ChatItem::Receipt { key, calls }) = items.get(position)
                && self.expanded_receipts.contains(key)
            {
                let receipt = key.clone();
                let mut calls = calls.clone();
                calls.sort_by_key(|(index, _)| is_change(entries.get(*index)));
                let rows: Vec<ChatItem> = calls
                    .into_iter()
                    .map(|(index, id)| ChatItem::Row {
                        receipt: receipt.clone(),
                        index,
                        id,
                    })
                    .collect();
                position += rows.len();
                items.splice(position + 1 - rows.len()..position + 1 - rows.len(), rows);
            }
            position += 1;
        }
        items
    }

    /// What the thread says, one row per line, for the tests that check
    /// nothing mechanical leaks (G7).
    #[cfg(test)]
    fn visible_text(&self, cx: &App) -> String {
        if let Some(request) = self.opening_request(cx) {
            let sent = if request.is_ritual() {
                format!("You started {}", request.title)
            } else {
                request.kickoff.clone().unwrap_or_default()
            };
            let status = self
                .starting
                .as_ref()
                .map_or_else(|| summarize_activity(&[], true), ToString::to_string);
            return format!("{sent}\n{status}");
        }
        let Some(session) = &self.session else {
            return String::new();
        };
        let thread = session.thread.read(cx);
        let entries = thread.entries();
        let vault_root = self.vault().map(|vault| vault.root.clone());
        let entry_text = |index: usize| -> String {
            match entries.get(index) {
                Some(AgentThreadEntry::UserMessage(message)) => message
                    .content
                    .text_content(cx)
                    .unwrap_or_default()
                    .to_string(),
                Some(AgentThreadEntry::AssistantMessage(message)) => reply_text(message, cx),
                Some(AgentThreadEntry::Elicitation(id)) => thread
                    .elicitation(id)
                    .map(|(_, elicitation)| elicitation.request.message.clone())
                    .unwrap_or_default(),
                Some(AgentThreadEntry::ToolCall(tool_call)) => {
                    match self.ask_answers.get(&tool_call.id) {
                        Some(answer) => answer.to_string(),
                        None if sort_call_id(tool_call).is_some() => self
                            .sheet(&tool_call.id, cx)
                            .map(|sheet| self.sheet_text(&tool_call.id, &sheet))
                            .unwrap_or_default(),
                        None => tool_call.label.read(cx).source().to_string(),
                    }
                }
                _ => String::new(),
            }
        };
        self.items(cx)
            .iter()
            .map(|item| match item {
                ChatItem::Kickoff(_) => format!("You started {}", session.title),
                // A reply reads as its bubbles, which are what paints.
                ChatItem::Reply(index) => match self.bubbles.get(index) {
                    Some(bubbles) => bubbles
                        .paragraphs
                        .iter()
                        .map(|markdown| markdown.read(cx).source().to_string())
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                    None => entry_text(*index),
                },
                ChatItem::User(index) | ChatItem::Question(index) => entry_text(*index),
                ChatItem::Receipt { calls, .. } => {
                    summarize_activity(&summary_calls(calls, entries, vault_root.as_deref()), false)
                }
                ChatItem::Row { index, .. } => match entries.get(*index) {
                    Some(AgentThreadEntry::ToolCall(tool_call)) => {
                        let (verb, _) = row_verb(&tool_call.kind);
                        let note = tool_call
                            .locations
                            .first()
                            .map(|location| {
                                vault_relative_label(&location.path, vault_root.as_deref())
                            })
                            .unwrap_or_default();
                        format!("  {verb} {note}").trim_end().to_string()
                    }
                    _ => String::new(),
                },
                ChatItem::Typing { calls } => {
                    summarize_activity(&summary_calls(calls, entries, vault_root.as_deref()), true)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A pending sheet as it paints, one line per row: the selected row
    /// marked `▸` with its chips, the chosen one in brackets.
    #[cfg(test)]
    fn sheet_text(&self, request_id: &acp::ToolCallId, sheet: &SortSheet) -> String {
        let empty = HashMap::default();
        let set = self
            .sheets
            .get(request_id)
            .map_or(&empty, |state| &state.set);
        let answers = sheet.answers(set);
        let selected = self.sheet_selected_row(request_id, sheet);
        let mut lines = vec![sheet.question.clone()];
        let mut previous_group = None;
        for (index, (row, answer)) in sheet.rows().iter().zip(answers.iter()).enumerate() {
            if previous_group != Some(row.group.title.as_str()) {
                lines.push(row.group.title.to_uppercase());
                previous_group = Some(row.group.title.as_str());
            }
            let marker = if index == selected { "▸" } else { " " };
            let label = answer
                .and_then(|answer| row.group.choices.get(answer))
                .map_or("needs you", String::as_str);
            lines.push(format!("{marker} {} · {label}", row.item.text));
            if let Some(note) = &row.item.note {
                lines.push(format!("    {note}"));
            }
            if index == selected {
                let chips = row
                    .group
                    .choices
                    .iter()
                    .enumerate()
                    .map(|(choice_index, choice)| {
                        if Some(choice_index) == *answer {
                            format!("[{choice}]")
                        } else {
                            choice.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                lines.push(format!("    {chips}"));
            }
        }
        if let Some(footnote) = &sheet.footnote {
            lines.push(footnote.clone());
        }
        lines.push(sheet_tally(&answers));
        lines.join("\n")
    }

    /// The chips of the newest pending question, or of an opener up, for
    /// the tests.
    #[cfg(test)]
    fn visible_chips(&self, cx: &App) -> Vec<String> {
        if let Some(PendingQuestion::Sort(id)) = self.latest_pending_question(cx) {
            return self
                .sheet_row_choices(&id, cx)
                .map(|(choices, _)| choices.iter().map(ToString::to_string).collect())
                .unwrap_or_default();
        }
        self.latest_pending_question(cx)
            .and_then(|question| self.question_choices(&question, cx))
            .map(|(choices, _)| choices.iter().map(ToString::to_string).collect())
            .or_else(|| {
                self.opener_takes_keys().then(|| {
                    self.opener
                        .as_ref()
                        .map(|opener| opener.choices().map(|choice| choice.to_string()).to_vec())
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default()
    }

    /// Where the selection sits in `items`. A receipt matches when it
    /// *contains* the selected call, not only when it starts with it, so a
    /// run that merges or splits mid-turn keeps the selection (V26 R4).
    fn selected_position(&self, items: &[ChatItem]) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        items.iter().position(|item| match (item, selected) {
            (ChatItem::Receipt { calls, .. }, ItemKey::Receipt(id)) => {
                calls.iter().any(|(_, call_id)| call_id == id)
            }
            (ChatItem::Row { id, .. }, ItemKey::Call(selected_id)) => id == selected_id,
            (item, ItemKey::Entry(selected_index)) => {
                item.key() == Some(ItemKey::Entry(*selected_index))
            }
            _ => false,
        })
    }

    /// The rows the keys can land on; the typing bubble is skipped.
    fn selectable_positions(items: &[ChatItem]) -> Vec<usize> {
        items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.key().is_some())
            .map(|(position, _)| position)
            .collect()
    }

    fn select_position(&mut self, items: &[ChatItem], position: usize, cx: &mut Context<Self>) {
        let Some(key) = items.get(position).and_then(ChatItem::key) else {
            return;
        };
        self.selected = Some(key);
        self.scroll_handle.scroll_to_item(position);
        cx.notify();
    }

    fn select_by_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        let items = self.items(cx);
        let positions = Self::selectable_positions(&items);
        if positions.is_empty() {
            return;
        }
        let current = self.selected_position(&items).and_then(|position| {
            positions
                .iter()
                .position(|candidate| *candidate == position)
        });
        let next = match current {
            Some(index) => {
                (index as isize + offset).clamp(0, positions.len() as isize - 1) as usize
            }
            None if offset > 0 => 0,
            None => positions.len() - 1,
        };
        if let Some(position) = positions.get(next) {
            self.select_position(&items, *position, cx);
        }
    }

    /// The sheet under the selection, which the row keys move through
    /// before they move through the thread.
    fn selected_sheet(&self, cx: &App) -> Option<acp::ToolCallId> {
        match self.selected_pending_question(cx)? {
            PendingQuestion::Sort(id) => self.sheet(&id, cx).is_some().then_some(id),
            _ => None,
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_sheet(cx)
            && self.move_sheet_row(&id, 1, cx)
        {
            return;
        }
        self.select_by_offset(1, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.selected_sheet(cx)
            && self.move_sheet_row(&id, -1, cx)
        {
            return;
        }
        self.select_by_offset(-1, cx);
    }

    /// `g g`/`shift-g` on a sheet go to its first or last row; once there,
    /// to the thread's.
    fn select_sheet_edge(&mut self, last: bool, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.selected_sheet(cx) else {
            return false;
        };
        let Some(sheet) = self.sheet(&id, cx) else {
            return false;
        };
        let edge = if last {
            sheet.rows().len().saturating_sub(1)
        } else {
            0
        };
        if self.sheet_selected_row(&id, &sheet) == edge {
            return false;
        }
        self.select_sheet_row(&id, edge, cx);
        true
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        if self.select_sheet_edge(false, cx) {
            return;
        }
        let items = self.items(cx);
        if let Some(position) = Self::selectable_positions(&items).first() {
            self.select_position(&items, *position, cx);
        }
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        if self.select_sheet_edge(true, cx) {
            return;
        }
        let items = self.items(cx);
        if let Some(position) = Self::selectable_positions(&items).last() {
            self.select_position(&items, *position, cx);
        }
    }

    /// The question under the selection, if it is still waiting for an
    /// answer.
    fn selected_pending_question(&self, cx: &App) -> Option<PendingQuestion> {
        let Some(ItemKey::Entry(index)) = &self.selected else {
            return None;
        };
        self.pending_question_at(*index, cx)
    }

    /// The newest question still waiting for an answer, which the number
    /// keys answer wherever the selection sits.
    fn latest_pending_question(&self, cx: &App) -> Option<PendingQuestion> {
        let session = self.session.as_ref()?;
        let count = session.thread.read(cx).entries().len();
        (0..count)
            .rev()
            .find_map(|index| self.pending_question_at(index, cx))
    }

    fn pending_question_at(&self, index: usize, cx: &App) -> Option<PendingQuestion> {
        let session = self.session.as_ref()?;
        let thread = session.thread.read(cx);
        match thread.entries().get(index)? {
            AgentThreadEntry::Elicitation(id) => {
                let (_, elicitation) = thread.elicitation(id)?;
                matches!(elicitation.status, ElicitationStatus::Pending { .. })
                    .then(|| PendingQuestion::Elicitation(id.clone()))
            }
            AgentThreadEntry::ToolCall(tool_call)
                if tagged_call_id(thread, tool_call).is_some() =>
            {
                None
            }
            AgentThreadEntry::ToolCall(tool_call) if is_ask_request(&tool_call.id) => matches!(
                tool_call.status,
                ToolCallStatus::WaitingForConfirmation { .. }
            )
            .then(|| match sort_call_id(tool_call) {
                Some(_) => PendingQuestion::Sort(tool_call.id.clone()),
                None => PendingQuestion::Ask(tool_call.id.clone()),
            }),
            _ => None,
        }
    }

    /// The chips of a pending question, in order, with the highlighted one.
    /// `None` for a question answered by typing or a click rather than a
    /// chip.
    fn question_choices(
        &self,
        question: &PendingQuestion,
        cx: &App,
    ) -> Option<(Vec<SharedString>, usize)> {
        let session = self.session.as_ref()?;
        let thread = session.thread.read(cx);
        match question {
            PendingQuestion::Elicitation(id) => {
                let (_, elicitation) = thread.elicitation(id)?;
                let choices: Vec<SharedString> = match elicitation_shape(&elicitation.request) {
                    ElicitationShape::Choice { options, .. } => {
                        options.into_iter().map(|(_, title)| title.into()).collect()
                    }
                    ElicitationShape::Confirm => vec!["OK".into(), "Not now".into()],
                    ElicitationShape::Link { .. } => vec!["Open link".into()],
                    ElicitationShape::Text { .. } => return None,
                };
                let chosen = self.elicitation_choices.get(id).copied().unwrap_or(0);
                Some((choices, chosen))
            }
            PendingQuestion::Ask(id) => {
                let (_, tool_call) = thread.tool_call(id)?;
                let ToolCallStatus::WaitingForConfirmation { options, .. } = &tool_call.status
                else {
                    return None;
                };
                let chosen = self.ask_choices.get(id).copied().unwrap_or(0);
                Some((
                    ask_options(options)
                        .into_iter()
                        .map(|option| option.name.clone().into())
                        .collect(),
                    chosen,
                ))
            }
            PendingQuestion::Sort(_) => None,
        }
    }

    /// The sheet a `sort` request shows, once its call's arguments are a
    /// whole sheet (R1b: the request can arrive before them).
    fn sheet(&self, request_id: &acp::ToolCallId, cx: &App) -> Option<SortSheet> {
        let thread = self.session.as_ref()?.thread.read(cx);
        let (_, request) = thread.tool_call(request_id)?;
        let (_, call) = thread.tool_call(&sort_call_id(request)?)?;
        SortSheet::parse(call.raw_input.as_ref()?)
    }

    /// The selected row of a sheet, kept inside the rows it has now.
    fn sheet_selected_row(&self, request_id: &acp::ToolCallId, sheet: &SortSheet) -> usize {
        let selected = self
            .sheets
            .get(request_id)
            .map_or(0, |state| state.selected);
        selected.min(sheet.rows().len().saturating_sub(1))
    }

    /// The selected row's chips and its choice, if it has one.
    fn sheet_row_choices(
        &self,
        request_id: &acp::ToolCallId,
        cx: &App,
    ) -> Option<(Vec<SharedString>, Option<usize>)> {
        let sheet = self.sheet(request_id, cx)?;
        let selected = self.sheet_selected_row(request_id, &sheet);
        let set = self.sheets.get(request_id).map(|state| &state.set);
        let answer = sheet
            .answers(set.unwrap_or(&HashMap::default()))
            .get(selected)
            .copied()
            .flatten();
        let rows = sheet.rows();
        let row = rows.get(selected)?;
        Some((
            row.group
                .choices
                .iter()
                .map(|choice| choice.clone().into())
                .collect(),
            answer,
        ))
    }

    fn select_sheet_row(
        &mut self,
        request_id: &acp::ToolCallId,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        self.sheets.entry(request_id.clone()).or_default().selected = row;
        self.sheet_scroll.scroll_to_item(row);
        cx.notify();
    }

    /// `up`/`down` inside a sheet. Returns false at its edge, where the
    /// selection moves on to the thread's rows.
    fn move_sheet_row(
        &mut self,
        request_id: &acp::ToolCallId,
        offset: isize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(sheet) = self.sheet(request_id, cx) else {
            return false;
        };
        let next = self.sheet_selected_row(request_id, &sheet) as isize + offset;
        if next < 0 || next >= sheet.rows().len() as isize {
            return false;
        }
        self.select_sheet_row(request_id, next as usize, cx);
        true
    }

    /// `left`/`right`: the selected row's choice moves to the chip beside
    /// it. A row that needs you starts at the first chip.
    fn cycle_sheet_choice(
        &mut self,
        request_id: &acp::ToolCallId,
        direction: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.sheet(request_id, cx) else {
            return;
        };
        let Some((choices, answer)) = self.sheet_row_choices(request_id, cx) else {
            return;
        };
        let next = match answer {
            Some(current) if direction > 0 => (current + 1).min(choices.len().saturating_sub(1)),
            Some(current) => current.saturating_sub(1),
            None => 0,
        };
        let selected = self.sheet_selected_row(request_id, &sheet);
        if let Some(row) = sheet.rows().get(selected) {
            self.sheets
                .entry(request_id.clone())
                .or_default()
                .set
                .insert(row.item.id.clone(), next);
        }
        cx.notify();
    }

    /// `1`–`9`, or a click on a chip: sets the selected row's choice and
    /// moves to the next row.
    fn pick_sheet_choice(
        &mut self,
        request_id: &acp::ToolCallId,
        choice: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.sheet(request_id, cx) else {
            return;
        };
        let selected = self.sheet_selected_row(request_id, &sheet);
        let rows = sheet.rows();
        let Some(row) = rows.get(selected) else {
            return;
        };
        if choice >= row.group.choices.len() {
            return;
        }
        self.sheets
            .entry(request_id.clone())
            .or_default()
            .set
            .insert(row.item.id.clone(), choice);
        if selected + 1 < rows.len() {
            self.select_sheet_row(request_id, selected + 1, cx);
        }
        cx.notify();
    }

    /// `enter` on a sheet (§4.2): with a row still needing you, that row is
    /// selected and nothing is sent. Otherwise the answers are written where
    /// the `sort` tool reads them, and only then is `Apply` picked, so the
    /// tool never wakes to a missing file.
    fn apply_sheet(
        &mut self,
        request_id: &acp::ToolCallId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.sheet(request_id, cx) else {
            return;
        };
        let Some(session) = &self.session else {
            return;
        };
        let call_id = session
            .thread
            .read(cx)
            .tool_call(request_id)
            .and_then(|(_, request)| sort_call_id(request));
        let Some(call_id) = call_id else {
            return;
        };
        let path = sort_answers_file(&session.answers_dir, &call_id);
        let answers_dir = session.answers_dir.clone();
        let state = self.sheets.entry(request_id.clone()).or_default();
        if state.applying {
            return;
        }
        if let Some(unset) = sheet.answers(&state.set).iter().position(Option::is_none) {
            self.select_sheet_row(request_id, unset, cx);
            return;
        }
        let Some(answers) = sheet.answers_json(&state.set) else {
            return;
        };
        let receipt: SharedString = sheet.receipt(&state.set).into();
        state.applying = true;
        let fs = self.project.read(cx).fs().clone();
        let request_id = request_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let written = async {
                fs.create_dir(&answers_dir).await?;
                fs.atomic_write(path, answers).await
            }
            .await;
            this.update_in(cx, |this, window, cx| match written {
                Ok(()) => this.sheet_applied(&request_id, receipt, window, cx),
                Err(error) => {
                    log::error!("Thock: couldn't write the sheet's answers: {error:#}");
                    if let Some(state) = this.sheets.get_mut(&request_id) {
                        state.applying = false;
                    }
                    this.show_error(
                        "Your answers couldn't be saved, so nothing moved. Press enter to try again."
                            .to_string(),
                        cx,
                    );
                    cx.notify();
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// The answers are on disk: `Apply` lets the tool read them, and the
    /// sheet folds into its receipt line.
    fn sheet_applied(
        &mut self,
        request_id: &acp::ToolCallId,
        receipt: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        let thread = session.thread.clone();
        let apply = thread
            .read(cx)
            .tool_call(request_id)
            .and_then(|(index, request)| {
                let ToolCallStatus::WaitingForConfirmation { options, .. } = &request.status else {
                    return None;
                };
                let option = ask_options(options).into_iter().next()?;
                Some((index, option.option_id.clone(), option.kind))
            });
        let Some((entry_index, option_id, kind)) = apply else {
            return;
        };
        self.sheets.remove(request_id);
        self.ask_answers.insert(request_id.clone(), receipt);
        thread.update(cx, |thread, cx| {
            thread.authorize_tool_call(
                request_id.clone(),
                SelectedPermissionOutcome::new(option_id, kind),
                cx,
            );
        });
        self.question_settled(Some(entry_index), window, cx);
    }

    /// `right`/`l`: open the selected activity's detail, or move to the next
    /// option of a pending question.
    fn expand_activity(&mut self, _: &ExpandChatActivity, _: &mut Window, cx: &mut Context<Self>) {
        self.expand_or_cycle(1, cx);
    }

    /// `left`/`h`: close the selected activity's detail, or move to the
    /// previous option of a pending question.
    fn collapse_activity(
        &mut self,
        _: &CollapseChatActivity,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.expand_or_cycle(-1, cx);
    }

    fn expand_or_cycle(&mut self, direction: i32, cx: &mut Context<Self>) {
        if let Some(PendingQuestion::Sort(id)) = self.selected_pending_question(cx) {
            self.cycle_sheet_choice(&id, direction, cx);
            return;
        }
        if let Some(question) = self.selected_pending_question(cx) {
            self.cycle_choice(&question, direction, cx);
            return;
        }
        // A pair of chips up on its own moves its highlight too.
        if self.pair_chips_up() {
            self.pair_choice = (self.pair_choice as i32 + direction).clamp(0, 1) as usize;
            cx.notify();
            return;
        }
        // `left` on a row closes its receipt and lands on it.
        if let Some(ItemKey::Call(call_id)) = self.selected.clone() {
            if direction < 0 {
                let items = self.items(cx);
                let receipt = items.iter().find_map(|item| match item {
                    ChatItem::Row { receipt, id, .. } if *id == call_id => Some(receipt.clone()),
                    _ => None,
                });
                if let Some(receipt) = receipt {
                    self.expanded_receipts.remove(&receipt);
                    self.selected = Some(ItemKey::Receipt(receipt));
                    cx.notify();
                }
            }
            return;
        }
        let Some(ItemKey::Receipt(selected_id)) = self.selected.clone() else {
            return;
        };
        // Normalize to the receipt's key: the selected id may be a mid-run
        // call after runs merged.
        let items = self.items(cx);
        let key = items.iter().find_map(|item| match item {
            ChatItem::Receipt { key, calls }
                if calls.iter().any(|(_, call_id)| *call_id == selected_id) =>
            {
                Some(key.clone())
            }
            _ => None,
        });
        let Some(key) = key else {
            return;
        };
        if direction > 0 {
            self.expanded_receipts.insert(key);
        } else {
            self.expanded_receipts.remove(&key);
        }
        cx.notify();
    }

    /// `left`/`right` move the highlighted chip of a pending question.
    fn cycle_choice(&mut self, question: &PendingQuestion, direction: i32, cx: &mut Context<Self>) {
        let Some((choices, current)) = self.question_choices(question, cx) else {
            return;
        };
        if choices.is_empty() {
            return;
        }
        let next = if direction > 0 {
            (current + 1).min(choices.len() - 1)
        } else {
            current.saturating_sub(1)
        };
        match question {
            PendingQuestion::Elicitation(id) => {
                self.elicitation_choices.insert(id.clone(), next);
            }
            PendingQuestion::Ask(id) => {
                self.ask_choices.insert(id.clone(), next);
            }
            PendingQuestion::Sort(_) => {}
        }
        cx.notify();
    }

    /// Answers a question. The answer starts the next turn, so its time is
    /// kept for the day marks, and a bubble that was answered folds, with
    /// focus going back to where it was (§5.5).
    fn answer_question(
        &mut self,
        question: &PendingQuestion,
        choice: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn_start = self.session.as_ref().and_then(|session| {
            let thread = session.thread.read(cx);
            match question {
                PendingQuestion::Elicitation(id) => thread.elicitation(id).map(|(index, _)| index),
                PendingQuestion::Ask(id) => thread.tool_call(id).map(|(index, _)| index),
                PendingQuestion::Sort(_) => None,
            }
        });
        match question {
            PendingQuestion::Elicitation(id) => self.answer_elicitation(id, choice, cx),
            PendingQuestion::Ask(id) => self.answer_ask(id, choice, cx),
            // A sheet settles once its answers are written.
            PendingQuestion::Sort(id) => {
                self.apply_sheet(id, window, cx);
                return;
            }
        }
        self.question_settled(turn_start, window, cx);
    }

    /// The question at `turn_start` was answered: the answer starts the next
    /// turn, and a bubble folds with focus going back to where it was.
    fn question_settled(
        &mut self,
        turn_start: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(turn_start) = turn_start {
            self.turn_times.insert(turn_start, Local::now());
        }
        self.settled(cx);
        if !self.thread_open {
            self.fold(window, cx);
        }
    }

    /// Answers an `ask` request by authorizing the chosen option, which is
    /// what pi-acp hands back to the tool as the person's pick (§5.5).
    fn answer_ask(&mut self, id: &acp::ToolCallId, choice: Option<usize>, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let thread = session.thread.clone();
        let index = choice
            .or_else(|| self.ask_choices.get(id).copied())
            .unwrap_or(0);
        let chosen = thread.read(cx).tool_call(id).and_then(|(_, tool_call)| {
            let ToolCallStatus::WaitingForConfirmation { options, .. } = &tool_call.status else {
                return None;
            };
            ask_options(options).get(index).map(|option| {
                (
                    option.option_id.clone(),
                    option.kind,
                    SharedString::from(option.name.clone()),
                )
            })
        });
        let Some((option_id, kind, name)) = chosen else {
            return;
        };
        self.ask_answers.insert(id.clone(), name);
        self.ask_choices.remove(id);
        thread.update(cx, |thread, cx| {
            thread.authorize_tool_call(
                id.clone(),
                SelectedPermissionOutcome::new(option_id, kind),
                cx,
            );
        });
        cx.notify();
    }

    /// `1`–`9`, or `y`/`n` for a pair: answers the selected question, or
    /// the newest one waiting, with that chip.
    fn answer_choice(
        &mut self,
        action: &AnswerChatChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(question) = self
            .selected_pending_question(cx)
            .or_else(|| self.latest_pending_question(cx))
        else {
            self.answer_pair(action.0, window, cx);
            return;
        };
        if let PendingQuestion::Sort(id) = &question {
            self.pick_sheet_choice(id, action.0, cx);
            return;
        }
        let Some((choices, _)) = self.question_choices(&question, cx) else {
            return;
        };
        if action.0 < choices.len() {
            self.answer_question(&question, Some(action.0), window, cx);
        }
    }

    /// Picks a chip of the pair without a question behind it: the opener's,
    /// or the connect bubble's.
    fn answer_pair(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.opener_takes_keys() {
            self.answer_opener(index, window, cx);
        } else if self.waiting == Some(Waiting::Connect) {
            self.pick_connect_choice(index, window, cx);
        }
    }

    /// The opener's chips take `y`/`n` while its bubble is up, or while the
    /// thread is open with it waiting above the composer.
    fn opener_takes_keys(&self) -> bool {
        self.opener.is_some() && (self.waiting == Some(Waiting::Opener) || self.thread_open)
    }

    /// Whether a pair of chips is up without a question behind it: the
    /// connect bubble's, or the opener's.
    fn two_chips_waiting(&self) -> bool {
        self.waiting == Some(Waiting::Connect) || self.opener_takes_keys()
    }

    /// The pair's bubble is what is up, so `enter`, `left` and `right` are
    /// its; in the thread the rows keep them.
    fn pair_chips_up(&self) -> bool {
        !self.thread_open && self.two_chips_waiting()
    }

    /// The two ways in when Thock Plus isn't connected (§5.11).
    fn connect_choices() -> [SharedString; 2] {
        ["Connect Thock Plus".into(), "Use your own agent".into()]
    }

    fn pick_connect_choice(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match index {
            0 => self.open_connect(window, cx),
            1 => {
                self.set_mode(ConnectionMode::Byo, cx);
                self.fold(window, cx);
            }
            _ => {}
        }
    }

    /// Answers a pending question through the thread so the turn continues.
    /// `choice` overrides the keyboard-highlighted option when the user
    /// clicked one directly.
    fn answer_elicitation(
        &mut self,
        id: &ElicitationEntryId,
        choice: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        let thread = session.thread.clone();
        let Some((_, elicitation)) = thread.read(cx).elicitation(id) else {
            return;
        };
        if !matches!(elicitation.status, ElicitationStatus::Pending { .. }) {
            return;
        }
        let response = match elicitation_shape(&elicitation.request) {
            ElicitationShape::Choice { property, options } => {
                let index = choice
                    .or_else(|| self.elicitation_choices.get(id).copied())
                    .unwrap_or(0);
                let Some((value, _)) = options.get(index) else {
                    return;
                };
                let content = BTreeMap::from([(
                    property,
                    acp::ElicitationContentValue::String(value.clone()),
                )]);
                acp::CreateElicitationResponse::new(acp::ElicitationAction::Accept(
                    acp::ElicitationAcceptAction::new().content(content),
                ))
            }
            ElicitationShape::Text { property } => {
                let Some(editor) = self.elicitation_editors.get(id) else {
                    return;
                };
                let text = editor.read(cx).text(cx);
                let text = text.trim();
                if text.is_empty() {
                    return;
                }
                let content = BTreeMap::from([(
                    property,
                    acp::ElicitationContentValue::String(text.to_string()),
                )]);
                acp::CreateElicitationResponse::new(acp::ElicitationAction::Accept(
                    acp::ElicitationAcceptAction::new().content(content),
                ))
            }
            ElicitationShape::Link { url } => {
                cx.open_url(&url);
                return;
            }
            ElicitationShape::Confirm => {
                // The second chip is "Not now" (§5.5).
                let index = choice
                    .or_else(|| self.elicitation_choices.get(id).copied())
                    .unwrap_or(0);
                if index == 1 {
                    self.decline_elicitation(id, cx);
                    return;
                }
                acp::CreateElicitationResponse::new(acp::ElicitationAction::Accept(
                    acp::ElicitationAcceptAction::new(),
                ))
            }
        };
        thread.update(cx, |thread, cx| {
            thread.respond_to_elicitation(id, response, cx)
        });
        cx.notify();
    }

    fn decline_elicitation(&mut self, id: &ElicitationEntryId, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        session.thread.update(cx, |thread, cx| {
            thread.respond_to_elicitation(
                id,
                acp::CreateElicitationResponse::new(acp::ElicitationAction::Decline),
                cx,
            )
        });
        cx.notify();
    }

    /// `enter`: connect in the connect flow, send from the message box,
    /// answer a pending question, or open the note the selected activity
    /// names (falling back to the message box when nothing is openable).
    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        match &self.view {
            PanelView::Connect(flow) => {
                let code = flow.code_editor.read(cx).text(cx);
                self.submit_invite_code(code, window, cx);
            }
            PanelView::Chat => {
                // A pending answer box takes `enter` even though it is an
                // editor, so answering never requires the mouse.
                if let Some(question) = self.pending_question_for_confirm(window, cx) {
                    self.answer_question(&question, None, window, cx);
                } else if self.pair_chips_up() {
                    self.answer_pair(self.pair_choice, window, cx);
                } else if self.message_editor.focus_handle(cx).is_focused(window) {
                    self.send_message(&SendChatMessage, window, cx);
                } else if !self.open_selected_entry(window, cx) && self.thread_open {
                    window.focus(&self.message_editor.focus_handle(cx), cx);
                }
            }
        }
    }

    /// The question `enter` should answer: the focused answer box, or a
    /// selected pending question.
    fn pending_question_for_confirm(&self, window: &Window, cx: &App) -> Option<PendingQuestion> {
        for (id, editor) in self.elicitation_editors.iter() {
            if editor.focus_handle(cx).is_focused(window) {
                return Some(PendingQuestion::Elicitation(id.clone()));
            }
        }
        if self.message_editor.focus_handle(cx).is_focused(window) {
            return None;
        }
        self.selected_pending_question(cx)
    }

    /// `escape` (§5.12): back to the page. The connect flow closes with it,
    /// and a running turn keeps running (`StopChatTurn` is `cmd-.`).
    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.view, PanelView::Connect(_)) {
            self.cancel_connect(cx);
        }
        // On an opener, `escape` is "not now" (§5.8).
        if self.waiting == Some(Waiting::Opener) && self.bubble_up {
            self.answer_opener(1, window, cx);
            return;
        }
        self.fold(window, cx);
    }

    fn open_entry(&mut self, _: &OpenChatEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected_entry(window, cx);
    }

    /// Opens the note the selected row, bubble or receipt names: a row's note
    /// at its line, a bubble's first mentioned line, or a receipt's first
    /// note a write touched, failing that the first note the turn touched
    /// at all. Returns whether there was one.
    fn open_selected_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let vault_root = self.vault().map(|vault| vault.root.clone());
        // A bubble: the line it is about (§5.5), where `alt-enter` goes
        // when the line is quoted. With nothing selected, the latest one.
        let entry = match self.selected {
            Some(ItemKey::Entry(index)) => Some(index),
            None => self.mentions.last().map(|mention| mention.entry),
            _ => None,
        };
        if let (Some(entry), Some(vault_root)) = (entry, vault_root) {
            let mention = self
                .mentions
                .iter()
                .find(|mention| mention.entry == entry)
                .cloned();
            let Some(mention) = mention else {
                return false;
            };
            self.open_note(
                vault_root.join(&mention.path),
                Some(mention.line),
                window,
                cx,
            );
            return true;
        }
        if let Some(ItemKey::Call(call_id)) = self.selected.clone() {
            let location = session
                .thread
                .read(cx)
                .tool_call(&call_id)
                .and_then(|(_, tool_call)| tool_call.locations.first().cloned());
            let Some(location) = location else {
                return false;
            };
            self.open_note(location.path, location.line, window, cx);
            return true;
        }
        let Some(ItemKey::Receipt(selected_id)) = self.selected.clone() else {
            return false;
        };
        let items = self.items(cx);
        let calls = items.iter().find_map(|item| match item {
            ChatItem::Receipt { calls, .. }
                if calls.iter().any(|(_, call_id)| *call_id == selected_id) =>
            {
                Some(calls.clone())
            }
            _ => None,
        });
        let Some(calls) = calls else {
            return false;
        };
        let entries = session.thread.read(cx).entries();
        let tool_calls = calls
            .iter()
            .filter_map(|(index, _)| match entries.get(*index) {
                Some(AgentThreadEntry::ToolCall(tool_call)) => Some(tool_call),
                _ => None,
            });
        let mut first_path = None;
        let mut write_path = None;
        for tool_call in tool_calls {
            let Some(location) = tool_call.locations.first() else {
                continue;
            };
            if first_path.is_none() {
                first_path = Some(location.path.clone());
            }
            if matches!(
                tool_call.kind,
                acp::ToolKind::Edit | acp::ToolKind::Delete | acp::ToolKind::Move
            ) {
                write_path = Some(location.path.clone());
                break;
            }
        }
        let Some(path) = write_path.or(first_path) else {
            return false;
        };
        self.open_note(path, None, window, cx);
        true
    }

    /// Opens a note, at `line` (1-based) when there is one. Deferred: the
    /// workspace may be mid-update when a panel action reaches it.
    fn open_note(
        &self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let item = workspace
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
            if let (Some(line), Some(editor)) = (line, item.downcast::<Editor>()) {
                editor.update_in(cx, |editor, window, cx| {
                    let snapshot = editor.buffer().read(cx).snapshot(cx);
                    let point =
                        snapshot.clip_point(Point::new(line.saturating_sub(1), 0), Bias::Left);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()).nav_history(true),
                        window,
                        cx,
                        |selections| selections.select_ranges([point..point]),
                    );
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.copied_from.is_none() {
            self.pending_launch = None;
            self.show_error(
                "This vault is still opening. Try again in a moment.".to_string(),
                cx,
            );
            return;
        }
        if self.vault_owner().is_some() {
            // An invite would leave the Thock Plus credential here, which only
            // the owner of a vault holds. The bubble says where to allow it.
            self.pending_launch = None;
            if self.has_agent_credential {
                self.load_connection(cx);
            }
            if !self.thread_open {
                self.float_now(Waiting::Connect, cx);
                self.focus_bubble(window, cx);
            }
            cx.notify();
            return;
        }
        let code_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Invite code, like THOCK-7K3M-P9QX", window, cx);
            editor
        });
        self.view = PanelView::Connect(ConnectFlow {
            code_editor: code_editor.clone(),
            busy: false,
            error: None,
        });
        // With the thread folded the flow floats up as a bubble (§5.11).
        if self.thread_open {
            window.focus(&code_editor.focus_handle(cx), cx);
        } else {
            self.float_now(Waiting::Connect, cx);
            self.focus_bubble(window, cx);
        }
        cx.notify();
    }

    fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        self.view = PanelView::Chat;
        self.pending_launch = None;
        cx.notify();
    }

    fn submit_invite_code(&mut self, code: String, _window: &mut Window, cx: &mut Context<Self>) {
        let code = code.trim().to_uppercase();
        let PanelView::Connect(flow) = &mut self.view else {
            return;
        };
        if flow.busy {
            return;
        }
        if code.is_empty() {
            flow.error = Some("Enter the invite code you were given.".into());
            cx.notify();
            return;
        }
        flow.busy = true;
        flow.error = None;
        cx.notify();
        let http = cx.http_client();
        cx.spawn(async move |this, cx| {
            let base_url = cx
                .background_spawn(async move { plus::backend_url() })
                .await;
            let connected = plus::connect(&http, &base_url, &code, &plus::device_label()).await;
            let connected = match connected {
                Ok(connected) => connected,
                Err(error) => {
                    let message = match error.downcast_ref::<PlusError>() {
                        Some(error) => error.message().to_string(),
                        None => format!("Couldn't reach Thock Plus: {error:#}"),
                    };
                    return this.update(cx, |this, cx| {
                        if let PanelView::Connect(flow) = &mut this.view {
                            flow.busy = false;
                            flow.error = Some(message.into());
                        }
                        cx.notify();
                    });
                }
            };
            if let Err(error) = plus::write_credential(&connected.credential, cx).await {
                log::error!("Thock: couldn't store the Thock Plus credential: {error:#}");
                this.update(cx, |this, cx| {
                    this.show_error(
                        "Connected, but the credential couldn't be saved to your keychain; you \
                         will need to connect again next time."
                            .to_string(),
                        cx,
                    )
                })?;
            }
            this.update(cx, |this, cx| {
                this.connection = PlusConnection::Connected {
                    credential: Credential::Plus(connected.credential),
                    entitlement: connected.entitlement,
                    warned_low: false,
                };
                this.publish_entitlement(cx);
                this.view = PanelView::Chat;
                this.set_mode(ConnectionMode::Hosted, cx);
                this.continue_pending_launch(cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        // What a copy uses the Thock Agent with goes nowhere.
        if self.vault_owner().is_none()
            && let Some(sentence) = vault_role::why_sign_ins_stay(&self.project, cx)
        {
            self.show_error(sentence.to_string(), cx);
            return;
        }
        let credential = match &self.connection {
            PlusConnection::Connected { credential, .. } => Some(credential.clone()),
            _ => None,
        };
        self.session = None;
        self.reset_transcript_state();
        self.connection = PlusConnection::Disconnected;
        self.publish_entitlement(cx);
        cx.notify();
        let credential = match credential {
            Some(Credential::Agent { vault_id, .. }) => {
                self.disconnect_agent(vault_id, cx);
                return;
            }
            Some(Credential::Plus(credential)) => Some(credential),
            // The Thock Plus credential is not a copy's to delete.
            None if !matches!(self.copied_from, Some(None)) => return,
            None => None,
        };
        let http = cx.http_client();
        cx.spawn(async move |this, cx| {
            let mut is_ended = false;
            if let Some(credential) = credential {
                let base_url = cx
                    .background_spawn(async move { plus::backend_url() })
                    .await;
                match plus::disconnect(&http, &base_url, &credential).await {
                    Ok(()) => is_ended = true,
                    Err(error) => this.update(cx, |this, cx| {
                        this.show_error(
                            format!(
                                "Disconnected here, but Thock Plus couldn't be told: {error:#}"
                            ),
                            cx,
                        )
                    })?,
                }
            }
            let deleted = plus::delete_credential(cx).await;
            if is_ended {
                // Not before: whoever makes new agent credentials would still
                // find the old connection.
                cx.update(agent_access::plus_was_disconnected);
            }
            deleted?;
            this.update(cx, |_, cx| {
                cx.update_global::<ConnectionEpoch, ()>(|epoch, _| epoch.0 += 1);
            })
        })
        .detach_and_log_err(cx);
    }

    /// Gives up what this computer uses the Thock Agent with, for the vault.
    fn disconnect_agent(&mut self, vault_id: String, cx: &mut Context<Self>) {
        self.has_agent_credential = false;
        let owner = self.vault_owner().cloned();
        cx.spawn(async move |this, cx| {
            let is_ended = agent_credential::give_up(&vault_id, cx).await;
            if !is_ended {
                let place = owner.unwrap_or_else(|| "the computer that allowed it".into());
                this.update(cx, |this, cx| {
                    this.show_error(
                        format!(
                            "Disconnected here, but Thock Plus couldn't be told. Turn the Thock \
                             Agent off for this computer on {place} too."
                        ),
                        cx,
                    )
                })?;
            }
            this.update(cx, |_, cx| {
                cx.update_global::<ConnectionEpoch, ()>(|epoch, _| epoch.0 += 1);
            })
        })
        .detach_and_log_err(cx);
    }

    // --- rendering ---

    /// Thock's bubbles are set in Petrona (§5.7). Links read as plain prose,
    /// because the page shows where they point (§5.6).
    fn thock_markdown_style(&self, window: &Window, cx: &App) -> MarkdownStyle {
        let mut style = MarkdownStyle::themed(MarkdownFont::Agent, window, cx);
        style.base_text_style.font_family = THOCK_FACE.into();
        style.base_text_style.font_size = rems_from_px(15.).into();
        style.base_text_style.line_height = relative(1.42);
        style.inline_code.font_size = Some(rems_from_px(12.5).into());
        style.code_block.text.font_size = Some(rems_from_px(12.).into());
        style.link = TextStyleRefinement {
            color: Some(cx.theme().colors().text),
            ..Default::default()
        };
        style
    }

    /// Your bubbles are set in the UI face (§5.7).
    fn you_markdown_style(&self, window: &Window, cx: &App) -> MarkdownStyle {
        let mut style = MarkdownStyle::themed(MarkdownFont::Agent, window, cx);
        style.base_text_style.font_size = rems_from_px(14.).into();
        style.base_text_style.line_height = relative(1.45);
        style.inline_code.font_size = Some(rems_from_px(12.).into());
        style.code_block.text.font_size = Some(rems_from_px(12.).into());
        style
    }

    fn render_item(
        &self,
        position: usize,
        item: &ChatItem,
        entries: &[AgentThreadEntry],
        selected: bool,
        vault_root: Option<&Path>,
        day_marks: &BTreeMap<usize, String>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        // A row whose entry isn't the kind its item promises (a stale index
        // mid-stream) renders nothing rather than panicking.
        let body: AnyElement = match item {
            ChatItem::Kickoff(_) => self.render_kickoff(
                self.session
                    .as_ref()
                    .map(|session| session.title.clone())
                    .unwrap_or_default(),
                cx,
            ),
            ChatItem::User(index) => match entries.get(*index) {
                Some(AgentThreadEntry::UserMessage(message)) => {
                    self.render_user_message(message, window, cx)
                }
                _ => div().into_any_element(),
            },
            ChatItem::Reply(index) => match entries.get(*index) {
                Some(AgentThreadEntry::AssistantMessage(message)) => {
                    self.render_reply(*index, message, window, cx)
                }
                _ => div().into_any_element(),
            },
            ChatItem::Question(index) => match entries.get(*index) {
                Some(AgentThreadEntry::Elicitation(id)) => self.render_elicitation(id, cx),
                Some(AgentThreadEntry::ToolCall(tool_call))
                    if sort_call_id(tool_call).is_some() =>
                {
                    self.render_sheet(tool_call, cx)
                }
                Some(AgentThreadEntry::ToolCall(tool_call)) => self.render_ask(tool_call, cx),
                _ => div().into_any_element(),
            },
            ChatItem::Receipt { key, calls } => {
                self.render_receipt(key, calls, entries, vault_root, cx)
            }
            ChatItem::Row { index, .. } => self.render_row(*index, entries, vault_root, cx),
            ChatItem::Typing { calls } => self.render_typing(calls, entries, vault_root, cx),
        };
        // Bubbles of one side sit 3px apart, turns 10px (§5.4).
        let space_above = match item {
            ChatItem::Row { .. } => px(2.),
            ChatItem::Receipt { .. } => px(3.),
            _ => px(10.),
        };
        let day_mark = match item {
            ChatItem::Kickoff(index) | ChatItem::User(index) => day_marks.get(index).cloned(),
            _ => None,
        };
        let item_key = item.key();
        let hover_entry = match item {
            ChatItem::Reply(index) | ChatItem::Question(index) => Some(*index),
            _ => None,
        };
        v_flex()
            .id(("thock-chat-item", position))
            .w_full()
            .pt(space_above)
            // Hovering a bubble lights the lines it is about (§5.6).
            .when_some(hover_entry, |this, entry| {
                this.on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                    let hovered = hovered.then_some(entry);
                    if this.hovered_entry != hovered {
                        this.hovered_entry = hovered;
                        cx.notify();
                    }
                }))
            })
            .children(day_mark.map(|label| self.render_day_mark(label, cx)))
            .child(
                div()
                    .w_full()
                    .pl_1()
                    .border_l_2()
                    .border_color(if selected {
                        cx.theme().colors().border_focused
                    } else {
                        gpui::transparent_black()
                    })
                    .child(body),
            )
            .when_some(item_key, |this, item_key| {
                this.on_click(cx.listener(move |this, _, _window, cx| {
                    this.selected = Some(item_key.clone());
                    cx.notify();
                }))
            })
            .into_any_element()
    }

    /// `TODAY · 17:42`, centred above a turn (§5.4).
    fn render_day_mark(&self, label: String, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .justify_center()
            .pb_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(rems_from_px(11.))
                    .line_height(rems_from_px(14.))
                    .font_features(tabular_numerals())
                    .text_color(cx.theme().colors().text_placeholder)
                    .child(label),
            )
            .into_any_element()
    }

    /// The marker a ritual's kickoff leaves (decision 7): the prompt went to
    /// the agent unchanged, but it isn't something you typed.
    fn render_kickoff(&self, title: SharedString, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .justify_center()
            .gap_1()
            .text_size(rems_from_px(12.))
            .line_height(rems_from_px(16.))
            .text_color(cx.theme().colors().text_muted)
            .child("▸ You started")
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .into_any_element()
    }

    /// The typing bubble: the turn is still running, and its calls so far
    /// give the live line while the prose waits for the stop (decision 6).
    fn render_typing(
        &self,
        calls: &[(usize, acp::ToolCallId)],
        entries: &[AgentThreadEntry],
        vault_root: Option<&Path>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let summary = summarize_activity(&summary_calls(calls, entries, vault_root), true);
        h_flex()
            .gap_2()
            .items_center()
            .child(SpinnerLabel::new().size(LabelSize::Small))
            .child(self.status_line(summary, cx))
            .into_any_element()
    }

    /// One line in Thock's voice but not its weight: the live line, or the
    /// settled form of a question (`chat.status`).
    fn status_line(&self, text: impl Into<SharedString>, cx: &Context<Self>) -> Div {
        div()
            .font_family(THOCK_FACE)
            .font_weight(FontWeight::MEDIUM)
            .italic()
            .text_size(rems_from_px(12.))
            .line_height(rems_from_px(17.))
            .text_color(cx.theme().colors().text_muted)
            .child(text.into())
    }

    fn render_user_message(
        &self,
        message: &acp_thread::UserMessage,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let full_width = message
            .content
            .markdown()
            .is_some_and(|markdown| needs_full_width(markdown.read(cx).source()));
        let content: AnyElement = match message.content.markdown() {
            Some(markdown) => {
                MarkdownElement::new(markdown.clone(), self.you_markdown_style(window, cx))
                    .into_any_element()
            }
            None => Label::new(
                message
                    .content
                    .text_content(cx)
                    .unwrap_or_default()
                    .to_string(),
            )
            .into_any_element(),
        };
        self.render_you(content, full_width, cx)
    }

    /// Your bubble (§5.7): the selection surface, on the right, with the
    /// corner nearest you tightened.
    fn render_you(&self, content: AnyElement, full_width: bool, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .justify_end()
            .child(
                div()
                    .max_w(relative(0.85))
                    .when(full_width, |bubble| bubble.w(relative(0.85)))
                    .px_3()
                    .py_2()
                    .rounded(px(18.))
                    .rounded_br(px(7.))
                    .bg(cx.theme().colors().element_selected)
                    .text_size(rems_from_px(14.))
                    .line_height(relative(1.45))
                    .child(content),
            )
            .into_any_element()
    }

    /// Chips for a choice (§5.5): the key that picks the chip, as the keymap
    /// binds it right now, then the label. The highlighted one is what
    /// `enter` picks; `pick` answers with the chip's index.
    fn render_chips(
        &self,
        choices: &[SharedString],
        chosen: usize,
        pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut row = h_flex().flex_wrap().gap_1p5();
        for (index, label) in choices.iter().enumerate() {
            let pick = pick.clone();
            let is_chosen = index == chosen;
            row = row.child(
                h_flex()
                    .id(("thock-chat-chip", index))
                    .gap_1p5()
                    .items_center()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_chosen {
                        cx.theme().colors().border_focused
                    } else {
                        gpui::transparent_black()
                    })
                    .bg(cx.theme().colors().element_selected)
                    .cursor_pointer()
                    .child(
                        KeyBinding::for_action_in(&AnswerChatChoice(index), &self.focus_handle, cx)
                            .size(rems_from_px(10.)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(rems_from_px(12.5))
                            .line_height(rems_from_px(18.))
                            .child(label.clone()),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| pick(this, index, window, cx)),
                    ),
            );
        }
        row.into_any_element()
    }

    /// A question from the `ask` tool (§5.5): the question, then one chip
    /// per option. Once answered, the chip you picked is your bubble.
    fn render_ask(&self, tool_call: &ToolCall, cx: &Context<Self>) -> AnyElement {
        let question = tool_call.label.read(cx).source().clone();
        let ToolCallStatus::WaitingForConfirmation { options, .. } = &tool_call.status else {
            return match self.ask_answers.get(&tool_call.id) {
                Some(answer) => {
                    self.render_you(Label::new(answer.clone()).into_any_element(), false, cx)
                }
                None => self.status_line(question, cx).into_any_element(),
            };
        };
        let chosen = self.ask_choices.get(&tool_call.id).copied().unwrap_or(0);
        let choices: Vec<SharedString> = ask_options(options)
            .into_iter()
            .map(|option| option.name.clone().into())
            .collect();
        let id = tool_call.id.clone();
        v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(self.thock_bubble(div().child(question).into_any_element(), cx))
            .child(self.render_chips(
                &choices,
                chosen,
                move |this, index, window, cx| {
                    this.answer_question(&PendingQuestion::Ask(id.clone()), Some(index), window, cx)
                },
                cx,
            ))
            .into_any_element()
    }

    /// A sheet from the `sort` tool (V47 §4.1): the question, then every row
    /// with its choice, the footnote and the count of what is set. Only the
    /// selected row shows its chips, so five choices fit the thread's column
    /// (R3). Once applied, the receipt line is your bubble.
    fn render_sheet(&self, request: &ToolCall, cx: &Context<Self>) -> AnyElement {
        let sheet = self.sheet(&request.id, cx);
        if !matches!(
            request.status,
            ToolCallStatus::WaitingForConfirmation { .. }
        ) {
            return match (self.ask_answers.get(&request.id), sheet) {
                (Some(receipt), _) => {
                    self.render_you(Label::new(receipt.clone()).into_any_element(), false, cx)
                }
                (None, Some(sheet)) => self.status_line(sheet.question, cx).into_any_element(),
                (None, None) => div().into_any_element(),
            };
        }
        let Some(sheet) = sheet else {
            return div().into_any_element();
        };
        let empty = HashMap::default();
        let set = self
            .sheets
            .get(&request.id)
            .map_or(&empty, |state| &state.set);
        let answers = sheet.answers(set);
        let selected = self.sheet_selected_row(&request.id, &sheet);
        let colors = cx.theme().colors();
        let mut rows = Vec::new();
        let mut previous_group = None;
        for (index, (row, answer)) in sheet.rows().iter().zip(answers.iter()).enumerate() {
            let first_in_group = previous_group != Some(row.group.title.as_str());
            previous_group = Some(row.group.title.as_str());
            let is_selected = index == selected;
            let answer_label = answer.and_then(|answer| row.group.choices.get(answer));
            let choices: Vec<SharedString> = row
                .group
                .choices
                .iter()
                .map(|choice| choice.clone().into())
                .collect();
            let request_id = request.id.clone();
            let chip_request_id = request.id.clone();
            rows.push(
                v_flex()
                    .id(("thock-chat-sheet-row", index))
                    .w_full()
                    .when(first_in_group, |this| {
                        this.child(
                            div()
                                .pt_1()
                                .pb_0p5()
                                .px_2()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(rems_from_px(11.))
                                .text_color(colors.text_placeholder)
                                .child(row.group.title.to_uppercase()),
                        )
                    })
                    .child(
                        v_flex()
                            .w_full()
                            .px_2()
                            .py_1()
                            .gap_1()
                            .rounded_md()
                            .border_l_2()
                            .border_color(if is_selected {
                                colors.border_focused
                            } else {
                                gpui::transparent_black()
                            })
                            .when(is_selected, |this| this.bg(colors.element_hover))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(rems_from_px(13.))
                                            .child(row.item.text.clone()),
                                    )
                                    .child(match answer_label {
                                        Some(label) => div()
                                            .px_2()
                                            .rounded_full()
                                            .bg(colors.element_selected)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(rems_from_px(12.))
                                            .child(label.clone())
                                            .into_any_element(),
                                        None => Label::new("needs you")
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .into_any_element(),
                                    }),
                            )
                            .when_some(row.item.note.clone(), |this, note| {
                                this.child(
                                    Label::new(note).size(LabelSize::XSmall).color(Color::Muted),
                                )
                            })
                            .when(is_selected, |this| {
                                // `usize::MAX` highlights no chip: the row
                                // needs you.
                                this.child(self.render_chips(
                                    &choices,
                                    answer.unwrap_or(usize::MAX),
                                    move |this, choice, _window, cx| {
                                        // The row's own click would select
                                        // it again, undoing the move on.
                                        cx.stop_propagation();
                                        this.pick_sheet_choice(&chip_request_id, choice, cx)
                                    },
                                    cx,
                                ))
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.select_sheet_row(&request_id, index, cx)
                    })),
            );
        }
        let needs_you = answers.iter().any(Option::is_none);
        let tally = sheet_tally(&answers);
        let request_id = request.id.clone();
        v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(self.thock_bubble(div().child(sheet.question.clone()).into_any_element(), cx))
            .child(
                v_flex()
                    .w_full()
                    .p_1()
                    .gap_1()
                    .rounded(px(12.))
                    .bg(colors.text.opacity(0.04))
                    .child(
                        v_flex()
                            .id("thock-chat-sheet")
                            .w_full()
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .track_scroll(&self.sheet_scroll)
                            .children(rows),
                    )
                    .when_some(sheet.footnote.clone(), |this, footnote| {
                        this.child(
                            div().px_2().child(
                                Label::new(footnote)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .px_2()
                            .pb_1()
                            .justify_between()
                            .child(
                                Label::new(tally)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                h_flex()
                                    .id("thock-chat-sheet-apply")
                                    .gap_1p5()
                                    .items_center()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .when(!needs_you, |this| this.bg(colors.element_selected))
                                    .cursor_pointer()
                                    .child(
                                        KeyBinding::for_action_in(
                                            &menu::Confirm,
                                            &self.focus_handle,
                                            cx,
                                        )
                                        .size(rems_from_px(10.)),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(rems_from_px(12.5))
                                            .child("apply"),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_sheet(&request_id, window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// One of Thock's bubbles (§5.7): ink at 8% over the page, on the left,
    /// with the corner nearest Thock tightened.
    fn thock_bubble(&self, content: AnyElement, cx: &Context<Self>) -> Div {
        div()
            .max_w(relative(0.92))
            .px_3()
            .py_2()
            .rounded(px(18.))
            .rounded_bl(px(7.))
            .bg(cx.theme().colors().text.opacity(0.08))
            .font_family(THOCK_FACE)
            .text_size(rems_from_px(15.))
            .line_height(relative(1.42))
            .child(content)
    }

    /// Thock's reply, one bubble per paragraph (§5.4). Until the bubbles
    /// are built the whole message is one bubble.
    fn render_reply(
        &self,
        index: usize,
        message: &acp_thread::AssistantMessage,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let style = self.thock_markdown_style(window, cx);
        let mut column = v_flex().w_full().items_start().gap(px(3.));
        // A line in a note that isn't open is quoted at the top (§5.5).
        if let Some(mention) = self.quote_for(index) {
            column = column.child(self.thock_bubble(self.render_quote(mention, cx), cx));
        }
        match self.bubbles.get(&index) {
            Some(bubbles) => {
                for markdown in &bubbles.paragraphs {
                    column = column.child(self.thock_markdown_bubble(markdown, &style, cx));
                }
            }
            None => {
                for chunk in &message.chunks {
                    if let AssistantMessageChunk::Message { block, .. } = chunk
                        && let Some(markdown) = block.markdown()
                    {
                        column = column.child(self.thock_markdown_bubble(markdown, &style, cx));
                    }
                }
            }
        }
        column.into_any_element()
    }

    fn thock_markdown_bubble(
        &self,
        markdown: &Entity<Markdown>,
        style: &MarkdownStyle,
        cx: &Context<Self>,
    ) -> Div {
        let full_width = needs_full_width(markdown.read(cx).source());
        self.thock_bubble(
            MarkdownElement::new(markdown.clone(), style.clone()).into_any_element(),
            cx,
        )
        .when(full_width, |bubble| bubble.w(relative(0.92)))
    }

    /// The quoted line (§5.5): the words Thock linked, and the note they are
    /// in. `alt-enter` opens the note at the line.
    fn render_quote(&self, mention: &Mention, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .gap_0p5()
            .pl_2()
            .border_l_2()
            .border_color(cx.theme().colors().text_accent)
            .child(div().child(mention.text.clone().unwrap_or_default()))
            .child(
                div()
                    .font_family(".ZedMono")
                    .text_size(rems_from_px(11.))
                    .line_height(rems_from_px(16.))
                    .text_color(cx.theme().colors().text_placeholder)
                    .child(mention.path.to_string_lossy().into_owned()),
            )
            .into_any_element()
    }

    /// One quiet line for everything a turn did (decision 5), under the
    /// reply; `.`, `right` or a click opens its rows in place.
    fn render_receipt(
        &self,
        key: &acp::ToolCallId,
        calls: &[(usize, acp::ToolCallId)],
        entries: &[AgentThreadEntry],
        vault_root: Option<&Path>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let summary = summarize_activity(&summary_calls(calls, entries, vault_root), false);
        let expanded = self.expanded_receipts.contains(key);
        let toggle_key = key.clone();
        h_flex()
            .id(SharedString::from(format!("thock-chat-receipt-{key}")))
            .gap_1()
            .cursor_pointer()
            .text_size(rems_from_px(11.5))
            .line_height(rems_from_px(16.))
            .text_color(cx.theme().colors().text_muted)
            .hover(|this| this.text_color(cx.theme().colors().text))
            .child(summary)
            .child(if expanded { "⌄" } else { "›" })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.selected = Some(ItemKey::Receipt(toggle_key.clone()));
                if !this.expanded_receipts.remove(&toggle_key) {
                    this.expanded_receipts.insert(toggle_key.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// One row of an open receipt (decision 14): the verb, amber when it
    /// changed a note, then the vault-relative path in the mono face.
    /// Failed calls render as ordinary rows, with no error text or styling.
    fn render_row(
        &self,
        index: usize,
        entries: &[AgentThreadEntry],
        vault_root: Option<&Path>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(AgentThreadEntry::ToolCall(tool_call)) = entries.get(index) else {
            return div().into_any_element();
        };
        let (verb, change) = row_verb(&tool_call.kind);
        let location = tool_call.locations.first().cloned();
        let detail: Option<SharedString> = match &location {
            Some(location) => Some(vault_relative_label(&location.path, vault_root).into()),
            None => {
                let label = tool_call.label.read(cx).source().clone();
                let is_tool_name = tool_call
                    .tool_name
                    .as_ref()
                    .is_some_and(|name| name.as_ref() == label.as_ref());
                (!label.is_empty() && !is_tool_name).then_some(label)
            }
        };
        h_flex()
            .id(SharedString::from(format!(
                "thock-chat-row-{}",
                tool_call.id
            )))
            .w_full()
            .pl_4()
            .gap_2()
            .items_baseline()
            .font_family(".ZedMono")
            .text_size(rems_from_px(11.))
            .line_height(rems_from_px(16.))
            .text_color(cx.theme().colors().text_muted)
            .child(
                div()
                    .w(px(64.))
                    .flex_shrink_0()
                    .when(change, |this| {
                        this.text_color(cx.theme().colors().text_accent)
                    })
                    .child(verb),
            )
            .children(detail.map(|detail| div().flex_1().min_w_0().truncate().child(detail)))
            .when_some(location, |this, location| {
                this.cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_note(location.path.clone(), location.line, window, cx);
                    }))
            })
            .into_any_element()
    }

    /// A question from the agent, at full prose weight (decision 9: a
    /// question, not an approval gate). Once answered it settles into a
    /// quiet line.
    fn render_elicitation(&self, id: &ElicitationEntryId, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let Some((_, elicitation)) = session.thread.read(cx).elicitation(id) else {
            return div().into_any_element();
        };
        let message = elicitation.request.message.clone();
        if !matches!(elicitation.status, ElicitationStatus::Pending { .. }) {
            return self.status_line(message, cx).into_any_element();
        }
        let mut column = v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(self.thock_bubble(div().child(message).into_any_element(), cx));
        match elicitation_shape(&elicitation.request) {
            ElicitationShape::Choice { options, .. } => {
                let chosen = self.elicitation_choices.get(id).copied().unwrap_or(0);
                let titles: Vec<SharedString> =
                    options.into_iter().map(|(_, title)| title.into()).collect();
                let answer_id = id.clone();
                column = column.child(self.render_chips(
                    &titles,
                    chosen,
                    move |this, index, window, cx| {
                        this.answer_question(
                            &PendingQuestion::Elicitation(answer_id.clone()),
                            Some(index),
                            window,
                            cx,
                        )
                    },
                    cx,
                ));
            }
            ElicitationShape::Text { .. } => {
                if let Some(editor) = self.elicitation_editors.get(id) {
                    column = column
                        .child(
                            div()
                                .w_full()
                                .px_2()
                                .py_1()
                                .border_1()
                                .border_color(cx.theme().colors().border)
                                .rounded_md()
                                .bg(cx.theme().colors().editor_background)
                                .child(editor.clone()),
                        )
                        .child(
                            Label::new("Enter to answer")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        );
                }
            }
            // A link and a yes/no are chips too, so the keys reach them.
            shape @ (ElicitationShape::Link { .. } | ElicitationShape::Confirm) => {
                let choices: Vec<SharedString> = match shape {
                    ElicitationShape::Link { .. } => vec!["Open link".into()],
                    _ => vec!["OK".into(), "Not now".into()],
                };
                let chosen = self.elicitation_choices.get(id).copied().unwrap_or(0);
                let answer_id = id.clone();
                column = column.child(self.render_chips(
                    &choices,
                    chosen,
                    move |this, index, window, cx| {
                        this.answer_question(
                            &PendingQuestion::Elicitation(answer_id.clone()),
                            Some(index),
                            window,
                            cx,
                        )
                    },
                    cx,
                ));
            }
        }
        column.into_any_element()
    }

    /// The rows of the thread from `from` on, the way the thread shows them.
    fn render_items(&self, from: usize, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(session) = &self.session else {
            return Vec::new();
        };
        let entries = session.thread.read(cx).entries();
        let items = self.items(cx);
        let selected_position = self.selected_position(&items);
        let vault_root = self.vault().map(|vault| vault.root.clone());
        let day_marks = day_marks(&self.turn_times, Local::now().date_naive());
        items
            .iter()
            .enumerate()
            .skip(from)
            .map(|(position, item)| {
                self.render_item(
                    position,
                    item,
                    entries,
                    selected_position == Some(position),
                    vault_root.as_deref(),
                    &day_marks,
                    window,
                    cx,
                )
            })
            .collect()
    }

    /// The launch being set up, until the thread has rows of its own
    /// (`opening`): the ritual's marker or your bubble, then what the setup
    /// is doing.
    fn opening_request(&self, cx: &App) -> Option<&LaunchRequest> {
        self.opening
            .as_ref()
            .filter(|_| self.session.is_none() || self.items(cx).is_empty())
    }

    fn render_opening(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let request = self.opening_request(cx)?;
        let sent = if request.is_ritual() {
            self.render_kickoff(request.title.clone().into(), cx)
        } else {
            let text = request.kickoff.clone().unwrap_or_default();
            self.render_you(
                Label::new(text.clone()).into_any_element(),
                needs_full_width(&text),
                cx,
            )
        };
        let status: SharedString = self
            .starting
            .clone()
            .unwrap_or_else(|| summarize_activity(&[], true).into());
        Some(
            v_flex()
                .w_full()
                .pt(px(10.))
                .gap(px(10.))
                .child(sent)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(SpinnerLabel::new().size(LabelSize::Small))
                        .child(self.status_line(status, cx)),
                )
                .into_any_element(),
        )
    }

    /// V26 §5.5: the one place a broken turn is allowed to say so, in plain
    /// language without error styling, with `r` to try again.
    fn render_failure(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?;
        let failure = session.turn_failure.as_ref()?;
        let retryable = failure.retryable && session.last_sent.is_some();
        Some(
            v_flex()
                .w_full()
                .items_start()
                .gap_1p5()
                .pt(px(10.))
                .child(self.status_line(failure.message.clone(), cx))
                .when(retryable, |this| {
                    this.child(
                        h_flex()
                            .id("thock-chat-retry")
                            .gap_1p5()
                            .items_center()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(cx.theme().colors().element_selected)
                            .cursor_pointer()
                            .child(
                                KeyBinding::for_action_in(&RetryChatTurn, &self.focus_handle, cx)
                                    .size(rems_from_px(10.)),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(rems_from_px(12.5))
                                    .child("Try again"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.retry_turn(&RetryChatTurn, window, cx)
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// The thread (§5.4): every row, scrolled to the end, with older rows
    /// fading into the page at the top.
    fn render_thread(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let page = cx.theme().colors().editor_background;
        let list = v_flex()
            .id("thock-chat-list")
            .max_h_full()
            .w_full()
            .px_1()
            .pt(px(96.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .children(self.render_opening(cx))
            .children(self.render_items(0, window, cx))
            .children(self.render_failure(cx));
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(v_flex().size_full().justify_end().child(list))
            .child(div().absolute().top_0().left_0().right_0().h(px(96.)).bg(
                gpui::linear_gradient(
                    180.,
                    gpui::linear_color_stop(page, 0.),
                    gpui::linear_color_stop(page.opacity(0.), 1.),
                ),
            ))
            .child(
                div().absolute().top_2().right_1().child(
                    IconButton::new("thock-chat-new", IconName::Plus)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::for_action_title("New Chat", &NewChat))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.new_chat(&NewChat, window, cx)),
                        ),
                ),
            )
            .into_any_element()
    }

    /// Talking (§5.2): the thread in its column, the composer beside the
    /// pebble, and the lines that sit above the composer.
    fn render_talking(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let connected = matches!(self.connection, PlusConnection::Connected { .. });
        v_flex()
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(PEBBLE_RIGHT))
            .w(px(THREAD_WIDTH))
            .child(match &self.view {
                PanelView::Connect(flow) => self.render_connect(flow, cx),
                PanelView::Chat if !connected => self.render_unconnected(cx),
                PanelView::Chat => self.render_thread(window, cx),
            })
            // An opener waits above the composer while the thread is open.
            .when(self.opener.is_some() && connected, |this| {
                let time: SharedString = Local::now().format("%H:%M").to_string().into();
                this.child(
                    v_flex()
                        .w_full()
                        .pt(px(10.))
                        .gap_1()
                        .child(self.render_caption(time, cx))
                        .child(self.render_opener(cx)),
                )
            })
            .when(self.show_usage, |this| this.child(self.render_footer(cx)))
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .pb(px(PEBBLE_BOTTOM))
                    .child(div().w(px(COMPOSER_WIDTH)).child(self.render_composer(cx))),
            )
            .into_any_element()
    }

    /// Working with the thread folded (§5.2): the pebble types, with the
    /// live line under the dots.
    fn render_working(&self, cx: &Context<Self>) -> AnyElement {
        let status: SharedString = match &self.starting {
            Some(status) => status.clone(),
            None => self.live_line(cx).into(),
        };
        v_flex()
            .absolute()
            .right(px(PEBBLE_RIGHT + PEBBLE + 12.))
            .bottom(px(PEBBLE_BOTTOM))
            .items_end()
            .gap_1()
            // The folded layer is only as wide as the pebble, so the live
            // line would wrap at every letter.
            .whitespace_nowrap()
            .child(
                self.thock_bubble(
                    SpinnerLabel::new()
                        .size(LabelSize::Small)
                        .into_any_element(),
                    cx,
                ),
            )
            .child(self.status_line(status, cx))
            .into_any_element()
    }

    /// What the open turn is doing, in V26's live vocabulary.
    fn live_line(&self, cx: &App) -> String {
        let Some(session) = &self.session else {
            return summarize_activity(&[], true);
        };
        let thread = session.thread.read(cx);
        let vault_root = self.vault().map(|vault| vault.root.clone());
        match self.items(cx).last() {
            Some(ChatItem::Typing { calls }) => summarize_activity(
                &summary_calls(calls, thread.entries(), vault_root.as_deref()),
                true,
            ),
            _ => summarize_activity(&[], true),
        }
    }

    /// Needs you (§5.2): a bubble floats up from the pebble with what waits,
    /// under a caption saying who and which ritual.
    fn render_needs_you(
        &self,
        placement: Placement,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        // The caption names the ritual, or the time for a conversation Thock
        // started (§5.4).
        let detail: SharedString = if self.waiting == Some(Waiting::Opener) {
            Local::now().format("%H:%M").to_string().into()
        } else {
            self.session
                .as_ref()
                .map(|session| session.title.clone())
                .unwrap_or_else(|| "Thock".into())
        };
        let caption = self.render_caption(detail, cx);
        let content: AnyElement = match (&self.view, self.waiting) {
            (PanelView::Connect(flow), _) => self.render_connect(flow, cx),
            (_, Some(Waiting::Connect)) => self.render_unconnected(cx),
            (_, Some(Waiting::Opener)) => self.render_opener(cx),
            (_, Some(Waiting::Failure)) => self
                .render_failure(cx)
                .unwrap_or_else(|| div().into_any_element()),
            (_, Some(Waiting::Question)) => {
                // The question, and the reply it followed when there is one.
                let items = self.items(cx);
                let question = items
                    .iter()
                    .rposition(|item| matches!(item, ChatItem::Question(_)))
                    .unwrap_or(0);
                let from = question
                    .checked_sub(1)
                    .filter(|before| matches!(items.get(*before), Some(ChatItem::Reply(_))))
                    .unwrap_or(question);
                v_flex()
                    .w_full()
                    .children(self.render_items(from, window, cx))
                    .into_any_element()
            }
            (_, Some(Waiting::Reply)) => {
                let items = self.items(cx);
                let from = items
                    .iter()
                    .rposition(|item| matches!(item, ChatItem::Reply(_)))
                    .unwrap_or(0);
                v_flex()
                    .w_full()
                    .children(self.render_items(from, window, cx))
                    .into_any_element()
            }
            (_, None) => div().into_any_element(),
        };
        let bottom = match placement {
            Placement::Above(bottom) => bottom,
            Placement::Room => px(BUBBLE_BOTTOM),
        };
        // The bubble's height feeds its placement next frame.
        let height_probe = {
            let this = cx.entity();
            gpui::canvas(
                move |bounds, _window, cx| {
                    this.update(cx, |this, cx| {
                        if (this.bubble_height - bounds.size.height).abs() > px(1.) {
                            this.bubble_height = bounds.size.height;
                            cx.notify();
                        }
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        v_flex()
            .absolute()
            .right(px(PEBBLE_RIGHT))
            .bottom(bottom)
            .w(px(THREAD_WIDTH))
            .items_start()
            .gap_1()
            .child(height_probe)
            .child(caption)
            .child(content)
            .into_any_element()
    }

    /// The line for an editing computer that may not use the Thock Agent (V65
    /// §7.8).
    fn where_to_allow(&self) -> Option<String> {
        if !matches!(self.connection, PlusConnection::Disconnected) || self.has_agent_credential {
            return None;
        }
        let owner = self.vault_owner()?;
        Some(format!(
            "To use me on this computer, allow it on {owner}, where your vault lives: run \
             \"thock: allow thock agent\" there."
        ))
    }

    /// Not connected (§5.11): one bubble, and the two ways in as chips.
    fn render_unconnected(&self, cx: &Context<Self>) -> AnyElement {
        let text: SharedString = match &self.connection {
            PlusConnection::Revoked(message) => message.clone(),
            PlusConnection::Loading => "Checking your Thock Plus connection…".into(),
            _ => "I'm not connected yet.".into(),
        };
        let text = match self.where_to_allow() {
            Some(line) => v_flex().gap_2().child(text).child(line),
            None => div().child(text),
        };
        v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(self.thock_bubble(text.into_any_element(), cx))
            .child(self.render_chips(
                &Self::connect_choices(),
                self.pair_choice,
                |this, index, window, cx| this.pick_connect_choice(index, window, cx),
                cx,
            ))
            .into_any_element()
    }

    /// The pebble (§5.1): always in the corner, with its dot when something
    /// waits and a hollow ring until Thock Plus is connected.
    fn render_pebble(&self, presence: Presence, cx: &Context<Self>) -> AnyElement {
        let connected = matches!(self.connection, PlusConnection::Connected { .. });
        let dot = self.waiting.is_some() && presence != Presence::NeedsYou && !self.thread_open;
        let accent = cx.theme().colors().text_accent;
        div()
            .id("thock-chat-pebble")
            .absolute()
            .right(px(PEBBLE_RIGHT))
            .bottom(px(PEBBLE_BOTTOM))
            .size(px(PEBBLE))
            .rounded_tl(px(22.))
            .rounded_tr(px(20.))
            .rounded_br(px(21.))
            .rounded_bl(px(19.))
            .bg(cx.theme().colors().text.opacity(0.06))
            .shadow_md()
            .when(!connected, |this| {
                this.border_2().border_color(accent.opacity(0.6))
            })
            .opacity(if presence == Presence::Resting && !dot {
                0.7
            } else {
                1.
            })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .tooltip(Tooltip::for_action_title("Thock", &ToggleChatFocus))
            .child(
                div()
                    .font_family(THOCK_FACE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(rems_from_px(22.))
                    .text_color(accent)
                    .child("T"),
            )
            .when(dot, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(-2.))
                        .right(px(-2.))
                        .size(px(12.))
                        .rounded_full()
                        .bg(accent),
                )
            })
            .on_click(cx.listener(|this, _, window, cx| this.pebble_clicked(window, cx)))
            .into_any_element()
    }

    fn render_composer(&self, cx: &Context<Self>) -> AnyElement {
        let exhausted = self
            .entitlement()
            .is_some_and(|entitlement| entitlement.is_exhausted());
        // The composer is a pill with no border (§5.1).
        v_flex()
            .w_full()
            .p_2()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_end()
                    .rounded(px(18.))
                    .bg(cx.theme().colors().surface_background)
                    .shadow_sm()
                    .child(div().flex_1().min_w_0().child(self.message_editor.clone())),
            )
            .when(exhausted, |this| {
                this.child(
                    Label::new("Out of allowance for this cycle")
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                )
            })
            .into_any_element()
    }

    /// The allowance, as a bar the wife test can read: how much of this
    /// cycle is used, in the plan's own words, turning amber at the warning
    /// mark and red at zero. One line above the composer, behind
    /// `ToggleChatUsage` (§5.11).
    fn render_footer(&self, cx: &Context<Self>) -> AnyElement {
        let Some(entitlement) = self.entitlement() else {
            return div().into_any_element();
        };
        let color = if entitlement.is_exhausted() {
            cx.theme().status().error
        } else if entitlement.is_running_low() {
            cx.theme().status().warning
        } else {
            cx.theme().status().info
        };
        let label_color = if entitlement.is_exhausted() {
            Color::Error
        } else if entitlement.is_running_low() {
            Color::Warning
        } else {
            Color::Muted
        };
        v_flex()
            .w_full()
            .px_3()
            .pb_2()
            .gap_1()
            .child(
                ProgressBar::new(
                    "thock-chat-allowance",
                    entitlement.used_units.max(0) as f32,
                    entitlement.allowance_units.max(1) as f32,
                    cx,
                )
                .fg_color(color)
                .bg_color(cx.theme().colors().border_variant),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        Label::new(entitlement.balance_summary())
                            .size(LabelSize::XSmall)
                            .color(label_color),
                    )
                    .child(
                        Label::new(entitlement.plan_name.clone())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .into_any_element()
    }

    /// The connect flow (§5.11), inside a bubble: the invite code field,
    /// `enter` connects and `escape` backs out.
    fn render_connect(&self, flow: &ConnectFlow, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .items_start()
            .gap_2()
            .child(
                self.thock_bubble(
                    div()
                        .child(
                            "Enter the invite code you were given. I set everything else up: \
                            the model and the allowance, no keys, no installs.",
                        )
                        .into_any_element(),
                    cx,
                ),
            )
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .rounded(px(18.))
                    .bg(cx.theme().colors().surface_background)
                    .shadow_sm()
                    .child(flow.code_editor.clone()),
            )
            .when_some(flow.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
            .child(
                Label::new(if flow.busy {
                    "Connecting…"
                } else {
                    "Enter to connect · Esc to go back"
                })
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            )
            .into_any_element()
    }
}

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = match &self.view {
            PanelView::Connect(flow) => flow.code_editor.focus_handle(cx).is_focused(window),
            PanelView::Chat => {
                self.message_editor.focus_handle(cx).is_focused(window)
                    || self
                        .elicitation_editors
                        .values()
                        .any(|editor| editor.focus_handle(cx).is_focused(window))
            }
        };
        let mut key_context = KeyContext::new_with_defaults();
        key_context.add(CHAT_PANEL_KEY);
        let mut keyed_chips = None;
        // Single-key list navigation would shadow typing, so `editing` gates
        // it in the keymap; `menu` brings the arrow-key defaults when the
        // list has focus.
        if editing {
            key_context.add("editing");
        } else {
            key_context.add("menu");
            // The chips' keys: `1`–`9`, and `y`/`n` for a pair (§5.12).
            // A sheet's number keys pick the selected row's chip, and it
            // has no pair: `y`/`n` would answer for every row at once.
            let question = self.latest_pending_question(cx);
            let sheet = matches!(question, Some(PendingQuestion::Sort(_)));
            keyed_chips = question
                .and_then(|question| match &question {
                    PendingQuestion::Sort(id) => self
                        .sheet_row_choices(id, cx)
                        .map(|(choices, _)| choices.len()),
                    _ => self
                        .question_choices(&question, cx)
                        .map(|(choices, _)| choices.len()),
                })
                .or_else(|| self.two_chips_waiting().then_some(2));
            if let Some(count) = keyed_chips {
                key_context.add("choice");
                if count == 2 && !sheet {
                    key_context.add("choice_pair");
                }
            }
            // A nudge's chips answer to the named actions (V52 §6.2).
            if self.opener_takes_keys() && matches!(self.opener, Some(Opener::Nudge(_))) {
                key_context.add("nudge");
            }
        }
        if keyed_chips != self.keyed_chips {
            self.keyed_chips = keyed_chips;
            window.request_animation_frame();
        }

        let presence = self.presence(cx);
        // A bubble steps up to clear the caret's line, or takes the thread's
        // room when it can't (§5.3).
        let placement = if presence == Presence::NeedsYou {
            let keep_clear: Vec<Bounds<Pixels>> = self.caret_line(window, cx).into_iter().collect();
            bubble_placement(self.centre_bounds, self.bubble_height, &keep_clear)
        } else {
            Placement::Above(px(BUBBLE_BOTTOM))
        };
        let needs_room = placement == Placement::Room;
        if needs_room != self.bubble_needs_room {
            self.bubble_needs_room = needs_room;
            cx.notify();
        }
        // The underlines follow the selection, the hover and the presence
        // (§5.6); the notes are told after this frame, not during it.
        let underline_state = (self.underline_focus(), self.thread_open || self.bubble_up);
        if self.underline_state != Some(underline_state) {
            let chat = cx.weak_entity();
            cx.defer(move |cx| {
                chat.update(cx, |this, cx| this.apply_underlines(cx))
                    .log_err();
            });
        }
        // BYO mode and a folder that isn't a vault have no chat (§5.11).
        let hidden = self.mode == Some(ConnectionMode::Byo)
            || !matches!(self.vault_status, VaultStatus::Valid(_));
        let bounds_probe = {
            let this = cx.entity();
            gpui::canvas(
                move |bounds, _window, cx| {
                    this.update(cx, |this, _| this.centre_bounds = bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        // The layer spans the centre, but only the chat's own shapes take the
        // mouse and the focus: the page underneath stays yours.
        let chat = div()
            .id("thock-chat")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::send_message))
            .on_action(cx.listener(Self::stop_turn))
            .on_action(cx.listener(Self::new_chat))
            .on_action(cx.listener(Self::focus_input))
            .on_action(cx.listener(Self::focus_thread_list))
            .on_action(cx.listener(Self::open_entry))
            .on_action(cx.listener(Self::expand_activity))
            .on_action(cx.listener(Self::collapse_activity))
            .on_action(cx.listener(Self::toggle_activity))
            .on_action(cx.listener(Self::retry_turn))
            .on_action(cx.listener(Self::toggle_usage))
            .on_action(cx.listener(Self::dismiss_memory_nudge))
            .on_action(cx.listener(Self::accept_nudge_action))
            .on_action(cx.listener(Self::dismiss_nudge_action))
            .on_action(cx.listener(Self::answer_choice))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .absolute()
            .right_0()
            .bottom_0()
            .when(presence == Presence::Talking, |this| {
                this.top_0().w(px(THREAD_WIDTH + PEBBLE_RIGHT))
            })
            .child(match presence {
                Presence::Resting => div().into_any_element(),
                Presence::Working => self.render_working(cx),
                Presence::NeedsYou => self.render_needs_you(placement, window, cx),
                Presence::Talking => self.render_talking(window, cx),
            })
            .child(self.render_pebble(presence, cx));
        div()
            .size_full()
            .relative()
            .child(bounds_probe)
            .when(!hidden, |this| this.child(chat))
    }
}

impl Focusable for ChatPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::backlog_panel::BacklogFolds;
    use crate::desk_panel::DeskPanel;
    use EntryShape::{Assistant, Hidden, User};
    use acp_thread::StubAgentConnection;
    use chrono::TimeZone as _;
    use fs::{FakeFs, Fs as _};
    use gpui::{TestAppContext, VisualTestContext};
    use multi_buffer::ToPoint as _;
    use serde_json::json;
    use settings::{KeymapFile, KeymapFileLoadResult, SettingsStore};
    use workspace::MultiWorkspace;

    #[test]
    fn a_mention_is_a_vault_relative_note_and_a_line() {
        assert_eq!(
            parse_mention("daily/2026-10-19.md#L12"),
            Some((PathBuf::from("daily/2026-10-19.md"), 12))
        );
        assert_eq!(parse_mention("daily/2026-10-19.md"), None);
        assert_eq!(parse_mention("daily/2026-10-19.md#L0"), None);
        assert_eq!(parse_mention("daily/2026-10-19.md#Lx"), None);
        assert_eq!(parse_mention("https://example.com/a.md#L3"), None);
    }

    #[test]
    fn a_mention_never_leaves_the_vault() {
        assert_eq!(vault_relative("../secrets.md"), None);
        assert_eq!(vault_relative("/Users/me/Thock/daily/x.md"), None);
        assert_eq!(vault_relative("daily/../../x.md"), None);
        assert_eq!(vault_relative("./daily/x.md"), None);
        assert_eq!(vault_relative("daily/notes.txt"), None);
        assert_eq!(vault_relative(""), None);
        assert_eq!(
            vault_relative("weekly/2026-W43.md"),
            Some(PathBuf::from("weekly/2026-W43.md"))
        );
    }

    #[test]
    fn links_come_out_of_the_reply_with_their_words() {
        assert_eq!(
            links_in(
                "Shall I [tick it](daily/2026-10-19.md#L12)? Or [**John's** \
                 report](daily/2026-10-19.md#L4)."
            ),
            [
                ("tick it".to_string(), "daily/2026-10-19.md#L12".to_string()),
                (
                    "John's report".to_string(),
                    "daily/2026-10-19.md#L4".to_string()
                ),
            ]
        );
        assert!(links_in("No links here, just `code`.").is_empty());
    }

    #[test]
    fn a_mention_resolves_to_its_line_a_moved_line_or_nothing() {
        let note = "# Day planner\n- [ ] Investigate John's report\nMerge Mei's PR\n- [x] **Done** thing\n";
        // The line Thock read still holds the words.
        assert_eq!(resolve_line(Some("John's report"), 2, note), Some(1));
        // Case, whitespace and markers don't matter.
        assert_eq!(
            resolve_line(Some("investigate  JOHN'S report"), 2, note),
            Some(1)
        );
        assert_eq!(resolve_line(Some("Done thing"), 4, note), Some(3));
        // The note changed: the one line that holds the words wins.
        assert_eq!(resolve_line(Some("John's report"), 1, note), Some(1));
        // Two lines hold them: nothing is guessed.
        let twice = "- [ ] Review PR\n- [ ] Review PR again\n";
        assert_eq!(resolve_line(Some("Review PR"), 3, twice), None);
        // No line holds them: nothing.
        assert_eq!(resolve_line(Some("Workout"), 2, note), None);
        // A change's line is taken as it is, when it exists.
        assert_eq!(resolve_line(None, 3, note), Some(2));
        assert_eq!(resolve_line(None, 9, note), None);
        assert_eq!(resolve_line(None, 0, note), None);
    }

    #[test]
    fn the_underline_starts_past_the_markers() {
        assert_eq!(split_markers("  - [ ] Workout"), (8, "Workout"));
        assert_eq!(split_markers("## Calendar"), (3, "Calendar"));
        assert_eq!(split_markers("> quoted"), (2, "quoted"));
        assert_eq!(split_markers("plain words"), (0, "plain words"));
        assert!(is_block_heading("## Calendar"));
        assert!(!is_block_heading("### Smaller"));
        assert!(!is_block_heading("#hashtag"));
    }

    #[test]
    fn a_bubble_steps_up_over_the_caret_and_takes_the_room_when_it_cannot() {
        let centre = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        let bubble = px(160.);
        assert_eq!(
            bubble_placement(centre, bubble, &[]),
            Placement::Above(px(BUBBLE_BOTTOM))
        );
        // The caret's line sits where the bubble would be: the bubble moves
        // above it, with its clearance.
        let caret = Bounds::new(point(px(0.), px(650.)), size(px(800.), px(24.)));
        assert_eq!(
            bubble_placement(centre, bubble, &[caret]),
            Placement::Above(px(800. - 650. + CARET_CLEARANCE))
        );
        // A line it already clears changes nothing.
        let high = Bounds::new(point(px(0.), px(100.)), size(px(800.), px(24.)));
        assert_eq!(
            bubble_placement(centre, bubble, &[high]),
            Placement::Above(px(BUBBLE_BOTTOM))
        );
        // Near the top there is no room above the line, so it takes the
        // thread's room.
        let short = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(240.)));
        let caret = Bounds::new(point(px(0.), px(60.)), size(px(800.), px(24.)));
        assert_eq!(bubble_placement(short, bubble, &[caret]), Placement::Room);
    }

    fn tool(id: &'static str) -> EntryShape {
        EntryShape::Tool(acp::ToolCallId::from(id))
    }

    fn question(answered: bool) -> EntryShape {
        EntryShape::Question { answered }
    }

    fn keys(items: &[ChatItem]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                ChatItem::Kickoff(index) => format!("kickoff:{index}"),
                ChatItem::User(index) => format!("user:{index}"),
                ChatItem::Reply(index) => format!("reply:{index}"),
                ChatItem::Question(index) => format!("question:{index}"),
                ChatItem::Receipt { key, calls } => format!("receipt:{key}:{}", calls.len()),
                ChatItem::Row { index, .. } => format!("row:{index}"),
                ChatItem::Typing { calls } => format!("typing:{}", calls.len()),
            })
            .collect()
    }

    #[test]
    fn a_reply_splits_into_bubbles_at_blank_lines() {
        assert_eq!(
            paragraphs("Evening, Diego.\n\nSeven of eleven done.\n"),
            ["Evening, Diego.", "Seven of eleven done."]
        );
        assert_eq!(
            paragraphs("- one\n- two\n\n\n\nThree"),
            ["- one\n- two", "Three"]
        );
        assert_eq!(
            paragraphs("Before\n\n```\ncode\n\nmore code\n```\n\nAfter"),
            ["Before", "```\ncode\n\nmore code\n```", "After"]
        );
        assert!(paragraphs("  \n\n").is_empty());
    }

    #[test]
    fn day_marks_open_a_day_and_a_pause_longer_than_thirty_minutes() {
        let at = |day: u32, hour: u32, minute: u32| {
            Local
                .with_ymd_and_hms(2026, 10, day, hour, minute, 0)
                .single()
                .unwrap()
        };
        let times = BTreeMap::from([
            (0, at(19, 17, 42)),
            (4, at(19, 17, 50)),
            (9, at(19, 18, 25)),
            (12, at(20, 9, 5)),
        ]);
        let marks = day_marks(&times, NaiveDate::from_ymd_opt(2026, 10, 19).unwrap());
        assert_eq!(
            marks,
            BTreeMap::from([
                (0, "TODAY · 17:42".to_string()),
                (9, "TODAY · 18:25".to_string()),
                (12, "TUESDAY · 09:05".to_string()),
            ])
        );
    }

    #[test]
    fn narration_between_tool_calls_folds_into_one_receipt() {
        // §6.1: the run's entries become a marker, the reply and a receipt.
        let items = build_items(
            vec![
                User,
                tool("a"),
                Assistant,
                tool("b"),
                Assistant,
                tool("c"),
                Assistant,
            ],
            true,
            false,
        );
        assert_eq!(keys(&items), ["kickoff:0", "reply:6", "receipt:a:3"]);
    }

    #[test]
    fn nothing_before_your_first_message_renders() {
        // Decision 8: a runtime's prelude before the first turn is dropped.
        let items = build_items(vec![Assistant, tool("x"), User, Assistant], false, false);
        assert_eq!(keys(&items), ["user:2", "reply:3"]);
    }

    #[test]
    fn a_question_ends_the_visible_turn_and_its_answer_starts_the_next() {
        let items = build_items(
            vec![
                User,
                tool("a"),
                Assistant,
                question(true),
                tool("b"),
                Assistant,
            ],
            false,
            false,
        );
        assert_eq!(
            keys(&items),
            [
                "user:0",
                "reply:2",
                "receipt:a:1",
                "question:3",
                "reply:5",
                "receipt:b:1"
            ]
        );
    }

    #[test]
    fn a_live_turn_types_instead_of_showing_its_prose() {
        // Decision 6: the reply appears when the turn stops.
        let items = build_items(vec![User, tool("a"), Assistant], false, true);
        assert_eq!(keys(&items), ["user:0", "typing:1"]);
        let items = build_items(vec![User], false, true);
        assert_eq!(keys(&items), ["user:0", "typing:0"]);
    }

    #[test]
    fn a_pending_question_stops_the_turn_rather_than_typing() {
        let items = build_items(
            vec![User, tool("a"), Assistant, question(false)],
            false,
            true,
        );
        assert_eq!(
            keys(&items),
            ["user:0", "reply:2", "receipt:a:1", "question:3"]
        );
    }

    #[test]
    fn a_turn_without_prose_still_shows_its_receipt() {
        let items = build_items(vec![User, tool("a"), tool("b")], false, false);
        assert_eq!(keys(&items), ["user:0", "receipt:a:2"]);
    }

    #[test]
    fn hidden_entries_fold_into_nothing() {
        let items = build_items(
            vec![User, Hidden, tool("a"), Hidden, Assistant, Hidden],
            false,
            false,
        );
        assert_eq!(keys(&items), ["user:0", "reply:4", "receipt:a:1"]);
    }

    #[test]
    fn a_receipt_keeps_its_key_while_the_run_grows() {
        // V26 R4: expansion and selection keyed by the receipt survive the
        // re-fold of a growing turn.
        let before = build_items(vec![User, tool("a")], false, false);
        let after = build_items(
            vec![User, tool("a"), Assistant, tool("b"), tool("c")],
            false,
            false,
        );
        let key_of = |items: &[ChatItem]| {
            items.iter().find_map(|item| match item {
                ChatItem::Receipt { key, .. } => Some(key.clone()),
                _ => None,
            })
        };
        assert_eq!(key_of(&before), key_of(&after));
        assert_eq!(key_of(&after), Some(acp::ToolCallId::from("a")));
    }

    #[test]
    fn only_a_ritual_kickoff_becomes_a_marker() {
        let items = build_items(vec![User, Assistant, User, Assistant], true, false);
        assert_eq!(keys(&items), ["kickoff:0", "reply:1", "user:2", "reply:3"]);
        let items = build_items(vec![User, Assistant], false, false);
        assert_eq!(keys(&items), ["user:0", "reply:1"]);
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
            crate::agent_panel::init(cx);
            init(cx);
            crate::desk_layout::init(cx);
            // The shipped keymap, so a missing or shadowed binding fails here.
            let bindings = match KeymapFile::load(
                include_str!("../../../assets/keymaps/default-linux.json"),
                cx,
            ) {
                KeymapFileLoadResult::Success { key_bindings }
                | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
                KeymapFileLoadResult::JsonParseFailure { error } => panic!("bad keymap: {error}"),
            };
            cx.bind_keys(bindings);
        });
    }

    /// The chat over a project that a test has set up, in a window of its own.
    pub(crate) struct Chat {
        panel: Entity<ChatPanel>,
        pub cx: VisualTestContext,
    }

    impl Chat {
        pub fn over(project: &Entity<Project>, cx: &mut TestAppContext) -> Self {
            cx.update(|cx| {
                if cx.has_global::<ConnectionEpoch>() {
                    return;
                }
                theme_settings::init(theme::LoadThemes::JustBase, cx);
                release_channel::init(semver::Version::new(0, 0, 0), cx);
                editor::init(cx);
                crate::agent_panel::init(cx);
                init(cx);
            });
            let project = project.clone();
            let window =
                cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
            let workspace = window
                .read_with(cx, |multi, _| multi.workspace().clone())
                .unwrap();
            let panel = workspace.read_with(cx, |workspace, _| {
                ChatPanel::in_workspace(workspace).expect("the chat is mounted")
            });
            let cx = VisualTestContext::from_window(window.into(), cx);
            Self { panel, cx }
        }

        /// The gateway key the Thock Agent would run with.
        pub fn key(&self) -> Option<String> {
            self.panel.read_with(&self.cx, |panel, _| {
                let gateway = panel.entitlement()?.gateway.as_ref()?;
                Some(gateway.api_key.clone())
            })
        }

        pub fn is_disconnected(&self) -> bool {
            self.panel.read_with(&self.cx, |panel, _| {
                matches!(panel.connection, PlusConnection::Disconnected)
            })
        }

        pub fn where_to_allow(&self) -> Option<String> {
            self.panel
                .read_with(&self.cx, |panel, _| panel.where_to_allow())
        }

        /// Whether the bubble with the ways to connect is up.
        pub fn offers_to_connect(&self) -> bool {
            self.panel.read_with(&self.cx, |panel, _| {
                panel.bubble_up && panel.waiting == Some(Waiting::Connect)
            })
        }

        /// Whether it asks for an invite code.
        pub fn asks_for_an_invite(&self) -> bool {
            self.panel.read_with(&self.cx, |panel, _| {
                matches!(panel.view, PanelView::Connect(_))
            })
        }

        pub fn disconnect(&mut self) {
            self.panel
                .update(&mut self.cx, |panel, cx| panel.disconnect(cx));
        }

        /// The server says that the connection was ended.
        pub fn is_refused(&mut self) {
            self.panel.update(&mut self.cx, |panel, cx| {
                let PlusConnection::Connected { credential, .. } = &panel.connection else {
                    panic!("Thock Plus isn't connected");
                };
                let error = PlusError::Revoked("ended".into());
                panel.apply_entitlement_result(credential.clone(), Err(error.into()), cx)
            });
        }

        /// As after connecting.
        pub fn connect_again(&mut self) {
            self.panel
                .update(&mut self.cx, |panel, cx| panel.load_connection(cx));
        }

        /// What it does after every turn.
        pub fn read_again(&mut self) {
            self.panel
                .update(&mut self.cx, |panel, cx| panel.refresh_entitlement(cx));
        }

        pub fn close(mut self) {
            self.cx.update(|window, _| window.remove_window());
            drop(self.panel);
            self.cx.run_until_parked();
        }
    }

    struct Setup {
        workspace: Entity<Workspace>,
        panel: Entity<ChatPanel>,
        project: Entity<Project>,
        fs: Arc<FakeFs>,
        root: PathBuf,
        cx: VisualTestContext,
        _vault_dir: tempfile::TempDir,
    }

    /// Fourteen numbered lines, so a row can open the note at line 12.
    const NOTE: &str = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n\
                        line 9\nline 10\nline 11\nline 12\nline 13\nline 14\n";

    /// A vault with today's note, the chat mounted over the centre by
    /// `init`'s observer, and no session yet.
    async fn setup(cx: &mut TestAppContext) -> Setup {
        init_test(cx);
        let vault_dir = tempfile::tempdir().unwrap();
        let root = vault_dir.path().to_path_buf();
        std::fs::create_dir_all(root.join(".thock")).unwrap();
        std::fs::write(root.join(".thock/config.toml"), "schema = 1\n").unwrap();
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            &root,
            json!({
                ".thock": { "config.toml": "schema = 1\n" },
                "daily": { "2026-10-19.md": NOTE },
            }),
        )
        .await;
        let project = Project::test(fs.clone(), [root.as_path()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let cx = cx.clone();
        let workspace = multi_workspace.read_with(&cx, |multi, _| multi.workspace().clone());
        cx.run_until_parked();
        let panel = workspace.read_with(&cx, |workspace, _| {
            ChatPanel::in_workspace(workspace).expect("the chat is mounted over the centre")
        });
        Setup {
            workspace,
            panel,
            project,
            fs,
            root,
            cx,
            _vault_dir: vault_dir,
        }
    }

    fn bubble_up(setup: &Setup) -> bool {
        setup.panel.read_with(&setup.cx, |panel, _| panel.bubble_up)
    }

    fn waiting(setup: &Setup) -> Option<Waiting> {
        setup.panel.read_with(&setup.cx, |panel, _| panel.waiting)
    }

    fn desk_open(setup: &Setup) -> bool {
        setup.workspace.read_with(&setup.cx, |workspace, cx| {
            workspace.right_dock().read(cx).is_open()
        })
    }

    fn advance(setup: &mut Setup, duration: Duration) {
        setup.cx.executor().advance_clock(duration);
        setup.cx.run_until_parked();
    }

    fn resize(setup: &mut Setup, width: f32, height: f32) {
        setup.cx.simulate_resize(size(px(width), px(height)));
        setup.cx.update(|window, _| window.refresh());
        setup.cx.run_until_parked();
    }

    /// Docks the Desk on the right, open at its default width.
    fn add_desk(setup: &mut Setup) {
        setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                let desk = DeskPanel::new(workspace, BacklogFolds::default(), window, cx);
                workspace.add_panel(desk, window, cx);
                workspace.open_panel::<DeskPanel>(window, cx);
            });
        setup.cx.run_until_parked();
    }

    /// Opens today's note in the centre and puts the focus in it.
    async fn open_note(setup: &mut Setup) -> Entity<Editor> {
        let path = setup.root.join("daily/2026-10-19.md");
        let project_path = setup
            .project
            .read_with(&setup.cx, |project, cx| {
                project.find_project_path(&path, cx)
            })
            .expect("the note is in the vault");
        let editor = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, window, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        setup.cx.focus(&editor);
        setup.cx.run_until_parked();
        editor
    }

    fn is_focused<V: Focusable + 'static>(setup: &mut Setup, entity: &Entity<V>) -> bool {
        setup.cx.update(|window, cx| {
            entity
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        })
    }

    fn presence(setup: &Setup) -> Presence {
        setup
            .panel
            .read_with(&setup.cx, |panel, cx| panel.presence(cx))
    }

    /// Pretends Thock Plus is connected, so the summon key opens the thread
    /// rather than the connect bubble (§5.11).
    fn connect(setup: &mut Setup) {
        let entitlement: Entitlement = serde_json::from_value(json!({
            "user_id": "u1",
            "status": "active",
            "plan_id": "plus",
            "plan_name": "Thock Plus",
            "allowance_units": 100,
            "remaining_units": 100,
        }))
        .expect("a valid entitlement");
        setup.panel.update(&mut setup.cx, |panel, cx| {
            panel.connection = PlusConnection::Connected {
                credential: Credential::Plus("test".to_string()),
                entitlement,
                warned_low: false,
            };
            cx.notify();
        });
    }

    /// The thread's room as the workspace was last asked to keep it.
    fn room(setup: &Setup) -> Option<Pixels> {
        setup.workspace.read_with(&setup.cx, |workspace, _| {
            workspace
                .center_anchor()
                .and_then(|anchor| anchor.thread)
                .map(|thread| thread.width)
        })
    }

    fn desk_mark_shown(setup: &Setup) -> bool {
        setup.workspace.read_with(&setup.cx, |workspace, _| {
            workspace
                .center_row()
                .tide_mark(workspace::dock::DockPosition::Right)
        })
    }

    fn editor_width(setup: &Setup, editor: &Entity<Editor>) -> Pixels {
        editor.read_with(&setup.cx, |editor, _| {
            editor
                .last_bounds()
                .map(|bounds| bounds.size.width)
                .unwrap_or_default()
        })
    }

    fn edit(id: &'static str, path: PathBuf, line: u32) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, "Edit")
                .kind(acp::ToolKind::Edit)
                .status(acp::ToolCallStatus::Completed)
                .locations(vec![acp::ToolCallLocation::new(path).line(line)]),
        )
    }

    #[gpui::test]
    async fn an_open_receipt_lists_its_rows_and_enter_opens_the_note_at_its_line(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let note = setup.root.join("daily/2026-10-19.md");
        let updates = vec![
            edit("edit-1", note.clone(), 12),
            read("read-1", note.clone()),
            says("Ticked."),
        ];
        start_wrap_today(&mut setup, connection, None, updates).await;
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nTicked.\nUpdated daily/2026-10-19.md"
        );

        // The reply floated up; the first summon focuses it, the second opens
        // the thread, and `shift-tab` leaves the composer for the last row.
        setup.cx.simulate_keystrokes("ctrl-? ctrl-? shift-tab");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        setup.cx.simulate_keystrokes("right");
        // Reads before changes (§5.4), whatever order the calls came in.
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nTicked.\nUpdated daily/2026-10-19.md\n  read \
             daily/2026-10-19.md\n  changed daily/2026-10-19.md"
        );
        setup.cx.simulate_keystrokes("down down left");
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nTicked.\nUpdated daily/2026-10-19.md",
            "left on a row closes its receipt"
        );

        setup.cx.simulate_keystrokes("right down down enter");
        setup.cx.run_until_parked();
        let cursor_row = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, _, cx| {
                let editor = workspace
                    .active_item_as::<Editor>(cx)
                    .expect("the note opened");
                editor.update(cx, |editor, cx| {
                    let snapshot = editor.display_snapshot(cx);
                    editor.selections.newest::<Point>(&snapshot).head().row
                })
            });
        assert_eq!(cursor_row, 11, "the cursor sits on the row's line");
    }

    /// Attaches a stub agent session to the panel as a Wrap Today launch.
    /// `prelude` is sent before the kickoff, the way pi-acp's startup notice
    /// is, and `updates` play during the kickoff turn, which then ends.
    async fn start_wrap_today(
        setup: &mut Setup,
        connection: Rc<StubAgentConnection>,
        prelude: Option<&str>,
        updates: Vec<acp::SessionUpdate>,
    ) -> acp::SessionId {
        let work_dirs = setup
            .project
            .read_with(&setup.cx, |project, cx| project.default_path_list(cx));
        let thread = setup
            .cx
            .update(|_, cx| {
                connection
                    .clone()
                    .new_session(setup.project.clone(), work_dirs, cx)
            })
            .await
            .unwrap();
        let session_id = thread.read_with(&setup.cx, |thread, _| thread.session_id().clone());
        if let Some(prelude) = prelude {
            setup.cx.update(|_, cx| {
                connection.send_update(session_id.clone(), says(prelude), cx);
            });
        }
        connection.set_next_prompt_updates(updates);
        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.attach_session(
                LaunchRequest::run_skill(
                    "Wrap Today",
                    "routines/timeline/skills/wrap-today.md",
                    ModelTier::Default,
                ),
                connection,
                thread,
                PathBuf::from("/data/pi/default/answers"),
                0,
                window,
                cx,
            );
        });
        setup.cx.run_until_parked();
        session_id
    }

    fn visible(setup: &Setup) -> String {
        setup
            .panel
            .read_with(&setup.cx, |panel, cx| panel.visible_text(cx))
    }

    fn says(text: &str) -> acp::SessionUpdate {
        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text.into()))
    }

    fn read(id: &'static str, path: PathBuf) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, "Read")
                .kind(acp::ToolKind::Read)
                .status(acp::ToolCallStatus::Completed)
                .locations(vec![acp::ToolCallLocation::new(path)]),
        )
    }

    fn search(id: &'static str) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, "Search")
                .kind(acp::ToolKind::Search)
                .status(acp::ToolCallStatus::Completed),
        )
    }

    const NOTICE: &str = "New version available: v1.3.0 (installed v0.85.1). Run: `npm i -g \
                          @earendil-works/pi-coding-agent`";

    #[gpui::test]
    async fn a_ritual_run_reads_as_a_marker_a_reply_and_a_receipt(cx: &mut TestAppContext) {
        // §6.1: the twelve entries of the Wrap Today run from the screenshot.
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let root = setup.root.clone();
        let updates = vec![
            read(
                "read-1",
                root.join("routines/timeline/skills/wrap-today.md"),
            ),
            says("I'll walk through this step by step. Step 1: Locate today's note"),
            search("search-1"),
            says("Now let me check the sources configuration for code repositories:"),
            read("read-2", root.join("routines/timeline/sources.md")),
            says("Let me pull in today's code activity and scan recent days:"),
            search("search-2"),
            says("Now let me check memory/index.md to understand this person's patterns:"),
            read("read-3", root.join("memory/index.md")),
            says(
                "Based on what I've found, I need to ask about one task. Should I mark it as done?",
            ),
        ];
        start_wrap_today(&mut setup, connection, Some(NOTICE), updates).await;
        let text = visible(&setup);
        assert_eq!(
            text,
            "You started Wrap Today\n\
             Based on what I've found, I need to ask about one task. Should I mark it as done?\n\
             Looked through your notes"
        );
        // G7: no mechanics in the default view.
        for leak in [
            "npm",
            "New version",
            "let me check",
            "Read and execute",
            "ENOENT",
            "/Users",
        ] {
            assert!(!text.contains(leak), "{leak:?} leaked into {text:?}");
        }
    }

    #[gpui::test]
    async fn the_reply_waits_for_the_turn_to_stop(cx: &mut TestAppContext) {
        // Decision 6: while Thock works the thread types, and the prose that
        // streamed appears whole when the turn stops.
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let session_id = start_wrap_today(&mut setup, connection.clone(), None, vec![]).await;
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nWorking behind the scenes…"
        );
        let note = setup.root.join("daily/2026-10-19.md");
        setup.cx.update(|_, cx| {
            connection.send_update(session_id.clone(), read("read-1", note), cx);
            connection.send_update(session_id.clone(), says("Done. Seven of eleven."), cx);
        });
        setup.cx.run_until_parked();
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nLooking at daily/2026-10-19.md…"
        );
        connection.end_turn(session_id, acp::StopReason::EndTurn);
        setup.cx.run_until_parked();
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nDone. Seven of eleven.\nLooked at daily/2026-10-19.md"
        );
    }

    #[gpui::test]
    async fn a_reply_streamed_in_pieces_shows_whole_when_the_turn_stops(cx: &mut TestAppContext) {
        // The thread buffers every piece after the first and flushes it as
        // the turn stops, after the last `EntryUpdated`.
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let session_id = start_wrap_today(&mut setup, connection.clone(), None, vec![]).await;
        setup.cx.update(|_, cx| {
            connection.send_update(session_id.clone(), says("I"), cx);
            connection.send_update(
                session_id.clone(),
                says(" found three PRs:\n\n1. Refactor\n2. Robustness"),
                cx,
            );
        });
        setup.cx.run_until_parked();
        connection.end_turn(session_id, acp::StopReason::EndTurn);
        setup.cx.run_until_parked();
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nI found three PRs:\n\n1. Refactor\n2. Robustness"
        );
    }

    #[test]
    fn lists_tables_and_code_take_the_bubble_full_width() {
        assert!(needs_full_width("1. Refactor\n2. Robustness"));
        assert!(needs_full_width("- one\n- two"));
        assert!(needs_full_width("| a | b |\n|---|---|\n| 1 | 2 |"));
        assert!(needs_full_width("```\ncode\n```"));
        assert!(!needs_full_width("I found three PRs in today's note:"));
        assert!(!needs_full_width("## Today\n**Seven** of eleven, `done`."));
    }

    fn visible_chips(setup: &Setup) -> Vec<String> {
        setup
            .panel
            .read_with(&setup.cx, |panel, cx| panel.visible_chips(cx))
    }

    fn generating(setup: &Setup) -> bool {
        setup
            .panel
            .read_with(&setup.cx, |panel, cx| panel.is_generating(cx))
    }

    /// The permission request pi-acp raises for an extension's `select`.
    fn ask_request(id: &'static str, question: &str) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, question)
                .kind(acp::ToolKind::Other)
                .status(acp::ToolCallStatus::Pending)
                .raw_input(json!({ "method": "select", "title": question })),
        )
    }

    /// The model's own call of the `ask` tool.
    fn ask_call(id: &'static str, question: &str, options: &[&str]) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, "ask")
                .kind(acp::ToolKind::Other)
                .status(acp::ToolCallStatus::InProgress)
                .raw_input(json!({ "question": question, "options": options })),
        )
    }

    fn choices(labels: &[&str]) -> PermissionOptions {
        PermissionOptions::Flat(
            labels
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    acp::PermissionOption::new(
                        format!("choice-{index}"),
                        *label,
                        acp::PermissionOptionKind::AllowOnce,
                    )
                })
                .collect(),
        )
    }

    /// The §6.2 question, raised through the `ask` tool with `labels` as
    /// its chips: the turn is waiting on it when this returns.
    async fn ask_question(setup: &mut Setup, labels: &[&str]) -> Rc<StubAgentConnection> {
        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(acp::ToolCallId::from("pi-ui-1"), choices(labels))]),
        ));
        let updates = vec![
            says("John's report looks handled. Shall I tick it?"),
            ask_call("ask-1", "Tick John's report?", labels),
            ask_request("pi-ui-1", "Tick John's report?"),
        ];
        start_wrap_today(setup, connection.clone(), None, updates).await;
        connection
    }

    /// Raises a yes/no from the agent, a form that asks for nothing, on the
    /// open session. The task resolves with the answer.
    fn raise_confirm(setup: &mut Setup) -> Task<acp::CreateElicitationResponse> {
        let thread = setup
            .panel
            .read_with(&setup.cx, |panel, _| {
                panel.session.as_ref().map(|session| session.thread.clone())
            })
            .expect("a session is open");
        let session_id = thread.read_with(&setup.cx, |thread, _| thread.session_id().clone());
        let response = thread
            .update(&mut setup.cx, |thread, cx| {
                thread.request_elicitation(
                    acp::CreateElicitationRequest::new(
                        acp::ElicitationFormMode::new(
                            acp::ElicitationSessionScope::new(session_id),
                            acp::ElicitationSchema::new(),
                        ),
                        "File what I noted about you?",
                    ),
                    cx,
                )
            })
            .expect("a valid request");
        setup.cx.run_until_parked();
        response
    }

    #[gpui::test]
    async fn an_ask_request_shows_chips_and_a_number_key_answers_it(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        ask_question(&mut setup, &["Tick it", "Not yet", "Later"]).await;
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nJohn's report looks handled. Shall I tick it?\nTick John's report?"
        );
        assert_eq!(visible_chips(&setup), ["Tick it", "Not yet", "Later"]);
        // Never granted on your behalf: the turn is still waiting, as a
        // bubble that took no focus.
        assert!(generating(&setup));
        assert_eq!(presence(&setup), Presence::NeedsYou);

        setup.cx.simulate_keystrokes("ctrl-? 2");
        setup.cx.run_until_parked();
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nJohn's report looks handled. Shall I tick it?\nNot yet"
        );
        assert!(visible_chips(&setup).is_empty());
        assert!(!generating(&setup));
    }

    #[gpui::test]
    async fn a_question_floats_up_without_taking_focus_and_y_answers_it(cx: &mut TestAppContext) {
        // §6.2 and G3: visible without opening anything, answered with the
        // summon key and one key, and focus is back in the note after.
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        assert_eq!(presence(&setup), Presence::NeedsYou);
        assert!(
            is_focused(&mut setup, &editor),
            "a bubble takes no focus by itself"
        );

        setup.cx.simulate_keystrokes("ctrl-?");
        let panel = setup.panel.clone();
        assert!(is_focused(&mut setup, &panel));
        setup.cx.simulate_keystrokes("y");
        setup.cx.run_until_parked();
        assert!(
            visible(&setup).ends_with("\nTick it"),
            "{}",
            visible(&setup)
        );
        assert!(!generating(&setup));
        assert!(
            is_focused(&mut setup, &editor),
            "focus goes back to the note"
        );
        assert_eq!(presence(&setup), Presence::Resting);
    }

    #[gpui::test]
    async fn escape_folds_a_bubble_into_the_dot(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        setup.cx.simulate_keystrokes("ctrl-? escape");
        setup.cx.run_until_parked();
        // The question still waits, folded into the dot, and the turn runs.
        assert_eq!(presence(&setup), Presence::Working);
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(panel.waiting, Some(Waiting::Question));
            assert!(!panel.bubble_up);
        });
        assert!(is_focused(&mut setup, &editor));
        // It doesn't float up again by itself; the summon key brings the
        // thread, with the question in it.
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(visible_chips(&setup), ["Tick it", "Not yet"]);
    }

    /// A Wrap Today sheet: a finished task, one that is going to Soon, one
    /// that needs you, and a reminder.
    fn wrap_sheet() -> serde_json::Value {
        json!({
            "question": "Where should today's loose ends go?",
            "groups": [
                {
                    "title": "Tasks",
                    "choices": ["Done", "Soon", "Someday", "Leave"],
                    "items": [
                        {
                            "id": "t1",
                            "text": "Draft Q4 budget",
                            "note": "commit 3f1c2a \"budget v1\"",
                            "suggested": "Done",
                        },
                        {
                            "id": "t2",
                            "text": "Call the plumber",
                            "note": "carried 2 days",
                            "suggested": "Soon",
                        },
                        { "id": "t3", "text": "Renew passport" },
                    ],
                },
                {
                    "title": "Reminders",
                    "choices": ["Done", "Tomorrow 09:00", "Next week", "Drop", "Leave"],
                    "items": [
                        { "id": "r1", "text": "Pay rent", "suggested": "Tomorrow 09:00" },
                    ],
                },
            ],
            "footnote": "Already in your backlog: Fix the bike",
        })
    }

    /// The model's own call of the `sort` tool.
    fn sort_call(id: &'static str, sheet: serde_json::Value) -> acp::SessionUpdate {
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, "sort")
                .kind(acp::ToolKind::Other)
                .status(acp::ToolCallStatus::InProgress)
                .raw_input(sheet),
        )
    }

    /// The `select` the `sort` tool raises to hold the turn.
    fn sort_request(id: &'static str, call_id: &str) -> acp::SessionUpdate {
        let title = format!("sort:{call_id}");
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id, title.clone())
                .kind(acp::ToolKind::Other)
                .status(acp::ToolCallStatus::Pending)
                .raw_input(json!({ "method": "select", "title": title, "options": ["Apply"] })),
        )
    }

    /// Raises `wrap_sheet` through the `sort` tool: the turn is waiting on
    /// it when this returns.
    async fn sort_question(setup: &mut Setup) -> Rc<StubAgentConnection> {
        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(acp::ToolCallId::from("pi-ui-1"), choices(&["Apply"]))]),
        ));
        let updates = vec![
            says("Here's what's still open."),
            sort_call("call_1", wrap_sheet()),
            sort_request("pi-ui-1", "call_1"),
        ];
        start_wrap_today(setup, connection.clone(), None, updates).await;
        connection
    }

    fn sheet_lines(setup: &Setup) -> Vec<String> {
        visible(setup)
            .lines()
            .skip_while(|line| !line.starts_with("Where should"))
            .map(str::to_string)
            .collect()
    }

    fn answers_file(setup: &Setup) -> PathBuf {
        setup.panel.read_with(&setup.cx, |panel, _| {
            let session = panel.session.as_ref().expect("a session is open");
            sort_answers_file(&session.answers_dir, &acp::ToolCallId::from("call_1"))
        })
    }

    /// The shipped vim keymap. `vim::MenuSelectNext` lives in the vim crate,
    /// which this crate doesn't link; it dispatches `menu::SelectNext`.
    fn bind_vim(setup: &mut Setup) {
        setup.cx.update(|_, cx| {
            let bindings =
                match KeymapFile::load(include_str!("../../../assets/keymaps/vim.json"), cx) {
                    KeymapFileLoadResult::Success { key_bindings }
                    | KeymapFileLoadResult::SomeFailedToLoad { key_bindings, .. } => key_bindings,
                    KeymapFileLoadResult::JsonParseFailure { error } => {
                        panic!("bad keymap: {error}")
                    }
                };
            cx.bind_keys(bindings);
            cx.bind_keys([
                gpui::KeyBinding::new("j", menu::SelectNext, Some("ThockChatPanel && !editing")),
                gpui::KeyBinding::new(
                    "k",
                    menu::SelectPrevious,
                    Some("ThockChatPanel && !editing"),
                ),
            ]);
        });
    }

    #[test]
    fn a_sheet_parses_only_once_the_tool_would_take_it() {
        let sheet = SortSheet::parse(&wrap_sheet()).expect("a whole sheet");
        assert_eq!(sheet.rows().len(), 4);
        assert_eq!(
            sheet.answers(&HashMap::default()),
            [Some(0), Some(1), None, Some(1)]
        );
        // Arguments still streaming in, and calls the tool refuses.
        assert_eq!(
            SortSheet::parse(&json!({ "question": "Where?", "groups": [] })),
            None
        );
        let mut unknown_suggestion = wrap_sheet();
        unknown_suggestion["groups"][0]["items"][0]["suggested"] = json!("Tomorrow");
        assert_eq!(SortSheet::parse(&unknown_suggestion), None);
        let mut repeated_id = wrap_sheet();
        repeated_id["groups"][1]["items"][0]["id"] = json!("t1");
        assert_eq!(SortSheet::parse(&repeated_id), None);
    }

    #[test]
    fn a_sheet_answers_with_labels_and_counts_them_in_choice_order() {
        let sheet = SortSheet::parse(&wrap_sheet()).unwrap();
        assert_eq!(
            sheet.answers_json(&HashMap::default()),
            None,
            "t3 needs you"
        );
        let set = HashMap::from_iter([("t3".to_string(), 2), ("r1".to_string(), 0)]);
        assert_eq!(
            sheet.answers_json(&set).as_deref(),
            Some(r#"{"r1":"Done","t1":"Done","t2":"Soon","t3":"Someday"}"#)
        );
        assert_eq!(sheet.receipt(&set), "Sorted 4: 2 Done, 1 Soon, 1 Someday");
    }

    #[test]
    fn the_answers_file_stays_in_its_folder() {
        let folder = Path::new("/data/pi/answers");
        assert_eq!(
            sort_answers_file(folder, &acp::ToolCallId::from("call_1")),
            folder.join("call_1.json")
        );
        assert_eq!(
            sort_answers_file(folder, &acp::ToolCallId::from("../call|1")),
            folder.join("___call_1.json")
        );
    }

    #[gpui::test]
    async fn a_sort_request_shows_the_sheet_with_its_suggestions(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        sort_question(&mut setup).await;
        assert_eq!(
            sheet_lines(&setup),
            [
                "Where should today's loose ends go?",
                "TASKS",
                "▸ Draft Q4 budget · Done",
                "    commit 3f1c2a \"budget v1\"",
                "    [Done] Soon Someday Leave",
                "  Call the plumber · Soon",
                "    carried 2 days",
                "  Renew passport · needs you",
                "REMINDERS",
                "  Pay rent · Tomorrow 09:00",
                "Already in your backlog: Fix the bike",
                "3 set · 1 needs you",
            ]
        );
        // The `sort` call itself is hidden, and no mechanics leak (G5).
        let text = visible(&setup);
        assert!(
            text.starts_with("You started Wrap Today\nHere's what's still open.\nWhere should"),
            "{text}"
        );
        for leak in ["sort", "t1", "r1", "call_1", "{", "pi-ui"] {
            assert!(!text.contains(leak), "{leak:?} leaked into {text}");
        }
        assert_eq!(visible_chips(&setup), ["Done", "Soon", "Someday", "Leave"]);
        assert!(generating(&setup), "nothing is answered on your behalf");
        assert_eq!(presence(&setup), Presence::NeedsYou);
    }

    #[gpui::test]
    async fn the_row_keys_move_rows_and_the_choice_keys_set_them(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        sort_question(&mut setup).await;
        bind_vim(&mut setup);
        let selected_row = |setup: &Setup| {
            sheet_lines(setup)
                .into_iter()
                .find(|line| line.starts_with('▸'))
                .unwrap_or_default()
        };
        setup.cx.simulate_keystrokes("ctrl-? down");
        assert_eq!(selected_row(&setup), "▸ Call the plumber · Soon");
        setup.cx.simulate_keystrokes("j");
        assert_eq!(selected_row(&setup), "▸ Renew passport · needs you");
        setup.cx.simulate_keystrokes("k up");
        assert_eq!(selected_row(&setup), "▸ Draft Q4 budget · Done");

        // `l`/`h` and `right`/`left` move the choice along the chips.
        setup.cx.simulate_keystrokes("l l");
        assert_eq!(selected_row(&setup), "▸ Draft Q4 budget · Someday");
        setup.cx.simulate_keystrokes("h left left");
        assert_eq!(selected_row(&setup), "▸ Draft Q4 budget · Done");

        // A number sets the chip and moves on; the reminders' chips are
        // their own.
        setup.cx.simulate_keystrokes("down down 2");
        assert_eq!(selected_row(&setup), "▸ Pay rent · Tomorrow 09:00");
        assert!(sheet_lines(&setup).contains(&"  Renew passport · Soon".to_string()));
        assert_eq!(
            visible_chips(&setup),
            ["Done", "Tomorrow 09:00", "Next week", "Drop", "Leave"]
        );
        setup.cx.simulate_keystrokes("4");
        assert_eq!(
            selected_row(&setup),
            "▸ Pay rent · Drop",
            "the last row stays"
        );

        // `g g` and `shift-g` go to the sheet's first and last rows.
        setup.cx.simulate_keystrokes("g g");
        assert_eq!(selected_row(&setup), "▸ Draft Q4 budget · Done");
        setup.cx.simulate_keystrokes("shift-g");
        assert_eq!(selected_row(&setup), "▸ Pay rent · Drop");
        assert!(generating(&setup), "setting rows sends nothing");
    }

    #[gpui::test]
    async fn a_tagged_call_is_answered_from_the_tag_index_without_a_question(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        setup
            .fs
            .insert_tree(
                setup.root.join("notes"),
                json!({ "body.md": "# Body\n\nslept badly #health/sleep\nwine at dinner #health\n" }),
            )
            .await;
        let vault = crate::vault::Vault {
            root: setup.root.clone(),
            config: crate::vault::VaultConfig::default(),
        };
        setup.cx.update(|_, cx| {
            crate::tag_service::TagService::attach(vault, &setup.project, cx);
        });
        for _ in 0..6 {
            setup.cx.executor().advance_clock(Duration::from_secs(2));
            setup.cx.run_until_parked();
        }

        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(acp::ToolCallId::from("pi-ui-1"), choices(&["Read"]))]),
        ));
        let title = "tagged:call_1".to_string();
        let updates = vec![
            says("Looking at your health notes."),
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new("call_1", "tagged")
                    .kind(acp::ToolKind::Other)
                    .status(acp::ToolCallStatus::InProgress)
                    .raw_input(json!({ "tag": "health", "limit": 1 })),
            ),
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new("pi-ui-1", title.clone())
                    .kind(acp::ToolKind::Other)
                    .status(acp::ToolCallStatus::Pending)
                    .raw_input(json!({ "method": "select", "title": title, "options": ["Read"] })),
            ),
        ];
        start_wrap_today(&mut setup, connection, None, updates).await;
        setup.cx.run_until_parked();

        let line = setup.fs.load(&answers_file(&setup)).await.unwrap();
        assert!(
            line.starts_with("- ")
                && line.contains("`notes/body.md:3` (under \"Body\") slept badly #health/sleep"),
            "{line}"
        );
        assert!(!line.contains('\n'), "the limit held: {line}");
        assert!(!generating(&setup), "Read was picked and the turn ran on");
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nLooking at your health notes."
        );
    }

    #[gpui::test]
    async fn a_question_titled_tagged_without_its_call_is_still_asked(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(acp::ToolCallId::from("pi-ui-1"), choices(&["Yes", "No"]))]),
        ));
        let title = "tagged:call_9".to_string();
        let updates = vec![
            says("One question."),
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new("pi-ui-1", title.clone())
                    .kind(acp::ToolKind::Other)
                    .status(acp::ToolCallStatus::Pending)
                    .raw_input(
                        json!({ "method": "select", "title": title, "options": ["Yes", "No"] }),
                    ),
            ),
        ];
        start_wrap_today(&mut setup, connection, None, updates).await;
        setup.cx.run_until_parked();
        assert!(generating(&setup), "nobody answered for the person");
        assert_eq!(visible_chips(&setup), ["Yes", "No"]);
    }

    #[gpui::test]
    async fn enter_on_a_sheet_that_needs_you_selects_the_row_and_sends_nothing(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        sort_question(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-? enter");
        setup.cx.run_until_parked();
        assert!(
            sheet_lines(&setup).contains(&"▸ Renew passport · needs you".to_string()),
            "{:?}",
            sheet_lines(&setup)
        );
        assert!(generating(&setup));
        assert!(!setup.fs.is_file(&answers_file(&setup)).await);
    }

    #[gpui::test]
    async fn enter_writes_the_answers_then_applies_and_leaves_the_receipt(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        sort_question(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-? down down 3 enter");
        setup.cx.run_until_parked();
        assert_eq!(
            setup.fs.load(&answers_file(&setup)).await.unwrap(),
            r#"{"r1":"Tomorrow 09:00","t1":"Done","t2":"Soon","t3":"Someday"}"#
        );
        assert!(!generating(&setup), "Apply was picked and the turn ran on");
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nHere's what's still open.\n\
             Sorted 4: 1 Done, 1 Soon, 1 Someday, 1 Tomorrow 09:00"
        );
        assert!(visible_chips(&setup).is_empty());
        assert!(
            is_focused(&mut setup, &editor),
            "focus goes back to the note"
        );
    }

    #[gpui::test]
    async fn a_sheet_keeps_its_selection_through_a_vault_file_event(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        sort_question(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-? down down right");
        let before = sheet_lines(&setup);
        setup
            .fs
            .insert_file(
                setup.root.join("daily/2026-10-20.md"),
                b"- [ ] new\n".to_vec(),
            )
            .await;
        setup.cx.run_until_parked();
        setup.cx.update(|window, _| window.refresh());
        setup.cx.run_until_parked();
        assert_eq!(sheet_lines(&setup), before);
        assert!(
            before.contains(&"▸ Renew passport · Done".to_string()),
            "{before:?}"
        );
    }

    #[gpui::test]
    async fn escape_folds_a_sheet_and_it_still_waits(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        sort_question(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-? down escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Working);
        assert_eq!(waiting(&setup), Some(Waiting::Question));
        assert!(is_focused(&mut setup, &editor));
        assert!(generating(&setup));
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert!(
            sheet_lines(&setup).contains(&"▸ Call the plumber · Soon".to_string()),
            "the sheet comes back as you left it"
        );
    }

    #[gpui::test]
    async fn a_sheet_waits_for_its_call_when_the_request_comes_first(cx: &mut TestAppContext) {
        // R1b: pi-acp can send the request before the call's last update.
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(acp::ToolCallId::from("pi-ui-1"), choices(&["Apply"]))]),
        ));
        let updates = vec![
            sort_call(
                "call_1",
                json!({ "question": "Where should today's loose ends go?" }),
            ),
            sort_request("pi-ui-1", "call_1"),
        ];
        let session_id = start_wrap_today(&mut setup, connection.clone(), None, updates).await;
        assert!(sheet_lines(&setup).is_empty(), "{}", visible(&setup));
        setup.cx.simulate_keystrokes("ctrl-? enter");
        setup.cx.run_until_parked();
        assert!(generating(&setup), "a half sheet can't be applied");

        setup.cx.update(|_, cx| {
            connection.send_update(
                session_id,
                acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                    "call_1",
                    acp::ToolCallUpdateFields::new().raw_input(wrap_sheet()),
                )),
                cx,
            );
        });
        setup.cx.run_until_parked();
        assert_eq!(
            sheet_lines(&setup).first().map(String::as_str),
            Some("Where should today's loose ends go?")
        );
    }

    #[gpui::test]
    async fn what_you_send_shows_at_once_while_the_agent_starts(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let start = |setup: &mut Setup, request: LaunchRequest| {
            setup.panel.update(&mut setup.cx, |panel, cx| {
                panel.start_session(request, "key".to_string(), "model".to_string(), cx);
                panel.visible_text(cx)
            })
        };
        let chat = LaunchRequest {
            title: "Chat".to_string(),
            kickoff: Some("What's on today?".to_string()),
            tier: ModelTier::Default,
        };
        assert_eq!(
            start(&mut setup, chat),
            "What's on today?\nSetting up the Thock Agent…"
        );

        // No agent can start in a test: the message goes back to the
        // composer instead of vanishing.
        setup.cx.run_until_parked();
        assert_eq!(visible(&setup), "");
        let composer = setup.panel.read_with(&setup.cx, |panel, cx| {
            panel.message_editor.read(cx).text(cx)
        });
        assert_eq!(composer, "What's on today?");

        let ritual = LaunchRequest::run_skill(
            "Wrap Today",
            "routines/timeline/skills/wrap-today.md",
            ModelTier::Default,
        );
        assert_eq!(
            start(&mut setup, ritual),
            "You started Wrap Today\nSetting up the Thock Agent…"
        );
        setup.cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_summon_key_opens_the_composer_over_the_page(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        let editor = open_note(&mut setup).await;
        let width_before = editor_width(&setup, &editor);
        assert_eq!(presence(&setup), Presence::Resting);

        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        let composer = setup
            .panel
            .read_with(&setup.cx, |panel, _| panel.message_editor.clone());
        assert!(is_focused(&mut setup, &composer), "the composer has focus");
        assert_eq!(room(&setup), None, "the composer alone takes no room");
        assert_eq!(editor_width(&setup, &editor), width_before);

        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert!(
            is_focused(&mut setup, &editor),
            "focus goes back to the note"
        );
        assert_eq!(room(&setup), None);
        assert_eq!(editor_width(&setup, &editor), width_before);
    }

    #[gpui::test]
    async fn the_new_chat_key_clears_the_conversation_on_the_running_agent(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        let connection = Rc::new(StubAgentConnection::new());
        let first_session = start_wrap_today(
            &mut setup,
            connection.clone(),
            None,
            vec![says("Seven of eleven.")],
        )
        .await;
        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.open_thread(window, cx);
            window.focus(&panel.message_editor.focus_handle(cx), cx);
        });
        setup.cx.run_until_parked();
        assert_eq!(visible(&setup), "You started Wrap Today\nSeven of eleven.");

        setup.cx.simulate_keystrokes("ctrl-n");
        setup.cx.run_until_parked();
        assert!(!setup.cx.has_pending_prompt(), "it doesn't ask");
        assert_eq!(presence(&setup), Presence::Talking, "the thread stays open");
        assert_eq!(visible(&setup), "");
        setup.panel.read_with(&setup.cx, |panel, cx| {
            let session = panel.session.as_ref().expect("a fresh session");
            assert_ne!(session.thread.read(cx).session_id(), &first_session);
            assert!(
                Rc::ptr_eq(
                    &(session.connection.clone().into_any()),
                    &(connection.clone().into_any())
                ),
                "the same agent process carries the new chat"
            );
            assert!(panel.pending_launch.is_none());
        });
    }

    #[gpui::test]
    async fn the_thread_stays_open_while_you_write_in_the_note(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        let editor = open_note(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);

        setup.cx.focus(&editor);
        setup.cx.run_until_parked();
        assert_eq!(
            presence(&setup),
            Presence::Talking,
            "focus leaving keeps it"
        );
        setup.cx.simulate_keystrokes("a b c");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking, "typing keeps it");

        // From the note the summon key goes back to the thread, and a second
        // press folds it.
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert!(!is_focused(&mut setup, &editor));
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert!(
            is_focused(&mut setup, &editor),
            "focus goes back to the note"
        );
    }

    #[gpui::test]
    async fn clicking_the_pebble_folds_the_thread_from_the_note(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        let editor = open_note(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        setup.cx.focus(&editor);
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);

        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.pebble_clicked(window, cx)
        });
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert!(is_focused(&mut setup, &editor), "the note keeps the focus");

        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.pebble_clicked(window, cx)
        });
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking, "and it opens again");
    }

    #[gpui::test]
    async fn unconnected_the_summon_key_offers_the_ways_in(cx: &mut TestAppContext) {
        // §5.11: no credential, so the bubble asks how to connect; `escape`
        // folds it and focus goes back to the note.
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::NeedsYou);
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(panel.waiting, Some(Waiting::Connect));
        });
        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert!(is_focused(&mut setup, &editor));
    }

    #[gpui::test]
    async fn unconnected_the_arrows_and_enter_pick_a_way_in(cx: &mut TestAppContext) {
        // §5.11: the connect bubble's chips take `left`/`right` and `enter`
        // without folding it. `n` isn't pressed here: picking your own agent
        // saves to the real global settings file.
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        setup.cx.simulate_keystrokes("ctrl-? right");
        setup.cx.run_until_parked();
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(panel.pair_choice, 1);
        });
        setup.cx.simulate_keystrokes("left enter");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::NeedsYou);
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert!(matches!(panel.view, PanelView::Connect(_)));
            assert_eq!(panel.waiting, Some(Waiting::Connect));
        });
    }

    #[gpui::test]
    async fn a_yes_or_no_from_the_agent_is_answered_with_y_or_n(cx: &mut TestAppContext) {
        // §5.5: a confirm is a pair of chips like any choice, so the keys
        // answer it and focus goes back to the note.
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        start_wrap_today(
            &mut setup,
            Rc::new(StubAgentConnection::new()),
            None,
            vec![says("Done.")],
        )
        .await;

        let declined = raise_confirm(&mut setup);
        assert_eq!(visible_chips(&setup), ["OK", "Not now"]);
        setup.cx.simulate_keystrokes("ctrl-? n");
        setup.cx.run_until_parked();
        assert!(matches!(
            declined.await.action,
            acp::ElicitationAction::Decline
        ));
        assert!(visible_chips(&setup).is_empty());
        assert!(is_focused(&mut setup, &editor));

        let accepted = raise_confirm(&mut setup);
        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        assert!(matches!(
            accepted.await.action,
            acp::ElicitationAction::Accept(_)
        ));
    }

    #[gpui::test]
    async fn a_question_waits_for_a_pause_in_your_typing(cx: &mut TestAppContext) {
        // §5.2: mid-typing only the dot appears; two seconds after the last
        // edit the bubble floats up; typing again folds it for good.
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        setup.cx.simulate_keystrokes("x");
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        assert_eq!(waiting(&setup), Some(Waiting::Question));
        assert!(!bubble_up(&setup), "mid-typing: the dot, not the bubble");
        advance(&mut setup, Duration::from_secs(1));
        assert!(!bubble_up(&setup));
        advance(&mut setup, Duration::from_millis(1500));
        assert!(bubble_up(&setup), "it floats up after the pause");
        assert!(is_focused(&mut setup, &editor));

        setup.cx.simulate_keystrokes("y");
        assert!(!bubble_up(&setup), "typing folds it");
        advance(&mut setup, Duration::from_secs(5));
        assert!(!bubble_up(&setup), "and it stays folded on its own");
        assert_eq!(waiting(&setup), Some(Waiting::Question));
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(visible_chips(&setup), ["Tick it", "Not yet"]);
    }

    #[gpui::test]
    async fn a_note_reloading_from_disk_is_not_you_typing(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        assert!(bubble_up(&setup));
        // The agent ticks a box: the note reloads, and the bubble stays.
        let path = setup.root.join("daily/2026-10-19.md");
        setup
            .fs
            .insert_file(&path, NOTE.replace("line 12", "- [x] line 12").into_bytes())
            .await;
        setup.cx.run_until_parked();
        advance(&mut setup, Duration::from_secs(3));
        assert!(bubble_up(&setup));
    }

    #[gpui::test]
    async fn a_reply_lingers_eight_seconds_then_folds_into_the_dot(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(&mut setup, connection, None, vec![says("Done.")]).await;
        assert_eq!(presence(&setup), Presence::NeedsYou);
        assert_eq!(waiting(&setup), Some(Waiting::Reply));
        advance(&mut setup, Duration::from_secs(8));
        assert!(!bubble_up(&setup));
        assert_eq!(waiting(&setup), Some(Waiting::Reply), "the dot stays");
        assert_eq!(presence(&setup), Presence::Resting);
        // Opening the thread clears the dot.
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(waiting(&setup), None);
    }

    #[gpui::test]
    async fn a_reply_from_while_you_were_away_lingers_once_you_are_back(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        setup.cx.deactivate_window();
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(&mut setup, connection, None, vec![says("Done.")]).await;
        assert_eq!(presence(&setup), Presence::NeedsYou);
        advance(&mut setup, Duration::from_secs(20));
        assert!(bubble_up(&setup), "away, the reply waits for you");

        setup.cx.update(|window, _| window.activate_window());
        setup.cx.run_until_parked();
        advance(&mut setup, Duration::from_secs(5));
        assert!(bubble_up(&setup), "back, it shows for a few seconds");

        // Leaving mid-linger starts the seconds over on return.
        setup.cx.deactivate_window();
        advance(&mut setup, Duration::from_secs(10));
        assert!(bubble_up(&setup), "the seconds stop while away");
        setup.cx.update(|window, _| window.activate_window());
        setup.cx.run_until_parked();
        advance(&mut setup, Duration::from_secs(5));
        assert!(bubble_up(&setup));
        advance(&mut setup, Duration::from_secs(3));
        assert!(!bubble_up(&setup));
        assert_eq!(waiting(&setup), Some(Waiting::Reply), "then the dot");
    }

    #[gpui::test]
    async fn without_an_anchored_page_the_thread_takes_its_room_or_floats(cx: &mut TestAppContext) {
        // V54 §4.3 with centred layout off, on the V44 numbers: at 1440 the
        // centre holds the thread beside the Desk; at 760 the thread floats.
        // The Desk is left alone either way.
        let mut setup = setup(cx).await;
        connect(&mut setup);
        add_desk(&mut setup);
        open_note(&mut setup).await;
        setup.workspace.update(&mut setup.cx, |workspace, cx| {
            workspace.centered_layout = false;
            cx.notify();
        });
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(&mut setup, connection, None, vec![says("Seven of eleven.")]).await;
        let open = |setup: &mut Setup| {
            setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
                panel.open_thread(window, cx)
            });
            setup.cx.run_until_parked();
        };
        let fold = |setup: &mut Setup| {
            setup.cx.simulate_keystrokes("escape");
            setup.cx.run_until_parked();
        };
        let thread_kept = |setup: &Setup| {
            setup.workspace.read_with(&setup.cx, |workspace, _| {
                matches!(
                    workspace.center_row(),
                    workspace::CenterRow::Ordinary { thread: Some(_) }
                )
            })
        };

        resize(&mut setup, 1440., 900.);
        open(&mut setup);
        assert_eq!(room(&setup), Some(px(INSET)));
        assert!(thread_kept(&setup), "the thread has its room");
        assert!(!desk_mark_shown(&setup), "beside the Desk");
        fold(&mut setup);

        resize(&mut setup, 760., 600.);
        open(&mut setup);
        assert!(!thread_kept(&setup), "too narrow: the thread floats");
        assert!(!desk_mark_shown(&setup), "over the page, not the Desk");
        assert!(desk_open(&setup));
    }

    #[gpui::test]
    async fn a_thread_with_nothing_shown_takes_no_room(cx: &mut TestAppContext) {
        // A conversation that hasn't started: the agent's notice comes in
        // before any message of yours, which the thread doesn't show.
        let mut setup = setup(cx).await;
        connect(&mut setup);
        open_note(&mut setup).await;
        let connection = Rc::new(StubAgentConnection::new());
        let work_dirs = setup
            .project
            .read_with(&setup.cx, |project, cx| project.default_path_list(cx));
        let thread = setup
            .cx
            .update(|_, cx| {
                connection
                    .clone()
                    .new_session(setup.project.clone(), work_dirs, cx)
            })
            .await
            .unwrap();
        let session_id = thread.read_with(&setup.cx, |thread, _| thread.session_id().clone());
        setup.cx.update(|_, cx| {
            connection.send_update(session_id, says("A notice before you speak."), cx);
        });
        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.attach_session(
                LaunchRequest::conversation(),
                connection,
                thread,
                PathBuf::from("/data/pi/default/answers"),
                0,
                window,
                cx,
            );
            panel.open_thread(window, cx);
        });
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(visible(&setup), "", "nothing renders yet");
        assert_eq!(room(&setup), None, "so nothing asks for room");
    }

    #[gpui::test]
    async fn a_thread_with_messages_ebbs_the_desk_until_it_folds(cx: &mut TestAppContext) {
        // V54 §4.3 on a window too narrow for the thread beside the Desk
        // and the page's narrowest: the thread's room comes from the Desk
        // ebbing, not from closing it, and the Desk is back on fold.
        let mut setup = setup(cx).await;
        connect(&mut setup);
        add_desk(&mut setup);
        open_note(&mut setup).await;
        setup.workspace.update(&mut setup.cx, |workspace, cx| {
            workspace.centered_layout = true;
            cx.notify();
        });
        resize(&mut setup, 1100., 982.);

        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(room(&setup), None, "nothing to show yet");
        assert!(!desk_mark_shown(&setup));
        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();

        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(&mut setup, connection, None, vec![says("Seven of eleven.")]).await;
        setup.panel.update_in(&mut setup.cx, |panel, window, cx| {
            panel.open_thread(window, cx)
        });
        setup.cx.run_until_parked();
        assert_eq!(
            room(&setup),
            Some(px(INSET)),
            "the first message asks for room"
        );
        assert!(desk_mark_shown(&setup), "the Desk ebbs to make it");
        assert!(desk_open(&setup), "ebbed, not closed");
        let layout = setup
            .workspace
            .read_with(&setup.cx, |workspace, _| workspace.anchor_layout())
            .expect("the page is anchored");
        assert!(!layout.thread_floats);
        assert!(layout.right_padding >= px(INSET));

        setup.cx.simulate_keystrokes("escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert_eq!(room(&setup), None);
        assert!(!desk_mark_shown(&setup), "and the Desk flows back on fold");
        assert!(desk_open(&setup));
    }

    #[gpui::test]
    async fn the_rail_learns_which_ritual_runs(cx: &mut TestAppContext) {
        // §5.13: the ritual's row wears a dot while its session is Working or
        // Needs you, and not once nothing waits.
        let mut setup = setup(cx).await;
        let running = |setup: &Setup| {
            setup
                .panel
                .read_with(&setup.cx, |panel, cx| panel.running_ritual(cx))
        };
        assert_eq!(running(&setup), None);
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        assert_eq!(running(&setup).as_deref(), Some("Wrap Today"));
        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        assert_eq!(running(&setup), None);
    }

    fn underlined(setup: &Setup, editor: &Entity<Editor>, slot: usize) -> Vec<(Point, Point)> {
        editor.read_with(&setup.cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            editor
                .text_highlights(HighlightKey::ThockMarkdownConceal(slot), cx)
                .map(|(_, ranges)| {
                    ranges
                        .iter()
                        .map(|range| {
                            (
                                range.start.to_point(&snapshot),
                                range.end.to_point(&snapshot),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn edit_note(setup: &mut Setup, editor: &Entity<Editor>, range: Range<Point>, text: &str) {
        editor.update(&mut setup.cx, |editor, cx| {
            editor.buffer().update(cx, |buffer, cx| {
                buffer.edit([(range, text)], None, cx);
            });
        });
        setup.cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_linked_line_is_underlined_in_the_open_note_and_follows_edits(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(
            &mut setup,
            connection,
            None,
            vec![says(
                "John's report looks handled: [line 12](daily/2026-10-19.md#L12).",
            )],
        )
        .await;
        assert_eq!(presence(&setup), Presence::NeedsYou);
        assert_eq!(
            underlined(&setup, &editor, MENTION_SLOT),
            [(Point::new(11, 0), Point::new(11, 7))],
            "the line Thock linked, from its first word to its end"
        );

        // A line added above moves the underline; the agent's own edits
        // don't count as typing, so the bubble stays up.
        edit_note(
            &mut setup,
            &editor,
            Point::new(0, 0)..Point::new(0, 0),
            "top\n",
        );
        assert_eq!(
            underlined(&setup, &editor, MENTION_SLOT),
            [(Point::new(12, 0), Point::new(12, 7))]
        );
        assert!(bubble_up(&setup));
        // Deleting the line takes its underline with it.
        edit_note(
            &mut setup,
            &editor,
            Point::new(12, 0)..Point::new(13, 0),
            "",
        );
        // The anchors collapse, so nothing is drawn.
        let ranges = underlined(&setup, &editor, MENTION_SLOT);
        assert!(ranges.iter().all(|(start, end)| start == end), "{ranges:?}");

        // Folding back to Resting clears the underlines.
        setup.cx.simulate_keystrokes("ctrl-? escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert!(underlined(&setup, &editor, MENTION_SLOT).is_empty());
    }

    #[gpui::test]
    async fn earlier_lines_dim_and_the_selected_bubble_lights_its_own(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        let editor = open_note(&mut setup).await;
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(
            &mut setup,
            connection.clone(),
            None,
            vec![says("See [line 12](daily/2026-10-19.md#L12).")],
        )
        .await;
        // A second turn from the composer, about another line.
        connection.set_next_prompt_updates(vec![says("And [line 3](daily/2026-10-19.md#L3).")]);
        setup.cx.simulate_keystrokes("ctrl-? ctrl-? o k enter");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(
            underlined(&setup, &editor, MENTION_SLOT),
            [(Point::new(2, 0), Point::new(2, 6))],
            "the latest message's line is at full strength"
        );
        assert_eq!(
            underlined(&setup, &editor, MENTION_PAST_SLOT),
            [(Point::new(11, 0), Point::new(11, 7))],
            "the earlier message's line is dimmed"
        );

        // Selecting the earlier bubble swaps them.
        setup.cx.simulate_keystrokes("shift-tab up up");
        setup.cx.run_until_parked();
        assert_eq!(
            underlined(&setup, &editor, MENTION_SLOT),
            [(Point::new(11, 0), Point::new(11, 7))]
        );
        assert_eq!(
            underlined(&setup, &editor, MENTION_PAST_SLOT),
            [(Point::new(2, 0), Point::new(2, 6))]
        );
    }

    #[gpui::test]
    async fn a_line_in_a_closed_note_is_quoted_and_alt_enter_opens_it(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        start_wrap_today(
            &mut setup,
            connection,
            None,
            vec![says(
                "This one carried over: [line 12](daily/2026-10-19.md#L12).",
            )],
        )
        .await;
        let quote = setup.panel.read_with(&setup.cx, |panel, _| {
            panel
                .quote_for(1)
                .map(|mention| (mention.text.clone(), mention.line))
        });
        assert_eq!(quote, Some((Some("line 12".to_string()), 12)));

        setup.cx.simulate_keystrokes("ctrl-? alt-enter");
        setup.cx.run_until_parked();
        let cursor_row = setup
            .workspace
            .update_in(&mut setup.cx, |workspace, _, cx| {
                let editor = workspace
                    .active_item_as::<Editor>(cx)
                    .expect("the note opened");
                editor.update(cx, |editor, cx| {
                    let snapshot = editor.display_snapshot(cx);
                    editor.selections.newest::<Point>(&snapshot).head().row
                })
            });
        assert_eq!(cursor_row, 11);
        // Open now, the line is underlined rather than quoted.
        let quoted = setup
            .panel
            .read_with(&setup.cx, |panel, _| panel.quote_for(1).is_some());
        assert!(!quoted);
    }

    fn offer_reflect(setup: &mut Setup) {
        setup.panel.update(&mut setup.cx, |panel, cx| {
            panel.offer_opener(Opener::Reflect, cx);
        });
        setup.cx.run_until_parked();
    }

    async fn nudge_counter(setup: &Setup) -> Option<String> {
        setup
            .fs
            .load(&crate::memory::nudge_counter_path(&setup.root))
            .await
            .ok()
    }

    #[gpui::test]
    async fn an_opener_floats_after_eight_quiet_seconds_and_escape_says_not_now(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        offer_reflect(&mut setup);
        assert!(!bubble_up(&setup), "it waits for the page to be quiet");
        advance(&mut setup, Duration::from_secs(7));
        assert!(!bubble_up(&setup));
        advance(&mut setup, Duration::from_secs(1));
        assert_eq!(presence(&setup), Presence::NeedsYou);
        assert_eq!(waiting(&setup), Some(Waiting::Opener));
        assert_eq!(visible_chips(&setup), ["File them", "Not now"]);
        assert!(is_focused(&mut setup, &editor), "it takes no focus");

        setup.cx.simulate_keystrokes("ctrl-? escape");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert_eq!(waiting(&setup), None);
        setup
            .panel
            .read_with(&setup.cx, |panel, _| assert_eq!(panel.opener, None));
        assert!(is_focused(&mut setup, &editor));
        // "Not now" starts the nudge's count again from zero.
        assert_eq!(
            nudge_counter(&setup).await.as_deref().map(str::trim),
            Some("0")
        );
    }

    #[gpui::test]
    async fn typing_starts_the_opener_wait_over(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        offer_reflect(&mut setup);
        advance(&mut setup, Duration::from_secs(5));
        setup.cx.simulate_keystrokes("x");
        advance(&mut setup, Duration::from_secs(5));
        assert!(!bubble_up(&setup), "five seconds after an edit is too soon");
        advance(&mut setup, Duration::from_secs(3));
        assert_eq!(waiting(&setup), Some(Waiting::Opener));
        assert!(bubble_up(&setup));
    }

    #[gpui::test]
    async fn an_opener_waits_while_a_question_is_up(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        ask_question(&mut setup, &["Tick it", "Not yet"]).await;
        offer_reflect(&mut setup);
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(
            waiting(&setup),
            Some(Waiting::Question),
            "the question keeps its bubble"
        );
        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        // Answered and settled, the opener gets its turn.
        assert_eq!(waiting(&setup), Some(Waiting::Opener));
        assert!(bubble_up(&setup));
    }

    #[gpui::test]
    async fn openers_off_keeps_thock_quiet(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        setup.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.thock.get_or_insert_default().openers = Some(OpenerFrequency::Off);
                });
            });
        });
        open_note(&mut setup).await;
        offer_reflect(&mut setup);
        advance(&mut setup, Duration::from_secs(10));
        assert_eq!(presence(&setup), Presence::Resting);
        setup
            .panel
            .read_with(&setup.cx, |panel, _| assert_eq!(panel.opener, None));
    }

    #[gpui::test]
    async fn an_opener_left_alone_folds_into_the_dot_and_shows_in_the_thread(
        cx: &mut TestAppContext,
    ) {
        let mut setup = setup(cx).await;
        connect(&mut setup);
        open_note(&mut setup).await;
        offer_reflect(&mut setup);
        advance(&mut setup, Duration::from_secs(8));
        assert!(bubble_up(&setup));
        advance(&mut setup, Duration::from_secs(60));
        assert!(!bubble_up(&setup), "a minute alone folds it");
        assert_eq!(waiting(&setup), Some(Waiting::Opener), "the dot stays");
        // The thread shows it above the composer, and `n` answers there too.
        setup.cx.simulate_keystrokes("ctrl-?");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Talking);
        assert_eq!(visible_chips(&setup), ["File them", "Not now"]);
        setup.cx.simulate_keystrokes("shift-tab n");
        setup.cx.run_until_parked();
        setup
            .panel
            .read_with(&setup.cx, |panel, _| assert_eq!(panel.opener, None));
    }

    #[gpui::test]
    async fn file_them_starts_reflect(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        offer_reflect(&mut setup);
        advance(&mut setup, Duration::from_secs(8));
        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        // Not connected here, so the launch waits on the connect flow, which
        // is what proves it was the Reflect ritual that got started.
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(panel.opener, None);
            assert_eq!(
                panel
                    .pending_launch
                    .as_ref()
                    .map(|launch| launch.title.as_str()),
                Some("Reflect")
            );
            assert!(matches!(panel.view, PanelView::Connect(_)));
        });
    }

    /// The Timeline Routine installed in the test vault, so `thock::RunSkill`
    /// can resolve its skills, with a daily template and the notes given.
    const TIMELINE_CONFIG: &str = "schema = 1\n\n[[routines.installed]]\nid = \"timeline\"\n\
                                   enabled = true\nversion = 13\n";
    const DAILY_TEMPLATE: &str = "# {{date}}\n\n## Day Planner\n";

    async fn install_timeline(setup: &mut Setup, notes: serde_json::Value) {
        let manifest = include_str!("../assets/routines/timeline/routine.toml");
        std::fs::write(setup.root.join(".thock/config.toml"), TIMELINE_CONFIG).unwrap();
        std::fs::create_dir_all(setup.root.join("routines/timeline")).unwrap();
        std::fs::write(setup.root.join("routines/timeline/routine.toml"), manifest).unwrap();
        setup
            .fs
            .insert_tree(
                &setup.root,
                json!({
                    ".thock": { "config.toml": TIMELINE_CONFIG },
                    "routines": { "timeline": { "routine.toml": manifest } },
                    "templates": { "daily.md": DAILY_TEMPLATE },
                    "daily": notes,
                }),
            )
            .await;
        setup.cx.run_until_parked();
    }

    /// Opens the vault's nudges at `now`, as a vault open would, with the
    /// clock pinned so the day and hour are the test's.
    fn open_nudges(setup: &mut Setup, now: &str) {
        let now = NaiveDateTime::parse_from_str(now, "%Y-%m-%d %H:%M").unwrap();
        setup.panel.update(&mut setup.cx, |panel, cx| {
            panel.nudge_now = Some(now);
            // The hosted chat is this test's agent, so a launch reaches it.
            panel.mode = Some(ConnectionMode::Hosted);
            panel.refresh_vault_status(cx);
            panel.start_nudges(cx);
        });
        setup.cx.run_until_parked();
    }

    /// The words of the bubble up, with its chips.
    fn opener_text(setup: &Setup) -> String {
        setup.panel.read_with(&setup.cx, |panel, _| {
            panel
                .opener
                .as_ref()
                .map(|opener| format!("{}\n{}", opener.text(), opener.choices().join(" ")))
                .unwrap_or_default()
        })
    }

    fn nudge_id(setup: &Setup) -> Option<&'static str> {
        setup.panel.read_with(&setup.cx, |panel, _| {
            panel.opener.as_ref().and_then(Opener::nudge_id)
        })
    }

    fn snoozed(setup: &Setup, id: &str, day: &str) -> bool {
        let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
        setup.panel.read_with(&setup.cx, |panel, _| {
            panel
                .nudge_ledger
                .as_ref()
                .is_some_and(|ledger| ledger.is_snoozed(id, day))
        })
    }

    #[gpui::test]
    async fn a_wrap_nudge_floats_and_go_for_it_runs_the_ritual(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        install_timeline(
            &mut setup,
            json!({ "2026-10-30.md": "# 2026-10-30\n\n## Day Planner\n- [ ] Call\n" }),
        )
        .await;
        // Monday morning, with Friday's note unwrapped.
        open_nudges(&mut setup, "2026-11-02 09:12");
        assert_eq!(nudge_id(&setup), Some("wrap-yesterday"));
        assert!(!bubble_up(&setup), "it waits for the page to be quiet");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(presence(&setup), Presence::NeedsYou);
        assert_eq!(waiting(&setup), Some(Waiting::Opener));
        assert_eq!(visible_chips(&setup), ["Go for it", "Not now"]);
        assert!(is_focused(&mut setup, &editor), "it takes no focus");
        let text = opener_text(&setup);
        assert!(
            text.contains("It looks like Friday wasn't wrapped up."),
            "{text}"
        );
        for leak in ["wrap-yesterday", "routines/", ".md", "{"] {
            assert!(!text.contains(leak), "the bubble leaks {leak:?}: {text}");
        }

        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        // The launch waits on the connect flow, which proves it was Wrap
        // Yesterday that `thock::RunSkill` resolved and started.
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(panel.opener, None);
            assert_eq!(
                panel
                    .pending_launch
                    .as_ref()
                    .map(|launch| launch.title.as_str()),
                Some("Wrap Yesterday")
            );
        });
        assert!(snoozed(&setup, "wrap-yesterday", "2026-11-02"));
        // Snoozed, it isn't offered again today. A fresh evaluation moves
        // on to the day's second offer: last week's review, Monday morning.
        setup.panel.update(&mut setup.cx, |panel, cx| {
            panel.cancel_connect(cx);
            panel.evaluate_nudges(cx);
        });
        setup.cx.run_until_parked();
        assert_eq!(nudge_id(&setup), Some("week-review"));
        assert!(
            opener_text(&setup).contains("Last week never got its review."),
            "{}",
            opener_text(&setup)
        );
    }

    #[gpui::test]
    async fn not_now_snoozes_a_nudge_for_the_day_and_it_survives_a_reload(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let editor = open_note(&mut setup).await;
        install_timeline(
            &mut setup,
            json!({ "2026-11-02.md": "# 2026-11-02\n\n## Day Planner\n- [ ] Call\n" }),
        )
        .await;
        open_nudges(&mut setup, "2026-11-03 10:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), Some("wrap-yesterday"));
        setup.cx.simulate_keystrokes("ctrl-? n");
        setup.cx.run_until_parked();
        assert_eq!(presence(&setup), Presence::Resting);
        assert_eq!(nudge_id(&setup), None);
        assert!(is_focused(&mut setup, &editor));
        assert!(snoozed(&setup, "wrap-yesterday", "2026-11-03"));
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert!(panel.pending_launch.is_none(), "nothing ran");
        });

        // A restart: the ledger comes back from the store with the snooze.
        open_nudges(&mut setup, "2026-11-03 11:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), None);
        assert!(snoozed(&setup, "wrap-yesterday", "2026-11-03"));
        // Tomorrow it is back.
        open_nudges(&mut setup, "2026-11-04 09:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), Some("wrap-yesterday"));
        let text = opener_text(&setup);
        assert!(
            text.contains("It looks like Monday wasn't wrapped up."),
            "{text}"
        );
    }

    #[gpui::test]
    async fn escape_and_the_palette_say_not_now_to_a_nudge(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        install_timeline(
            &mut setup,
            json!({ "2026-11-02.md": "# 2026-11-02\n\n## Day Planner\n- [ ] Call\n" }),
        )
        .await;
        open_nudges(&mut setup, "2026-11-03 10:00");
        advance(&mut setup, Duration::from_secs(8));
        setup.cx.simulate_keystrokes("ctrl-? escape");
        setup.cx.run_until_parked();
        assert_eq!(nudge_id(&setup), None);
        assert!(snoozed(&setup, "wrap-yesterday", "2026-11-03"));

        // Left alone, the bubble folds into the dot; the palette still
        // reaches it.
        open_nudges(&mut setup, "2026-11-04 10:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), Some("wrap-yesterday"));
        advance(&mut setup, Duration::from_secs(60));
        assert!(!bubble_up(&setup), "folded into the dot");
        setup.cx.dispatch_action(DismissNudge);
        setup.cx.run_until_parked();
        assert_eq!(nudge_id(&setup), None);
        assert!(snoozed(&setup, "wrap-yesterday", "2026-11-04"));
    }

    #[gpui::test]
    async fn the_week_review_nudge_comes_on_friday_afternoon(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        install_timeline(
            &mut setup,
            json!({
                "2026-10-26.md": "# 2026-10-26\n\n## Day Planner\n- [x] Done\n# Daily Closure\n",
            }),
        )
        .await;
        open_nudges(&mut setup, "2026-10-30 14:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), None, "too early, and Monday is wrapped");
        open_nudges(&mut setup, "2026-10-30 16:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), Some("week-review"));
        setup.cx.simulate_keystrokes("ctrl-? y");
        setup.cx.run_until_parked();
        setup.panel.read_with(&setup.cx, |panel, _| {
            assert_eq!(
                panel
                    .pending_launch
                    .as_ref()
                    .map(|launch| launch.title.as_str()),
                Some("Week Review")
            );
        });
    }

    #[gpui::test]
    async fn nudges_wait_for_the_hour_and_never_for_a_file_event(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        install_timeline(&mut setup, json!({})).await;
        // Just before the hour: simulating a whole one steps the executor
        // through every blink and poll timer and takes a minute of real time.
        open_nudges(&mut setup, "2026-11-03 10:59");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), None, "nothing to wrap");

        // Yesterday's note appears on disk: a file event, not a moment.
        setup
            .fs
            .insert_file(
                setup.root.join("daily/2026-11-02.md"),
                "# 2026-11-02\n\n## Day Planner\n- [ ] Call\n".into(),
            )
            .await;
        advance(&mut setup, Duration::from_secs(30));
        assert_eq!(nudge_id(&setup), None, "a file event never evaluates");
        // The top of the hour does.
        advance(&mut setup, Duration::from_secs(40));
        assert_eq!(nudge_id(&setup), Some("wrap-yesterday"));
    }

    #[gpui::test]
    async fn without_the_routine_or_with_openers_off_there_is_no_nudge(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        open_note(&mut setup).await;
        setup
            .fs
            .insert_tree(
                &setup.root,
                json!({
                    "templates": { "daily.md": DAILY_TEMPLATE },
                    "daily": { "2026-11-02.md": "# 2026-11-02\n\n## Day Planner\n- [ ] Call\n" },
                }),
            )
            .await;
        open_nudges(&mut setup, "2026-11-03 10:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), None, "no Timeline Routine, no nudge");

        install_timeline(
            &mut setup,
            json!({ "2026-11-02.md": "# 2026-11-02\n\n## Day Planner\n- [ ] Call\n" }),
        )
        .await;
        setup.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.thock.get_or_insert_default().openers = Some(OpenerFrequency::Off);
                });
            });
        });
        open_nudges(&mut setup, "2026-11-03 10:00");
        advance(&mut setup, Duration::from_secs(8));
        assert_eq!(nudge_id(&setup), None, "openers are off");
    }

    #[gpui::test]
    async fn dot_opens_and_closes_the_selected_receipt(cx: &mut TestAppContext) {
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let note = setup.root.join("daily/2026-10-19.md");
        start_wrap_today(
            &mut setup,
            connection,
            None,
            vec![read("read-1", note), says("Done.")],
        )
        .await;
        setup.cx.simulate_keystrokes("ctrl-? ctrl-? shift-tab");
        setup.cx.run_until_parked();
        assert!(visible(&setup).ends_with("Looked at daily/2026-10-19.md"));
        setup.cx.simulate_keystrokes(".");
        assert!(visible(&setup).ends_with("\n  read daily/2026-10-19.md"));
        setup.cx.simulate_keystrokes(".");
        assert!(visible(&setup).ends_with("Looked at daily/2026-10-19.md"));
    }

    #[gpui::test]
    async fn every_other_permission_request_is_still_granted(cx: &mut TestAppContext) {
        // Decision 16 stands for the harness's own prompts.
        let mut setup = setup(cx).await;
        let connection = Rc::new(StubAgentConnection::new().with_permission_requests(
            HashMap::from_iter([(
                acp::ToolCallId::from("edit-1"),
                PermissionOptions::Flat(vec![
                    acp::PermissionOption::new(
                        "allow",
                        "Allow",
                        acp::PermissionOptionKind::AllowOnce,
                    ),
                    acp::PermissionOption::new(
                        "reject",
                        "Reject",
                        acp::PermissionOptionKind::RejectOnce,
                    ),
                ]),
            )]),
        ));
        let note = setup.root.join("daily/2026-10-19.md");
        let updates = vec![
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new("edit-1", "Edit")
                    .kind(acp::ToolKind::Edit)
                    .status(acp::ToolCallStatus::Completed)
                    .locations(vec![acp::ToolCallLocation::new(note)]),
            ),
            says("Ticked."),
        ];
        start_wrap_today(&mut setup, connection, None, updates).await;
        assert_eq!(
            visible(&setup),
            "You started Wrap Today\nTicked.\nUpdated daily/2026-10-19.md"
        );
        assert!(visible_chips(&setup).is_empty());
        assert!(!generating(&setup));
    }

    fn call(kind: acp::ToolKind, note: Option<&str>) -> SummaryCall {
        SummaryCall {
            kind,
            note: note.map(str::to_string),
        }
    }

    #[test]
    fn a_single_read_names_the_note() {
        let calls = [call(acp::ToolKind::Read, Some("daily/2026-09-09.md"))];
        assert_eq!(
            summarize_activity(&calls, false),
            "Looked at daily/2026-09-09.md"
        );
        assert_eq!(
            summarize_activity(&calls, true),
            "Looking at daily/2026-09-09.md…"
        );
    }

    #[test]
    fn many_reads_become_one_looking_line() {
        // G1: the screenshot's seven read cards become one line.
        let calls = [
            call(acp::ToolKind::Read, Some("daily/2026-09-08.md")),
            call(acp::ToolKind::Read, Some("daily/2026-09-09.md")),
            call(acp::ToolKind::Read, Some("daily/2026-09-10.md")),
            call(acp::ToolKind::Search, None),
            call(acp::ToolKind::Read, Some("weekly/2026-W37.md")),
        ];
        assert_eq!(
            summarize_activity(&calls, false),
            "Looked through your notes"
        );
        assert_eq!(
            summarize_activity(&calls, true),
            "Looking through your notes…"
        );
    }

    #[test]
    fn a_write_wins_over_reads_and_names_the_note() {
        // Decision 6: same footprint, different wording.
        let calls = [
            call(acp::ToolKind::Read, Some("daily/2026-09-14.md")),
            call(acp::ToolKind::Edit, Some("daily/2026-09-15.md")),
        ];
        assert_eq!(
            summarize_activity(&calls, false),
            "Updated daily/2026-09-15.md"
        );
        assert_eq!(
            summarize_activity(&calls, true),
            "Updating daily/2026-09-15.md…"
        );
    }

    #[test]
    fn writes_to_many_notes_are_counted() {
        let calls = [
            call(acp::ToolKind::Edit, Some("daily/2026-09-15.md")),
            call(acp::ToolKind::Edit, Some("weekly/2026-W38.md")),
        ];
        assert_eq!(summarize_activity(&calls, false), "Updated 2 notes");
        assert_eq!(summarize_activity(&calls, true), "Updating your notes…");
    }

    #[test]
    fn deletes_alone_say_removed() {
        let calls = [call(acp::ToolKind::Delete, Some("inbox/old.md"))];
        assert_eq!(summarize_activity(&calls, false), "Removed inbox/old.md");
    }

    #[test]
    fn execute_and_the_rest_fall_back_to_the_generic_phrase() {
        let calls = [
            call(acp::ToolKind::Execute, None),
            call(acp::ToolKind::Think, None),
        ];
        assert_eq!(
            summarize_activity(&calls, false),
            "Worked behind the scenes"
        );
        assert_eq!(
            summarize_activity(&calls, true),
            "Working behind the scenes…"
        );
    }

    #[test]
    fn an_empty_run_still_produces_a_line() {
        assert_eq!(summarize_activity(&[], false), "Worked behind the scenes");
    }

    #[test]
    fn paths_render_vault_relative() {
        let root = Path::new("/Users/someone/Thock");
        assert_eq!(
            vault_relative_label(
                Path::new("/Users/someone/Thock/daily/2026-09-09.md"),
                Some(root)
            ),
            "daily/2026-09-09.md"
        );
    }

    #[test]
    fn outside_vault_paths_show_the_file_name_only() {
        // G2: no absolute path may reach the transcript, even for the
        // outside-vault calls the sandbox should have prevented.
        let root = Path::new("/Users/someone/Thock");
        assert_eq!(
            vault_relative_label(Path::new("/etc/hosts"), Some(root)),
            "hosts"
        );
        assert_eq!(
            vault_relative_label(Path::new("/somewhere/else.md"), None),
            "else.md"
        );
    }
}
