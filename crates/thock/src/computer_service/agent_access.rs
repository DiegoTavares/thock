//! Which other computers may use the Thock Agent on this one's Thock Plus
//! allowance (spec `thock/specs/v65-vault-owner.md` §7.8). What the person
//! chose is in `computers.toml`; one task brings the server and the computers
//! in line with it, and tries again until they are.
//!
//! A credential is kept in this computer's keychain only from when it is made
//! until its computer says that it has it. The file has its id before that, so
//! that it can always be ended.

use anyhow::{Result, ensure};
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, StreamExt as _, select_biased};
use gpui::{App, AppContext as _, AsyncApp, Context, SharedString, Task, TaskExt as _};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use util::ResultExt as _;

use super::{ComputerEntry, ComputerService, Computers, is_switched_on};
use crate::agent_credential::{self, PlusServer};
use crate::computer_link::Message;
use crate::plus::{self, PlusError};
use crate::vault_role;

const FIRST_PAUSE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(10 * 60);
/// How long the person's choice waits to hear what became of it.
const OUTCOME_TIME: Duration = Duration::from_secs(20);

/// Whether an editing computer can use the Thock Agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgentAccess {
    #[default]
    No,
    /// It may, and gets what it needs the next time it is connected.
    Waiting,
    Yes,
}

impl AgentAccess {
    pub(super) fn of(computer: &ComputerEntry) -> Self {
        match (computer.may_use_agent, computer.has_agent_credential) {
            (false, _) => Self::No,
            (true, false) => Self::Waiting,
            (true, true) => Self::Yes,
        }
    }

    pub fn is_allowed(self) -> bool {
        self != Self::No
    }
}

#[derive(Default)]
pub(super) struct AgentsState {
    /// Which credential each computer was sent on its present connection.
    pub sent: HashMap<String, String>,
    /// The credentials that computers say they have, with the hash of the
    /// secret each computer proved itself with.
    arrived: Vec<(String, String)>,
    /// What stands in the way, for the person.
    problem: Option<SharedString>,
    /// Told once the work that was there when they were added has been tried.
    waiting: Vec<oneshot::Sender<()>>,
    /// Try now, and not when the pause is over.
    is_urgent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stopped {
    NotListed,
    /// It had nothing to lose, or is not connected.
    NotTold,
    /// The message is on its way.
    Told,
}

pub(super) struct AgentWorker {
    wake: mpsc::UnboundedSender<()>,
    _task: Task<()>,
}

/// What the server has to be asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Work {
    end: Vec<String>,
    /// The computers to make one for: their name and the hash of their secret.
    make: Vec<(String, String)>,
}

impl Work {
    fn is_empty(&self) -> bool {
        self.end.is_empty() && self.make.is_empty()
    }
}

impl ComputerEntry {
    /// Stops the computer from using the Thock Agent. Returns what has to be
    /// ended.
    fn take_agent(&mut self) -> Option<String> {
        self.may_use_agent = false;
        self.has_agent_credential = false;
        self.agent_credential_id.take()
    }
}

