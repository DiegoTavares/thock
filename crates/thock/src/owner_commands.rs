//! `thock owner …` (spec `thock/specs/v65-vault-owner.md` §9.5): what needs a
//! person at a computer without a screen, asked from a terminal there.
//!
//! The service of a vault listens on a socket file only its user can reach.
//! One connection carries one question and its answer, a line of JSON each, and
//! before the answer what a person has to do for it. Nothing in them is a
//! secret but the links of `connect-computer` and `move-to`.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::channel::mpsc;
use futures::{
    AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _, StreamExt as _, io::AsyncBufReadExt as _,
};
use gpui::{App, AsyncApp, BackgroundExecutor, Entity, Global, Task};
use project::Project;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use smol::net::unix::{UnixListener, UnixStream};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, Read as _, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use util::ResultExt as _;

use crate::command_line::{Connector, OwnerAction};
use crate::computer_link::{ComputerInvite, MAX_LINK_LENGTH};
use crate::computer_service::{self, ComputerService, ListenerState};
use crate::handover::{self, Status, Target};
use crate::secrets_file::{SecretsFile, make_private_folder};
use crate::vault_lock::{Holder, VaultLock};
use crate::vault_role::{self, NotHere, VaultRole};
use crate::{
    calendar_service, computer_pickers, editor_sync, gmail_service, headless, inbox_service,
    owner_sync, readwise_service, sync_status, vault_sync,
};

/// The longest question. A name, an address or a link is all one carries.
const MAX_QUESTION: u64 = 16 * 1024;
const MAX_ANSWER: u64 = 1024 * 1024;
/// How long whoever connected has to ask.
const QUESTION_TIME: Duration = Duration::from_secs(5);
/// How much longer than its page a sign-in takes.
const AFTER_SIGN_IN: Duration = Duration::from_secs(60);
/// The longest token someone pastes.
const MAX_TOKEN: u64 = 4 * 1024;

const STILL_OPENING: &str = "The vault is still opening. Try again in a moment.";

/// Making the first link can wait for a key to be written.
const ANSWER_TIME: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
enum Question {
    Status,
    ConnectComputer,
    Disconnect {
        name: String,
    },
    AddAddress {
        address: String,
    },
    SignIn {
        connector: Connector,
    },
    /// A link, or the name of a computer that edits the vault.
    MoveTo {
        to: String,
    },
    AllowAgent {
        name: String,
    },
    RevokeAgent {
        name: String,
    },
}

impl Question {
    /// `input` is what was read for an action that asks for something.
    fn new(action: OwnerAction, input: String) -> Self {
        match action {
            OwnerAction::Status => Self::Status,
            OwnerAction::ConnectComputer => Self::ConnectComputer,
            OwnerAction::Disconnect { name } => Self::Disconnect { name },
            OwnerAction::AddAddress { address } => Self::AddAddress { address },
            OwnerAction::SignIn { connector } => Self::SignIn { connector },
            OwnerAction::MoveTo => Self::MoveTo { to: input },
            OwnerAction::AllowAgent { name } => Self::AllowAgent { name },
            OwnerAction::RevokeAgent { name } => Self::RevokeAgent { name },
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Answer {
    /// What the person has to do before the answer can come.
    Waiting {
        text: String,
    },
    Done {
        /// What the command prints.
        text: String,
        /// What it says beside that, so that the text can be piped on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Failed {
        sentence: String,
    },
}

impl Answer {
    fn text(text: impl Into<String>) -> Self {
        Self::Done {
            text: text.into(),
            note: None,
        }
    }
}

// --- the socket ---

/// `folder` must be the real one, as both ends name the socket after it.
fn socket_path(sockets: &Path, folder: &Path) -> PathBuf {
    let hash = hex::encode(Sha256::digest(folder.as_os_str().as_encoded_bytes()));
    sockets.join(format!("{}.sock", hash.get(..16).unwrap_or(&hash)))
}

struct Serving {
    path: PathBuf,
    _task: Task<()>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

#[derive(Default)]
struct GlobalServing(HashMap<PathBuf, Serving>);

impl Global for GlobalServing {}

/// Answers `thock owner` for the open vault in `folder` until the app ends.
/// Only for the process that acts for the vault: it takes the place of a
/// socket that an earlier one left.
pub(crate) fn serve(
    sockets: &Path,
    folder: &Path,
    project: &Entity<Project>,
    cx: &mut App,
) -> Result<()> {
    make_private_folder(sockets)?;
    let folder = std::fs::canonicalize(folder)?;
    let path = socket_path(sockets, &folder);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("removing {}", path.display()));
        }
        _ => {}
    }
    let listener =
        UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

    let project = project.downgrade();
    let task = cx.spawn(async move |cx| {
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    log::warn!("Thock: a `thock owner` could not connect: {error}");
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let Some(project) = project.upgrade() else {
                return;
            };
            cx.spawn(async move |cx| converse(stream, &project, cx).await.log_err())
                .detach();
        }
    });
    cx.default_global::<GlobalServing>()
        .0
        .insert(folder, Serving { path, _task: task });
    // The app ends without dropping its globals.
    cx.on_app_quit(|cx| {
        if cx.has_global::<GlobalServing>() {
            cx.global_mut::<GlobalServing>().0.clear();
        }
        async {}
    })
    .detach();
    Ok(())
}

