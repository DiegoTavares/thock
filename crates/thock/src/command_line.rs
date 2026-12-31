//! What the app does when it is started from a terminal without a window
//! (spec `thock/specs/v65-vault-owner.md` §9.5): `--headless`, `service` and
//! `owner`.

use anyhow::{Result, anyhow};
use clap::{Args, Parser, Subcommand, ValueEnum};
use gpui::AsyncApp;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::PathBuf;

#[cfg(unix)]
use crate::owner_commands;
use crate::secrets_file::SecretsFile;
use crate::{service_install, vault_secrets};

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// Runs the app without a screen.
    Headless(HeadlessArgs),
    /// Everything that ends by itself.
    Terminal(TerminalCommand),
}

/// Thock without a screen: opens a vault and does everything an open Thock
/// does for it, until it is stopped. It logs to standard error.
#[derive(Debug, Parser, PartialEq, Eq)]
#[command(name = "thock --headless", bin_name = "thock --headless")]
pub struct HeadlessArgs {
    #[arg(long, required = true, hide = true)]
    pub headless: bool,
    /// Makes the folder a copy of a vault on another computer first. The link
    /// from Connect a computer is read from standard input.
    #[arg(long, conflicts_with = "receive")]
    pub join: bool,
    /// Waits in an empty folder to be handed a vault. Prints a link for Move
    /// this vault on the computer that owns it.
    #[arg(long)]
    pub receive: bool,
    /// The vault's folder.
    #[arg(value_name = "FOLDER")]
    pub folder: PathBuf,
    #[command(flatten)]
    pub data: DataDir,
}