/// Thock Plus was disconnected here, which ended every agent credential of the
/// account. Computers that may use the Thock Agent get a new one once Thock Plus
/// is connected again.
pub(crate) fn plus_was_disconnected(cx: &mut App) {
    for project in super::projects(cx) {
        let computers = super::service_for_project(&project, cx)
            .and_then(|service| service.read(cx).computers.clone())
            .filter(|_| vault_role::runs_here(&project, cx));
        let Some(computers) = computers else {
            continue;
        };
        if !computers.has_agents() {
            continue;
        }
        cx.background_spawn(async move {
            computers
                .change(|config| {
                    config.ending_agent_credentials.clear();
                    for computer in &mut config.computers {
                        computer.has_agent_credential = false;
                        computer.agent_credential_id = None;
                        computer.agent_credentials_before = None;
                    }
                })
                .await?;
            computers.notify();
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

/// What went wrong, without the details that only a log has use for.
fn reason(error: &anyhow::Error) -> String {
    match error.downcast_ref::<PlusError>() {
        Some(error) => error.message().to_string(),
        None => format!("{error}"),
    }
}

impl Computers {
    /// A computer says that it keeps the credential `id`.
    pub(super) fn agent_arrived(&self, id: String, secret_sha256: String) {
        self.state().agents.arrived.push((id, secret_sha256));
        self.notify();
    }

    /// Stops a computer from using the Thock Agent and tells it so.
    pub(super) async fn stop_agent(&self, name: &str) -> Result<Stopped> {
        let ended = self
            .change(|config| {
                let entry = config
                    .computers
                    .iter_mut()
                    .find(|computer| computer.name == name)?;
                let ended = entry.take_agent();
                config.ending_agent_credentials.extend(ended.clone());
                Some(ended)
            })
            .await?;
        let mut state = self.state();
        state.agents.sent.remove(name);
        Ok(match (ended, state.open.get(name)) {
            (None, _) => Stopped::NotListed,
            (Some(Some(_)), Some(link)) if link.is_open() => {
                link.send(Message::AgentCredentialEnded);
                Stopped::Told
            }
            _ => Stopped::NotTold,
        })
    }

    /// Whether the file names a credential that was not ended yet.
    fn has_agents(&self) -> bool {
        let config = &self.state().config;
        !config.ending_agent_credentials.is_empty()
            || config
                .computers
                .iter()
                .any(|computer| computer.agent_credential_id.is_some())
    }

    fn agent_work(&self) -> Work {
        let state = self.state();
        let mut work = Work {
            end: state.config.ending_agent_credentials.clone(),
            make: Vec::new(),
        };
        for computer in &state.config.computers {
            match (computer.may_use_agent, &computer.agent_credential_id) {
                (true, None) => work
                    .make
                    .push((computer.name.clone(), computer.secret_sha256.clone())),
                // The file can be edited by hand.
                (false, Some(id)) => work.end.push(id.clone()),
                _ => {}
            }
        }
        work
    }

    fn is_known_agent(&self, id: &str) -> bool {
        let state = self.state();
        let ending = state.config.ending_agent_credentials.iter();
        let computers = state.config.computers.iter();
        ending
            .chain(computers.filter_map(|computer| computer.agent_credential_id.as_ref()))
            .any(|known| known == id)
    }

    fn set_agent_problem(&self, problem: Option<String>) {
        let problem = problem.map(SharedString::from);
        let is_new = {
            let mut state = self.state();
            let is_new = state.agents.problem != problem;
            state.agents.problem = problem;
            is_new
        };
        if is_new {
            self.notify();
        }
    }

    /// Changes the entry of the computer with this secret, if it is still
    /// listed. A new computer can have the name of one that is gone.
    async fn change_entry(
        &self,
        secret_sha256: &str,
        change: impl FnOnce(&mut ComputerEntry) -> bool,
    ) -> Result<bool> {
        self.change(|config| {
            config
                .computers
                .iter_mut()
                .find(|computer| computer.secret_sha256 == secret_sha256)
                .is_some_and(change)
        })
        .await
    }
}

/// Ends and makes what `work` says. Everything is tried; the first thing that
/// went wrong is the error.
async fn ask_the_server(
    computers: &Arc<Computers>,
    work: &Work,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let mut problem = None;
    for id in &work.end {
        // Whatever the server says, nobody gets this one any more.
        agent_credential::delete_waiting(id, cx).await.log_err();
    }
    let (server, credential) = match plus::read_credential(cx).await {
        Ok(Some(credential)) => (PlusServer::new(cx).await, credential),
        // Whoever may use it gets one when Thock Plus is connected again.
        Ok(None) if work.end.is_empty() => return Ok(()),
        Ok(None) => return Err(problem_of(work, "Thock Plus isn't connected here")),
        Err(error) => {
            log::warn!("Thock: couldn't read the Thock Plus credential: {error:#}");
            return Err(problem_of(work, "the Thock Plus connection can't be read"));
        }
    };
    for id in &work.end {
        let ended = async {
            server.end(&credential, id).await?;
            computers
                .change(|config| {
                    config.ending_agent_credentials.retain(|other| other != id);
                    for computer in &mut config.computers {
                        if !computer.may_use_agent {
                            computer.agent_credential_id.take_if(|other| other == id);
                        }
                    }
                })
                .await
        };
        if let Err(error) = ended.await {
            log::warn!("Thock: an agent credential isn't ended yet: {error:#}");
            problem.get_or_insert_with(|| still_on(&reason(&error)));
        }
    }
    for (name, secret_sha256) in &work.make {
        let made = make_one(computers, &server, &credential, name, secret_sha256, cx).await;
        if let Err(error) = made {
            log::warn!("Thock: couldn't make an agent credential: {error:#}");
            problem.get_or_insert_with(|| not_ready(name, &reason(&error)));
        }
    }
    problem.map_or(Ok(()), Err)
}

fn problem_of(work: &Work, reason: &str) -> String {
    match work.make.first() {
        Some((name, _)) if work.end.is_empty() => not_ready(name, reason),
        _ => still_on(reason),
    }
}

fn still_on(reason: &str) -> String {
    format!(
        "The Thock Agent is still being turned off for a computer that may no longer use it: \
         {}. Thock keeps trying",
        reason.trim_end_matches('.')
    )
}

fn not_ready(name: &str, reason: &str) -> String {
    format!(
        "The Thock Agent isn't ready for {name} yet: {}. Thock keeps trying",
        reason.trim_end_matches('.')
    )
}

async fn make_one(
    computers: &Arc<Computers>,
    server: &PlusServer,
    credential: &str,
    name: &str,
    secret_sha256: &str,
    cx: &mut AsyncApp,
) -> Result<()> {
    // An earlier try may have made one whose id never arrived. Others of this
    // name can belong to another vault of the person's.
    let before = {
        let state = computers.state();
        let mut entries = state.config.computers.iter();
        entries
            .find(|computer| computer.secret_sha256 == secret_sha256)
            .and_then(|computer| computer.agent_credentials_before.clone())
    };
    let left = server
        .end_unknown(credential, name, |id| match &before {
            Some(before) => before.iter().any(|known| known == id) || computers.is_known_agent(id),
            None => true,
        })
        .await?;
    let is_wanted = computers
        .change_entry(secret_sha256, |computer| {
            computer.agent_credentials_before = Some(left);
            computer.may_use_agent && computer.agent_credential_id.is_none()
        })
        .await?;
    if !is_wanted {
        return Ok(());
    }

    let made = match server.create(credential, name).await {
        Ok(made) => made,
        Err(error) => {
            let is_refused = error
                .downcast_ref::<PlusError>()
                .is_some_and(PlusError::is_refusal);
            if is_refused {
                // None was made, so there is none to look for.
                computers
                    .change_entry(secret_sha256, |computer| {
                        computer.agent_credentials_before.take().is_some()
                    })
                    .await?;
            }
            return Err(error);
        }
    };
    let id = made.id.clone();
    let kept = computers
        .change(|config| {
            let entry = config
                .computers
                .iter_mut()
                .find(|computer| computer.secret_sha256 == secret_sha256);
            match entry {
                Some(entry) if entry.may_use_agent && entry.agent_credential_id.is_none() => {
                    entry.agent_credential_id = Some(id.clone());
                    entry.has_agent_credential = false;
                    entry.agent_credentials_before = None;
                    true
                }
                // The person changed their mind meanwhile.
                _ => {
                    config.ending_agent_credentials.push(id.clone());
                    false
                }
            }
        })
        .await;
    let kept = match kept {
        Ok(true) => agent_credential::write_waiting(&made, cx).await,
        Ok(false) => return Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = kept {
        // Without its id in the file, or itself in the keychain, it can't
        // reach its computer after a restart.
        end_later(computers, &id).await.log_err();
        return Err(error.context("the Thock Agent's credential couldn't be saved here"));
    }
    Ok(())
}

/// Moves a credential that reaches nobody to those that are ended. Its
/// computer is given another.
async fn end_later(computers: &Computers, id: &str) -> Result<()> {
    computers
        .change(|config| {
            for computer in &mut config.computers {
                if let Some(id) = computer.agent_credential_id.take_if(|other| other == id) {
                    computer.has_agent_credential = false;
                    config.ending_agent_credentials.push(id);
                }
            }
        })
        .await
}

/// Lets go of what has arrived, and sends what has not to the computers that
/// are connected. Returns whether that made more work for the server.
async fn hand_over(computers: &Computers, cx: &mut AsyncApp) -> Result<bool> {
    let arrived = std::mem::take(&mut computers.state().agents.arrived);
    for (id, secret_sha256) in arrived {
        let is_expected = computers.state().config.computers.iter().any(|computer| {
            computer.secret_sha256 == secret_sha256
                && computer.agent_credential_id.as_ref() == Some(&id)
                && !computer.has_agent_credential
        });
        if !is_expected {
            continue;
        }
        // First, because a credential that is nowhere is made again, while one
        // that is left here would stay.
        agent_credential::delete_waiting(&id, cx).await?;
        computers
            .change_entry(&secret_sha256, |computer| {
                let is_it = computer.agent_credential_id.as_ref() == Some(&id);
                computer.has_agent_credential |= is_it;
                is_it
            })
            .await?;
    }

    let to_send: Vec<(String, String, String)> = {
        let state = computers.state();
        let computers = state.config.computers.iter();
        computers
            .filter(|computer| computer.may_use_agent && !computer.has_agent_credential)
            .filter_map(|computer| {
                let id = computer.agent_credential_id.clone()?;
                let is_open = state.open.get(&computer.name)?.is_open();
                let is_sent = state.agents.sent.get(&computer.name) == Some(&id);
                (is_open && !is_sent)
                    .then(|| (computer.name.clone(), computer.secret_sha256.clone(), id))
            })
            .collect()
    };
    let mut is_more = false;
    for (name, secret_sha256, id) in to_send {
        let Some(credential) = agent_credential::read_waiting(&id, cx).await? else {
            end_later(computers, &id).await?;
            is_more = true;
            continue;
        };
        let mut state = computers.state();
        // Reading took a while. The connection under this name is only this
        // computer's while the entry still has its secret.
        let is_still_so = state.config.computers.iter().any(|computer| {
            computer.name == name
                && computer.secret_sha256 == secret_sha256
                && computer.may_use_agent
                && computer.agent_credential_id.as_ref() == Some(&id)
        });
        if is_still_so && let Some(link) = state.open.get(&name) {
            link.send(Message::AgentCredential {
                id: id.clone(),
                credential,
            });
            state.agents.sent.insert(name, id);
        }
    }
    Ok(is_more)
}

async fn work(computers: Arc<Computers>, mut wake: mpsc::UnboundedReceiver<()>, cx: &mut AsyncApp) {
    let executor = cx.background_executor().clone();
    computers.ensure_loaded().await;
    let mut pause = FIRST_PAUSE;
    let mut retry_at = None;
    let mut failed = Work::default();
    loop {
        let (waiting, is_urgent) = {
            let agents = &mut computers.state().agents;
            (
                std::mem::take(&mut agents.waiting),
                std::mem::take(&mut agents.is_urgent),
            )
        };
        let work = computers.agent_work();
        let is_due = is_urgent
            || work != failed
            || retry_at.is_none_or(|retry_at| executor.now() >= retry_at);
        if work.is_empty() {
            failed = Work::default();
            retry_at = None;
            pause = FIRST_PAUSE;
            computers.set_agent_problem(None);
        } else if is_due {
            match ask_the_server(&computers, &work, cx).await {
                Ok(()) => {
                    retry_at = None;
                    pause = FIRST_PAUSE;
                    computers.set_agent_problem(None);
                }
                Err(problem) => {
                    failed = computers.agent_work();
                    retry_at = Some(executor.now() + pause);
                    pause = (pause * 2).min(LONGEST_PAUSE);
                    computers.set_agent_problem(Some(problem));
                }
            }
        }
        let is_more = match hand_over(&computers, cx).await {
            Ok(is_more) => is_more,
            Err(error) => {
                log::warn!("Thock: an agent credential wasn't handed over: {error:#}");
                false
            }
        };
        for waiting in waiting {
            // Whoever asked may have given up.
            waiting.send(()).ok();
        }
        if is_more {
            continue;
        }
        let pause_is_over = async {
            match retry_at {
                Some(retry_at) => {
                    let left = retry_at.saturating_duration_since(executor.now());
                    executor.timer(left).await
                }
                None => futures::future::pending().await,
            }
        };
        select_biased! {
            woken = wake.next() => if woken.is_none() {
                return;
            },
            _ = pause_is_over.fuse() => {}
        }
        while wake.try_recv().is_ok() {}
    }
}

impl ComputerService {
    /// Starts or stops the work, or tells it that something changed.
    pub(super) fn work_on_agents(&mut self, computers: &Arc<Computers>, cx: &mut Context<Self>) {
        if !is_switched_on(cx) || !vault_role::runs_here(&self.project, cx) {
            self.agent_worker = None;
            return;
        }
        if let Some(worker) = &self.agent_worker {
            // The worker lives as long as this does.
            worker.wake.unbounded_send(()).ok();
            return;
        }
        let (wake, woken) = mpsc::unbounded();
        let computers = computers.clone();
        self.agent_worker = Some(AgentWorker {
            wake,
            _task: cx.spawn(async move |_, cx| work(computers, woken, cx).await),
        });
    }

    /// Thock Plus was connected or disconnected, or read again.
    pub(super) fn plus_changed(&mut self, cx: &mut Context<Self>) {
        if plus::current_entitlement(cx).is_none() {
            return;
        }
        if let Some(computers) = self.computers.clone()
            && (self.agent_problem().is_some() || !computers.agent_work().is_empty())
        {
            computers.state().agents.is_urgent = true;
            self.work_on_agents(&computers, cx);
        }
    }

    /// Why a computer has not got the Thock Agent yet, or still has it.
    pub fn agent_problem(&self) -> Option<SharedString> {
        self.computers.as_ref()?.state().agents.problem.clone()
    }

    /// Whether the computer that uses the waiting link may use the Thock Agent.
    pub fn set_link_may_use_agent(&mut self, may_use_agent: bool) {
        if let Some(computers) = &self.computers
            && let Some(waiting) = &mut computers.state().waiting
        {
            waiting.may_use_agent = may_use_agent;
        }
    }

    /// Lets a computer use the Thock Agent on this one's allowance, or stops
    /// that. The choice is in force when this returns; [`Self::agent_problem`]
    /// then says what could not be done about it yet.
    pub fn set_may_use_agent(
        &mut self,
        name: String,
        may_use_agent: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some(computers) = self.computers.clone() else {
            return Task::ready(Err(anyhow::anyhow!("this workspace isn't a vault")));
        };
        cx.spawn(async move |this, cx| {
            let runs_here = this.read_with(cx, |this, cx| {
                is_switched_on(cx) && vault_role::runs_here(&this.project, cx)
            })?;
            ensure!(
                runs_here,
                "only the computer that owns the vault chooses this"
            );
            if may_use_agent {
                ensure!(
                    plus::read_credential(cx).await?.is_some(),
                    "connect Thock Plus on this computer first"
                );
            }
            let had_problem = computers.state().agents.problem.is_some();
            let is_listed = if may_use_agent {
                computers
                    .change(|config| {
                        let entry = config
                            .computers
                            .iter_mut()
                            .find(|computer| computer.name == name);
                        let Some(computer) = entry else {
                            return false;
                        };
                        // Someone who allows it again wants it to work, so
                        // what it has, which can be dead, is replaced.
                        if computer.has_agent_credential {
                            let ended = computer.take_agent();
                            config.ending_agent_credentials.extend(ended);
                        }
                        computer.may_use_agent = true;
                        true
                    })
                    .await?
            } else {
                computers.stop_agent(&name).await? != Stopped::NotListed
            };
            ensure!(is_listed, "{name} isn't connected to this vault any more");

            let (tried, has_tried) = oneshot::channel();
            {
                let agents = &mut computers.state().agents;
                agents.waiting.push(tried);
                // Someone who chooses again wants it tried again.
                agents.is_urgent |= had_problem;
            }
            computers.notify();
            select_biased! {
                // Dropped when this stopped being the owner meanwhile.
                _ = has_tried.fuse() => {}
                _ = cx.background_executor().timer(OUTCOME_TIME).fuse() => {}
            }
            Ok(())
        })
    }
}