async fn converse(
    mut stream: UnixStream,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let line = in_time(
        QUESTION_TIME,
        cx.background_executor(),
        read_question(&mut stream),
    )
    .await??;
    if line.is_empty() {
        // Someone only wanted to know whether this runs.
        return Ok(());
    }
    let answered = match serde_json::from_str(&line) {
        Ok(question) => {
            let (terminal, mut shown) = mpsc::unbounded();
            let mut answering = cx.clone();
            let answered = answer(question, project, terminal, &mut answering).fuse();
            let mut answered = std::pin::pin!(answered);
            loop {
                futures::select_biased! {
                    text = shown.select_next_some() => {
                        write_answer(&mut stream, &Answer::Waiting { text }, cx).await?;
                    }
                    answered = answered => break answered,
                }
            }
        }
        Err(_) => Err(anyhow!(
            "The Thock that runs here is of another version. Restart it, then try again."
        )),
    };
    let answer = answered.unwrap_or_else(|error| Answer::Failed {
        sentence: format!("{error:#}"),
    });
    write_answer(&mut stream, &answer, cx).await?;
    in_time(QUESTION_TIME, cx.background_executor(), stream.close()).await??;
    Ok(())
}

async fn write_answer(stream: &mut UnixStream, answer: &Answer, cx: &AsyncApp) -> Result<()> {
    let mut line = serde_json::to_vec(answer)?;
    line.push(b'\n');
    let written = stream.write_all(&line);
    in_time(QUESTION_TIME, cx.background_executor(), written).await??;
    Ok(())
}

async fn read_question(stream: &mut UnixStream) -> Result<String> {
    let mut line = String::new();
    futures::io::BufReader::new(stream.take(MAX_QUESTION))
        .read_line(&mut line)
        .await?;
    Ok(line)
}

async fn in_time<T>(
    time: Duration,
    executor: &BackgroundExecutor,
    work: impl Future<Output = T>,
) -> Result<T> {
    futures::select_biased! {
        done = work.fuse() => Ok(done),
        _ = executor.timer(time).fuse() => bail!("a `thock owner` took too long"),
    }
}

// --- the service's end ---

