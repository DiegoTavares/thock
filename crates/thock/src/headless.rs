//! Thock without a screen (spec `thock/specs/v65-vault-owner.md` §9.5): the
//! same app and the same services, with the vault open in a window nobody sees,
//! its secrets in a file (`secrets_file.rs`) and its log on standard error.

use anyhow::{Context as _, Result, bail, ensure};
use fs::Fs;
use futures::channel::mpsc;
use gpui::{App, AsyncApp, Global, Task};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use util::ResultExt as _;
use workspace::{AppState, OpenOptions};
use zed_credentials_provider::ZedCredentialsProvider;

use crate::command_line::HeadlessArgs;
use crate::computer_link::{ComputerInvite, MAX_LINK_LENGTH};
#[cfg(unix)]
use crate::owner_commands;
use crate::secrets_file::SecretsFile;
use crate::vault::{Vault, VaultStatus};
use crate::vault_lock::Holder;
use crate::vault_sync::STATE_FILE;
use crate::{bridge_service, editor_sync, readwise_service, vault_role};

pub(crate) const SIGN_IN_TIME: Duration = Duration::from_secs(10 * 60);

struct Headless {
    /// Where `thock owner` reaches the services of this user.
    #[cfg_attr(not(unix), allow(dead_code))]
    sockets: PathBuf,
    /// How long a sign-in page waits. Forwarding a port takes a while.
    sign_in_time: Duration,
    /// The terminal that asked for a sign-in last, which is told of it.
    terminal: Option<mpsc::UnboundedSender<String>>,
}

impl Global for Headless {}

/// Where the sockets of this user's services are.
pub(crate) fn sockets_dir() -> PathBuf {
    paths::data_dir().join("services")
}

/// Whether this process runs without a screen.
pub fn is_headless(cx: &App) -> bool {
    cx.has_global::<Headless>()
}

/// What this process is to a vault's lock.
pub(crate) fn holder(cx: &App) -> Holder {
    if is_headless(cx) {
        Holder::Service
    } else {
        Holder::Window
    }
}

/// What is to be opened, once it is known that it can be.
#[derive(Debug)]
pub struct Plan {
    pub folder: PathBuf,
    /// The link that makes `folder` a copy first.
    pub invite: Option<ComputerInvite>,
    /// `folder` is where a vault is to be handed over first.
    pub receive: bool,
}

/// Checks what was asked for before the app starts. The error is the sentence
/// to end with. `input` is read only for `--join`.
pub fn prepare(args: &HeadlessArgs, input: impl BufRead) -> Result<Plan> {
    let folder = std::path::absolute(&args.folder)
        .with_context(|| format!("looking for {}", args.folder.display()))?;
    if args.join || args.receive {
        return Ok(Plan {
            folder,
            invite: args.join.then(|| read_link(input)).transpose()?,
            receive: args.receive,
        });
    }
    check_is_vault(&folder)?;
    let folder = std::fs::canonicalize(&folder)
        .with_context(|| format!("looking for {}", folder.display()))?;
    Ok(Plan {
        folder,
        invite: None,
        receive: false,
    })
}

/// Fails with a sentence when `folder` holds no vault.
pub(crate) fn check_is_vault(folder: &Path) -> Result<()> {
    let shown = folder.display();
    ensure!(folder.exists(), "There is no folder at {shown}.");
    ensure!(
        folder.is_dir(),
        "{shown} is a file. Name the vault's folder."
    );
    match Vault::detect(folder) {
        VaultStatus::Valid(_) => Ok(()),
        // The settings of a copy arrive from its owner, after the rest.
        _ if is_copy(folder) => Ok(()),
        VaultStatus::NotAVault => bail!(
            "{shown} is not a Thock vault. Name the folder that has .thock/config.toml in it."
        ),
        VaultStatus::Invalid { error } => {
            bail!("The vault in {shown} can't be opened: {error}")
        }
    }
}

fn is_copy(folder: &Path) -> bool {
    std::fs::read_to_string(folder.join(STATE_FILE))
        .is_ok_and(|state| vault_role::is_a_copy(&state))
}