/// Commands for a vault that a Thock without a screen looks after.
#[derive(Debug, Parser, PartialEq, Eq)]
#[command(name = "thock", bin_name = "thock")]
pub struct TerminalCommand {
    #[command(subcommand)]
    pub action: Action,
    #[command(flatten)]
    pub data: DataDir,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DataDir {
    /// The folder the app keeps its own files in, when not the usual one.
    #[arg(long, value_name = "DIR", global = true)]
    pub user_data_dir: Option<String>,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Action {
    /// Keeps Thock running without a screen.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Asks the Thock that runs without a screen on this computer.
    Owner {
        /// The vault's folder. Not needed inside it, or when only one runs.
        #[arg(long, value_name = "FOLDER", global = true)]
        vault: Option<PathBuf>,
        #[command(subcommand)]
        action: OwnerAction,
    },
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum ServiceAction {
    /// Writes what the system needs to start Thock for a vault by itself, and
    /// offers to copy the vault's keys and sign-ins from the keychain for it.
    Install {
        /// The vault's folder.
        folder: PathBuf,
        /// Shows the file and names the keys, and writes nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Copies a vault's keys and sign-ins from the keychain to where a Thock
    /// without a screen keeps them.
    CopyKeys {
        /// The vault's folder.
        folder: PathBuf,
        /// Names the keys and writes nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum OwnerAction {
    /// Shows the vault's role, its computers, the phone's queue and notes with
    /// a second version.
    Status,
    /// Prints a link that lets one more computer edit the vault.
    ConnectComputer,
    /// Ends a computer's access to the vault.
    Disconnect { name: String },
    /// Adds a name or address other computers can find this one at.
    AddAddress { address: String },
    /// Connects an account again, or for the first time.
    SignIn { connector: Connector },
    /// Makes another computer the owner of the vault. This one keeps an
    /// editable copy. The link from Receive a vault there, or the name of a
    /// computer that edits this vault, is read from standard input.
    MoveTo,
    /// Lets a computer use the Thock Agent.
    AllowAgent { name: String },
    /// Takes the Thock Agent from a computer.
    RevokeAgent { name: String },
}

/// An account `sign-in` connects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Connector {
    /// Calendar, mail and tasks. Shows a page to open in a browser, which can
    /// be on another computer.
    Google,
    /// Highlights. The access token is read from standard input.
    Readwise,
}

impl TerminalCommand {
    /// Whether the command is for [`run_with_keychain`] and not for [`run`].
    pub fn needs_keychain(&self) -> bool {
        matches!(self.action, Action::Service { .. })
    }
}

/// Reads the arguments, the program's own name first. The error says what is
/// wrong with them, or is the help that was asked for.
pub fn parse(arguments: &[OsString]) -> Result<Command, clap::Error> {
    if arguments.iter().any(|argument| argument == "--headless") {
        HeadlessArgs::try_parse_from(arguments).map(Command::Headless)
    } else {
        TerminalCommand::try_parse_from(arguments).map(Command::Terminal)
    }
}

/// Runs a command to its end. The error is the sentence to fail with.
pub fn run(
    command: TerminalCommand,
    input: impl BufRead,
    output: &mut impl Write,
    notes: &mut impl Write,
) -> Result<()> {
    match command.action {
        Action::Service { .. } => Err(anyhow!("this command needs the keychain")),
        #[cfg(unix)]
        Action::Owner { vault, action } => {
            let services = owner_commands::Services {
                sockets: crate::headless::sockets_dir(),
                secrets: SecretsFile::new(paths::config_dir()),
            };
            owner_commands::ask(vault, action, &services, input, output, notes)
        }
        #[cfg(not(unix))]
        Action::Owner { .. } => {
            let _ = (input, output, notes);
            Err(anyhow!("thock owner works on macOS and Linux only."))
        }
    }
}

/// [`run`], for the commands that read the keychain, which only an app can.
pub async fn run_with_keychain(
    command: TerminalCommand,
    mut input: impl BufRead,
    output: &mut impl Write,
    cx: &AsyncApp,
) -> Result<()> {
    let Action::Service { action } = command.action else {
        return Err(anyhow!("this command needs no keychain"));
    };
    let secrets = SecretsFile::new(paths::config_dir());
    match action {
        ServiceAction::Install { folder, dry_run } => {
            let service = service_install::Service::new(&folder, command.data.user_data_dir)?;
            let target = service_install::target_dir()?;
            service
                .install(&target, &secrets, dry_run, &mut input, output, cx)
                .await
        }
        ServiceAction::CopyKeys { folder, dry_run } => {
            crate::headless::check_is_vault(&folder)?;
            vault_secrets::copy(&folder, &secrets, dry_run, &mut input, output, cx).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Command, clap::Error> {
        let arguments: Vec<OsString> = ["thock"]
            .iter()
            .chain(arguments)
            .map(OsString::from)
            .collect();
        parse(&arguments)
    }

    fn headless(arguments: &[&str]) -> HeadlessArgs {
        match parsed(arguments).unwrap() {
            Command::Headless(headless) => headless,
            other => panic!("{other:?}"),
        }
    }

    fn action(arguments: &[&str]) -> Action {
        match parsed(arguments).unwrap() {
            Command::Terminal(command) => command.action,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_command_lines_are_well_formed() {
        use clap::CommandFactory as _;
        HeadlessArgs::command().debug_assert();
        TerminalCommand::command().debug_assert();
    }

    #[test]
    fn headless_takes_a_folder_and_one_way_to_fill_it() {
        let expected = |join, receive| HeadlessArgs {
            headless: true,
            join,
            receive,
            folder: "vault".into(),
            data: DataDir {
                user_data_dir: None,
            },
        };
        assert_eq!(headless(&["--headless", "vault"]), expected(false, false));
        assert_eq!(headless(&["vault", "--headless"]), expected(false, false));
        assert_eq!(
            headless(&["--headless", "--join", "vault"]),
            expected(true, false)
        );
        assert_eq!(
            headless(&["--headless", "--receive", "vault"]),
            expected(false, true)
        );
        assert_eq!(
            headless(&["--user-data-dir", "data", "--headless", "vault"])
                .data
                .user_data_dir
                .as_deref(),
            Some("data")
        );
        assert!(parsed(&["--headless"]).is_err());
        assert!(parsed(&["--headless", "one", "two"]).is_err());
        assert!(parsed(&["--headless", "--join", "--receive", "vault"]).is_err());
        assert!(parsed(&["--join", "vault"]).is_err());
    }

    #[test]
    fn service_install_takes_a_folder() {
        for dry_run in [false, true] {
            let mut arguments = vec!["service", "install", "vault"];
            arguments.extend(dry_run.then_some("--dry-run"));
            assert_eq!(
                action(&arguments),
                Action::Service {
                    action: ServiceAction::Install {
                        folder: "vault".into(),
                        dry_run
                    }
                }
            );
        }
        assert_eq!(
            action(&["service", "copy-keys", "vault", "--dry-run"]),
            Action::Service {
                action: ServiceAction::CopyKeys {
                    folder: "vault".into(),
                    dry_run: true
                }
            }
        );
        assert!(parsed(&["service", "copy-keys"]).is_err());
        assert!(parsed(&["service", "install"]).is_err());
        assert!(parsed(&["service"]).is_err());
    }

    #[test]
    fn every_owner_command_is_read() {
        let name = || "work-laptop".to_string();
        for (arguments, expected) in [
            (vec!["status"], OwnerAction::Status),
            (vec!["connect-computer"], OwnerAction::ConnectComputer),
            (
                vec!["disconnect", "work-laptop"],
                OwnerAction::Disconnect { name: name() },
            ),
            (
                vec!["add-address", "192.0.2.10"],
                OwnerAction::AddAddress {
                    address: "192.0.2.10".into(),
                },
            ),
            (
                vec!["sign-in", "google"],
                OwnerAction::SignIn {
                    connector: Connector::Google,
                },
            ),
            (
                vec!["sign-in", "readwise"],
                OwnerAction::SignIn {
                    connector: Connector::Readwise,
                },
            ),
            (vec!["move-to"], OwnerAction::MoveTo),
            (
                vec!["allow-agent", "work-laptop"],
                OwnerAction::AllowAgent { name: name() },
            ),
            (
                vec!["revoke-agent", "work-laptop"],
                OwnerAction::RevokeAgent { name: name() },
            ),
        ] {
            let mut whole = vec!["owner"];
            whole.extend(&arguments);
            let Action::Owner { vault, action } = action(&whole) else {
                panic!("not an owner command");
            };
            assert_eq!((vault, action), (None, expected));
        }
        let Action::Owner { vault, .. } = action(&["owner", "status", "--vault", "notes"]) else {
            panic!("not an owner command");
        };
        assert_eq!(vault, Some("notes".into()));
        assert!(parsed(&["owner"]).is_err());
        assert!(parsed(&["owner", "disconnect"]).is_err());
        assert!(parsed(&["owner", "dance"]).is_err());
        assert!(parsed(&["owner", "sign-in"]).is_err());
        // A token would stay in the shell's history.
        assert!(parsed(&["owner", "sign-in", "readwise", "a-token"]).is_err());
        let unknown = parsed(&["owner", "sign-in", "nowhere"]).unwrap_err();
        let unknown = unknown.to_string();
        assert!(unknown.contains("google, readwise"), "{unknown}");
    }
}