async fn answer(
    question: Question,
    project: &Entity<Project>,
    terminal: mpsc::UnboundedSender<String>,
    cx: &mut AsyncApp,
) -> Result<Answer> {
    let computers = cx
        .update(|cx| computer_service::service_for_project(project, cx))
        .context(STILL_OPENING)?;
    match question {
        Question::Status => Ok(Answer::text(
            cx.update(|cx| status(project, &computers, cx)),
        )),
        Question::ConnectComputer => {
            let invite = computers
                .update(cx, |computers, cx| computers.begin_link(cx))
                .await?;
            Ok(Answer::Done {
                text: invite.to_link(),
                note: Some(
                    "On the other computer, run \"thock: join vault\" and paste \
                     this link, or give it to thock --headless --join. It works once, for ten \
                     minutes. Whoever has it can read and change the vault."
                        .to_string(),
                ),
            })
        }
        Question::Disconnect { name } => {
            cx.update(|cx| check_is_owner(project, cx))?;
            computers.read_with(cx, |computers, _| check_is_listed(computers, &name))?;
            computers
                .update(cx, |computers, cx| {
                    computers.forget_computer(name.clone(), cx)
                })
                .await?;
            Ok(Answer::text(format!(
                "{name} can't read or change this vault any more. It keeps the copy it has."
            )))
        }
        Question::AddAddress { address } => {
            computers
                .update(cx, |computers, cx| {
                    computers.add_owner_address(&address, cx)
                })
                .await?;
            Ok(Answer::text(format!("Added {}.", address.trim())))
        }
        Question::SignIn { connector } => {
            cx.update(|cx| check_is_owner(project, cx))?;
            match connector {
                Connector::Google => sign_in_to_google(project, terminal, cx).await,
                Connector::Readwise => sign_in_to_readwise(project, cx).await,
            }
        }
        Question::MoveTo { to } => {
            cx.update(|cx| check_is_owner(project, cx))?;
            let target = target(to, &computers, cx)?;
            move_to(target, project, terminal, cx).await
        }
        Question::AllowAgent { name } => allow_agent(name, true, project, &computers, cx).await,
        Question::RevokeAgent { name } => allow_agent(name, false, project, &computers, cx).await,
    }
}

fn target(to: String, computers: &Entity<ComputerService>, cx: &mut AsyncApp) -> Result<Target> {
    match ComputerInvite::parse(&to) {
        Ok(invite) => Ok(Target::Waiting(invite)),
        Err(error) if to.contains("://") => Err(error),
        Err(_) => {
            computers.read_with(cx, |computers, _| check_is_listed(computers, &to))?;
            Ok(Target::Computer(to))
        }
    }
}

/// The move goes on when the terminal is closed.
async fn move_to(
    target: Target,
    project: &Entity<Project>,
    terminal: mpsc::UnboundedSender<String>,
    cx: &mut AsyncApp,
) -> Result<Answer> {
    let handover = cx
        .update(|cx| handover::for_project(project, cx))
        .context(STILL_OPENING)?;
    let (told, mut statuses) = mpsc::unbounded();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&handover, move |_, status: &Status, _| {
            // Nobody listens once this is answered.
            told.unbounded_send(status.clone()).ok();
        })
    });
    handover.update(cx, |handover, cx| handover.begin(target, true, cx))?;
    let mut last_stage = None;
    while let Some(status) = statuses.next().await {
        match status {
            Status::Moving { to, stage, detail } => {
                if last_stage.replace(stage) != Some(stage) {
                    terminal
                        .unbounded_send(format!("{}.", stage.title(&to)))
                        .ok();
                }
                if let Some(detail) = detail {
                    terminal.unbounded_send(format!("  {detail}")).ok();
                }
            }
            Status::Moved { to } => {
                return Ok(Answer::text(format!(
                    "{to} owns this vault now. This computer keeps an editable copy.\n\
                     If a window of Thock kept this vault here before, the keychain of this \
                     computer may still hold the vault's keys and sign-ins, which Thock without \
                     a screen can't reach."
                )));
            }
            Status::Failed(sentence) => bail!("{sentence}"),
        }
    }
    bail!("The vault was closed.")
}

fn check_is_listed(computers: &ComputerService, name: &str) -> Result<()> {
    let computers = computers.computers().into_iter();
    let known: Vec<String> = computers.map(|computer| computer.name).collect();
    if known.iter().any(|known| known == name) {
        return Ok(());
    }
    bail!(match known.as_slice() {
        [] => format!("No computer is called {name}: none is connected."),
        known => format!(
            "No computer is called {name}. There is: {}.",
            known.join(", ")
        ),
    })
}