fn read_link(input: impl BufRead) -> Result<ComputerInvite> {
    let mut link = String::new();
    // One more than a link can have, so that a longer text is refused as one.
    input
        .take(MAX_LINK_LENGTH as u64 + 1)
        .read_line(&mut link)
        .context("reading the link")?;
    ensure!(
        !link.trim().is_empty(),
        "Give the link from Connect a computer on standard input, for example: thock owner \
         connect-computer | ssh work-laptop thock --headless --join vault"
    );
    ComputerInvite::parse(&link)
}

/// Makes this process one without a screen. Everything that keeps a secret
/// asks for the provider when it is made, so this comes before all of it.
pub fn init(cx: &mut App) -> Result<()> {
    let sockets = sockets_dir();
    set_up(paths::config_dir(), sockets, cx)?;
    quit_when_told(cx)
}

/// Keeps the secrets under `config`.
fn set_up(config: &Path, sockets: PathBuf, cx: &mut App) -> Result<()> {
    let secrets = SecretsFile::new(config);
    secrets.check()?;
    // Left by a `thock owner sign-in` that was ended while it waited.
    secrets.delete(readwise_service::OFFERED_URL).log_err();
    cx.set_global(ZedCredentialsProvider(Arc::new(secrets)));
    cx.set_global(Headless {
        sockets,
        sign_in_time: SIGN_IN_TIME,
        terminal: None,
    });
    Ok(())
}

/// Makes the app one without a screen that keeps its secrets where it did.
#[cfg(test)]
pub(crate) fn pretend_for_test(cx: &mut App) {
    cx.set_global(Headless {
        sockets: PathBuf::new(),
        sign_in_time: SIGN_IN_TIME,
        terminal: None,
    });
}

/// Ends the app the ordinary way when the system stops the service, so that
/// the last checkpoint is made and connections are closed.
#[cfg(unix)]
fn quit_when_told(cx: &mut App) -> Result<()> {
    use futures::StreamExt as _;
    use signal_hook::consts::{SIGINT, SIGTERM};

    let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM])
        .context("listening for the system's signals")?;
    let (sender, mut receiver) = futures::channel::mpsc::unbounded();
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            for signal in signals.forever() {
                if sender.unbounded_send(signal).is_err() {
                    return;
                }
            }
        })
        .context("listening for the system's signals")?;
    cx.spawn(async move |cx| {
        if receiver.next().await.is_some() {
            cx.update(|cx| {
                // Without a screen there, `quit` ends the process before anyone
                // who has to finish something is told.
                if cfg!(target_os = "macos") {
                    cx.shutdown();
                }
                cx.quit()
            });
        }
        // A second one, should quitting hang.
        if receiver.next().await.is_some() {
            std::process::exit(1);
        }
    })
    .detach();
    Ok(())
}

#[cfg(not(unix))]
fn quit_when_told(_cx: &mut App) -> Result<()> {
    Ok(())
}

/// Waits until the owner of a vault has called, with the link for it given to
/// `show`.
pub(crate) async fn receive(
    folder: PathBuf,
    own_name: String,
    fs: Arc<dyn Fs>,
    show: impl FnOnce(&str),
    cx: &mut AsyncApp,
) -> Result<editor_sync::Joined> {
    let receiving = cx
        .update(|cx| editor_sync::receive(folder, own_name, fs, cx))
        .await?;
    show(&receiving.invite.to_link());
    receiving.received.await
}

/// The link is what a script is after, so it goes to standard output.
#[allow(clippy::print_stdout)]
fn show_link(link: &str) {
    say(
        "On the computer that owns the vault, run \"thock: move vault to\" and paste this link, or \
         give it to thock owner move-to. It works once, while this keeps running. Whoever has it \
         can put a vault in this folder.",
    );
    println!("{link}");
}