async fn allow_agent(
    name: String,
    allow: bool,
    project: &Entity<Project>,
    computers: &Entity<ComputerService>,
    cx: &mut AsyncApp,
) -> Result<Answer> {
    cx.update(|cx| check_is_owner(project, cx))?;
    computers.read_with(cx, |computers, _| check_is_listed(computers, &name))?;
    computers
        .update(cx, |computers, cx| {
            computers.set_may_use_agent(name.clone(), allow, cx)
        })
        .await
        .map_err(|error| anyhow!("Nothing was changed for {name}: {error:#}."))?;
    let sentence = computers.read_with(cx, |computers, _| {
        computer_pickers::agent_sentence(computers, &name, allow)
    });
    Ok(Answer::text(format!("{sentence}.")))
}

/// The same as `thock::ConnectGoogleWorkspace`, but for the choice of
/// calendars, which has no screen to be made on.
async fn sign_in_to_google(
    project: &Entity<Project>,
    terminal: mpsc::UnboundedSender<String>,
    cx: &mut AsyncApp,
) -> Result<Answer> {
    let outcome = cx.update(|cx| {
        let calendar = calendar_service::service_for_project(project, cx)?;
        let gmail = gmail_service::service_for_project(project, cx);
        let inbox = inbox_service::service_for_project(project, cx);
        headless::show_sign_ins_in(terminal, cx);
        calendar.update(cx, |calendar, cx| calendar.sign_in(gmail, inbox, cx))
    });
    let connected = outcome
        .context(STILL_OPENING)?
        .await
        .map_err(|_| anyhow!("Not signed in to Google: another sign-in was started instead."))?
        .map_err(|error| anyhow!("Not signed in to Google: {error:#}."))?;
    Ok(Answer::Done {
        text: format!("Signed in to Google as {}.", connected.email),
        note: Some("Which calendars are read is in .thock/calendar.toml.".to_string()),
    })
}

/// The token is where [`ask`] left it.
async fn sign_in_to_readwise(project: &Entity<Project>, cx: &mut AsyncApp) -> Result<Answer> {
    cx.update(|cx| {
        let readwise = readwise_service::service_for_project(project, cx)?;
        Some(readwise.update(cx, |readwise, cx| readwise.adopt_offered_token(cx)))
    })
    .context(STILL_OPENING)?
    .await
    .map_err(|error| anyhow!("Not signed in to Readwise: {error:#}."))?;
    Ok(Answer::text("Signed in to Readwise."))
}

fn check_is_owner(project: &Entity<Project>, cx: &App) -> Result<()> {
    match vault_role::not_here(project, cx) {
        None => Ok(()),
        Some(NotHere::RunsOn(owner)) => {
            bail!("This vault is a copy. Do that on {owner}, which owns it.")
        }
        Some(NotHere::AnotherThock) => bail!("Another Thock on this computer acts for this vault."),
        Some(NotHere::NotKnownYet) => {
            bail!(STILL_OPENING)
        }
        Some(NotHere::HandingOver) => bail!("This vault is moving to another computer."),
    }
}

/// What `thock owner status` prints.
fn status(project: &Entity<Project>, computers: &Entity<ComputerService>, cx: &App) -> String {
    let now = chrono::Utc::now();
    let computers = computers.read(cx);
    let mut lines = Vec::new();
    if let Some(root) = computers.root() {
        lines.push(format!("Vault: {}", root.display()));
    }
    let role = vault_role::vault_role(project, cx);
    lines.push(match &role {
        None => "Role: still opening".to_string(),
        Some(_) if vault_role::not_here(project, cx) == Some(NotHere::HandingOver) => {
            "Role: owner, moving the vault to another computer".to_string()
        }
        Some(VaultRole::Solo) => "Role: the only computer that edits this vault".to_string(),
        Some(VaultRole::Owner) => "Role: owner".to_string(),
        Some(VaultRole::Editor { owner }) => format!("Role: a copy of the vault on {owner}"),
        Some(VaultRole::Viewer) => {
            "Role: none, another Thock on this computer acts for this vault".to_string()
        }
    });
    if let Some(copy) = editor_sync::for_project(project, cx) {
        let copy = copy.read(cx);
        lines.push(format!("Epoch: {}", copy.epoch()));
        lines.push(format!(
            "Copy: {}",
            sync_status::copy_detail(&copy.status(now), now)
        ));
    } else if let Some(problem) = editor_sync::problem_of_project(project, cx) {
        lines.push(format!("Copy: {problem}"));
    }
    if let Some(owner) = owner_sync::for_project(project, cx) {
        lines.push(format!("Epoch: {}", owner.read(cx).epoch()));
    }
    if matches!(role, Some(VaultRole::Solo | VaultRole::Owner)) {
        let listed = computers.computers();
        if listed.is_empty() {
            lines.push("Computers: none".to_string());
        } else {
            lines.push("Computers:".to_string());
            for computer in &listed {
                let mut line = format!(
                    "  {}: {}",
                    computer.name,
                    sync_status::computer_detail(computer, now)
                );
                if !computer.last_called.is_empty() {
                    write!(line, ", last called {}", computer.last_called).log_err();
                }
                lines.push(line);
            }
        }
        lines.extend(
            handover::histories_to_come(computers)
                .iter()
                .map(|former| sync_status::history_to_come(former)),
        );
        if let ListenerState::Failed(problem) = computers.listener_state() {
            lines.push(format!("Other computers can't reach this one: {problem}"));
        }
        if let Some(problem) = computers.agent_problem() {
            lines.push(format!("Thock Agent: {problem}"));
        }
        lines.push(phone(project, cx));
    }
    let second_versions = computer_pickers::second_versions(project, cx);
    if second_versions.is_empty() {
        lines.push("Second versions: none".to_string());
    } else {
        lines.push("Second versions:".to_string());
        let root = computers.root();
        lines.extend(second_versions.iter().map(|version| {
            let path = root
                .and_then(|root| version.path.strip_prefix(root).ok())
                .unwrap_or(&version.path);
            format!("  {}", path.display())
        }));
    }
    lines.join("\n")
}

fn phone(project: &Entity<Project>, cx: &App) -> String {
    let Some(service) = vault_sync::service_for_project(project, cx) else {
        return "Phone: not connected".to_string();
    };
    let service = service.read(cx);
    let summary = sync_status::phone_status(service)
        .map_or_else(|| "not connected".into(), |status| status.summary);
    let pending = service.info().map_or(0, |info| info.writes.pending);
    format!("Phone: {summary}\nPhone's queue: {pending} waiting")
}

// --- the terminal's end ---

/// Where this user's services are found and keep their secrets.
pub(crate) struct Services {
    pub sockets: PathBuf,
    pub secrets: SecretsFile,
}

/// Asks the service of a vault and prints what it answers. The error is the
/// sentence to fail with. `input` is read only for a token, and for where a
/// vault moves to.
pub(crate) fn ask(
    vault: Option<PathBuf>,
    action: OwnerAction,
    services: &Services,
    input: impl std::io::BufRead,
    output: &mut impl Write,
    notes: &mut impl Write,
) -> Result<()> {
    let folder = match vault {
        Some(folder) => Some(
            std::fs::canonicalize(&folder)
                .with_context(|| format!("There is no folder at {}", folder.display()))?,
        ),
        None => enclosing_vault(),
    };
    let reach = || match &folder {
        Some(folder) => {
            connect(&socket_path(&services.sockets, folder))?.with_context(|| nobody_runs(folder))
        }
        None => connect_to_the_only_one(&services.sockets),
    };
    let answer = if action
        == (OwnerAction::SignIn {
            connector: Connector::Readwise,
        }) {
        // Nobody should look for a token when nothing runs that wants it.
        reach()?;
        let token = read_token(input, notes)?;
        let offered = readwise_service::OFFERED_URL;
        services
            .secrets
            .write(offered.to_string(), String::new(), token.as_bytes())?;
        let question = Question::new(action, String::new());
        let answer = reach().and_then(|stream| ask_over(stream, &question, output));
        services.secrets.delete(offered)?;
        answer?
    } else if action == OwnerAction::MoveTo {
        reach()?;
        let to = read_receiver(input, notes)?;
        ask_over(reach()?, &Question::new(action, to), output)?
    } else {
        ask_over(reach()?, &Question::new(action, String::new()), output)?
    };
    match answer {
        Answer::Waiting { .. } => bail!(NO_ANSWER),
        Answer::Done { text, note } => {
            writeln!(output, "{text}")?;
            output.flush()?;
            if let Some(note) = note {
                writeln!(notes, "{note}")?;
            }
            Ok(())
        }
        Answer::Failed { sentence } => bail!(sentence),
    }
}