/// Joins or receives when the plan says so, opens the vault and starts answering
/// `thock owner`. The error is the sentence to end with.
pub fn run(plan: Plan, app_state: Arc<AppState>, cx: &mut App) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        let mut folder = plan.folder;
        if let Some(invite) = plan.invite {
            let joined = cx
                .update(|cx| {
                    let own_name = bridge_service::desk_name();
                    editor_sync::join(invite, folder, own_name, app_state.fs.clone(), cx)
                })
                .await?;
            say(&format!(
                "{} is now a copy of the vault on {}.",
                joined.folder.display(),
                joined.owner
            ));
            folder = joined.folder;
        }
        if plan.receive {
            let own_name = bridge_service::desk_name();
            let joined = receive(folder, own_name, app_state.fs.clone(), show_link, cx).await?;
            say(&format!(
                "The vault on {} is on its way to {}.",
                joined.owner,
                joined.folder.display()
            ));
            folder = joined.folder;
        }
        let opened = cx
            .update(|cx| {
                workspace::open_paths(&[folder.clone()], app_state, OpenOptions::default(), cx)
            })
            .await
            .with_context(|| format!("opening {}", folder.display()))?;
        let project = opened
            .workspace
            .read_with(cx, |workspace, _| workspace.project().clone());
        say(&format!("Thock has {} open.", folder.display()));
        // What another process answers for is not this one's to answer.
        let mut has_said_so = false;
        loop {
            match cx.update(|cx| vault_role::not_here(&project, cx)) {
                Some(vault_role::NotHere::AnotherThock) => {
                    if !has_said_so {
                        say(
                            "Another Thock on this computer has this vault open. This one waits \
                             until that one is closed.",
                        );
                        has_said_so = true;
                    }
                }
                Some(vault_role::NotHere::NotKnownYet) => {}
                Some(vault_role::NotHere::RunsOn(_) | vault_role::NotHere::HandingOver) | None => {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_secs(1)).await;
        }
        // The vault is served without it too.
        #[cfg(unix)]
        if let Err(error) = cx.update(|cx| {
            let sockets = cx.global::<Headless>().sockets.clone();
            owner_commands::serve(&sockets, &folder, &project, cx)
        }) {
            log::error!("Thock: `thock owner` can't reach this service: {error:#}");
        }
        Ok(())
    })
}

/// Tells whoever reads the log, which without a screen is the only place to.
#[allow(clippy::print_stderr)]
pub(crate) fn say(text: &str) {
    eprintln!("{text}");
}

/// How long a sign-in page waits without a screen, and `None` with one.
pub(crate) fn sign_in_time(cx: &App) -> Option<Duration> {
    cx.try_global::<Headless>()
        .map(|headless| headless.sign_in_time)
}

/// Shows the next sign-ins to a terminal instead of in the log.
#[cfg(unix)]
pub(crate) fn show_sign_ins_in(terminal: mpsc::UnboundedSender<String>, cx: &mut App) {
    if is_headless(cx) {
        cx.global_mut::<Headless>().terminal = Some(terminal);
    }
}

/// Shows what to do about a sign-in to whoever asked for it.
pub(crate) fn show_sign_in(text: String, cx: &App) {
    let terminal = cx
        .try_global::<Headless>()
        .and_then(|headless| headless.terminal.as_ref());
    let unseen = match terminal {
        Some(terminal) => match terminal.unbounded_send(text) {
            Ok(()) => return,
            // It went away.
            Err(error) => error.into_inner(),
        },
        None => text,
    };
    say(&unseen);
}

/// What to do with a sign-in page when there is no browser here. The page ends
/// by calling `redirect_uri`, on this computer's own loopback address.
pub(crate) fn sign_in_elsewhere(address: &str, redirect_uri: &str) -> String {
    let port = url::Url::parse(redirect_uri)
        .ok()
        .and_then(|address| address.port())
        .map_or_else(|| "PORT".to_string(), |port| port.to_string());
    format!(
        "Sign in to finish connecting. This computer has no screen, so do it from another one:\n\
         1. There, forward the port the sign-in ends on: \
         ssh -N -L {port}:127.0.0.1:{port} {name}\n\
         2. Open this address in a browser there:\n{address}",
        name = bridge_service::desk_name(),
    )
}

#[cfg(test)]
mod tests;