/// The vault the terminal is in.
fn enclosing_vault() -> Option<PathBuf> {
    let here = std::env::current_dir().ok()?;
    let vault = here
        .ancestors()
        .find(|folder| folder.join(".thock/config.toml").is_file())?;
    std::fs::canonicalize(vault).ok()
}

fn nobody_runs(folder: &Path) -> String {
    let shown = folder.display();
    match VaultLock::held_by(folder) {
        Some(Holder::Window) => format!(
            "The vault in {shown} is open in a Thock window, which does all of this itself."
        ),
        Some(Holder::Service) => {
            format!("The Thock that runs for {shown} is still starting. Try again in a moment.")
        }
        None => format!(
            "No Thock runs for {shown}. Start one with: thock --headless '{shown}', or have it \
             started for you with: thock service install '{shown}'"
        ),
    }
}

/// `None` when nobody listens there.
fn connect(socket: &Path) -> Result<Option<std::os::unix::net::UnixStream>> {
    use std::io::ErrorKind;
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("connecting to {}", socket.display())),
    }
}

fn connect_to_the_only_one(sockets: &Path) -> Result<std::os::unix::net::UnixStream> {
    let entries = match std::fs::read_dir(sockets) {
        Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("looking in {}", sockets.display()));
        }
    };
    let mut running = Vec::new();
    for entry in entries {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "sock")
        {
            running.extend(connect(&path)?);
        }
    }
    ensure!(
        running.len() < 2,
        "Thock runs for more than one vault here. Say which with --vault <folder>."
    );
    running.pop().context(
        "No Thock runs without a screen on this computer. Start one with: thock --headless \
         <vault folder>",
    )
}

fn read_token(input: impl std::io::BufRead, notes: &mut impl Write) -> Result<String> {
    writeln!(
        notes,
        "Copy your access token from {}, paste it here and press enter.",
        readwise_service::TOKEN_PAGE_URL
    )?;
    let mut token = String::new();
    input.take(MAX_TOKEN).read_line(&mut token)?;
    let token = token.trim();
    ensure!(!token.is_empty(), "No token was given on standard input.");
    Ok(token.to_string())
}

fn read_receiver(input: impl std::io::BufRead, notes: &mut impl Write) -> Result<String> {
    writeln!(
        notes,
        "Paste the link from \"thock: receive vault\" on the other computer, or give the name of \
         a computer that edits this vault, and press enter."
    )?;
    let mut receiver = String::new();
    input
        .take(MAX_LINK_LENGTH as u64 + 1)
        .read_line(&mut receiver)?;
    let receiver = receiver.trim();
    ensure!(!receiver.is_empty(), "No link was given on standard input.");
    Ok(receiver.to_string())
}

const NO_ANSWER: &str = "The Thock that runs here gave no answer this one understands. Restart it.";

/// Prints what the person has to do, and returns the answer.
fn ask_over(
    mut stream: std::os::unix::net::UnixStream,
    question: &Question,
    output: &mut impl Write,
) -> Result<Answer> {
    let answer_time = match question {
        Question::SignIn { .. } => Some(headless::SIGN_IN_TIME + AFTER_SIGN_IN),
        // Every file of the vault goes across first.
        Question::MoveTo { .. } => None,
        _ => Some(ANSWER_TIME),
    };
    stream.set_read_timeout(answer_time)?;
    stream.set_write_timeout(Some(ANSWER_TIME))?;
    let mut line = serde_json::to_vec(question)?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .context("asking the Thock that runs here")?;
    let mut answers = std::io::BufReader::new(stream.take(MAX_ANSWER));
    loop {
        let mut answer = String::new();
        answers
            .read_line(&mut answer)
            .context("waiting for the Thock that runs here")?;
        match serde_json::from_str(&answer).map_err(|_| anyhow!(NO_ANSWER))? {
            Answer::Waiting { text } => {
                writeln!(output, "{text}")?;
                output.flush()?;
            }
            answer => return Ok(answer),
        }
    }
}

#[cfg(test)]
mod tests;
