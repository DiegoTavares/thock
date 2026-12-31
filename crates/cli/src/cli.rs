use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use anyhow::Result;
use collections::HashMap;
pub use ipc_channel::ipc;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct IpcHandshake {
    pub requests: ipc::IpcSender<CliRequest>,
    pub responses: ipc::IpcReceiver<CliResponse>,
}

/// Controls how CLI paths are opened — whether to reuse existing windows,
/// create new ones, or add to the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OpenBehavior {
    /// Consult the user's `cli_default_open_behavior` setting.
    #[default]
    Default,
    /// Always create a new window. No matching against existing worktrees.
    /// Corresponds to `thock -n`.
    AlwaysNew,
    /// Create a new window unless opening a subpath of an existing project.
    PreferNewWindow,
    /// Match broadly including subdirectories, and fall back to any existing
    /// window if no worktree matched. Corresponds to `thock -a`.
    Add,
    /// Open directories as a new workspace in the current Thock window's sidebar.
    /// Reuse existing windows for files in open worktrees.
    /// Corresponds to `thock -e`.
    ExistingWindow,
    /// New window for directories, reuse existing window for files in open
    /// worktrees. The classic pre-sidebar behavior.
    /// Corresponds to `thock --classic`.
    Classic,
    /// Replace the content of an existing window with a new workspace.
    /// Corresponds to `thock -r`.
    Reuse,
}

/// The setting-level enum for configuring default behavior. This only has
/// two values because the other modes are always explicitly requested via
/// CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliBehaviorSetting {
    /// Open directories as a new workspace in the current Thock window's sidebar.
    ExistingWindow,
    /// Open paths in a new window unless they are subpaths of an existing project.
    NewWindow,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum CliRequest {
    Open {
        paths: Vec<String>,
        urls: Vec<String>,
        wait: bool,
        #[serde(default)]
        open_behavior: OpenBehavior,
        env: Option<HashMap<String, String>>,
        user_data_dir: Option<String>,
        #[serde(default)]
        cwd: Option<PathBuf>,
    },
    SetOpenBehavior {
        behavior: CliBehaviorSetting,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum CliResponse {
    Ping,
    Stdout { message: String },
    Stderr { message: String },
    Exit { status: i32 },
    PromptOpenBehavior,
}

/// When Thock started not as an *.app but as a binary (e.g. local development),
/// there's a possibility to tell it to behave "regularly".
///
/// Note that in the main thock binary, this variable is unset after it's read for the first time,
/// therefore it should always be accessed through the `FORCE_CLI_MODE` static.
pub const FORCE_CLI_MODE_ENV_VAR_NAME: &str = "ZED_FORCE_CLI_MODE";

/// Abstracts the transport for sending CLI responses (Thock → CLI).
///
/// Production code uses `IpcSender<CliResponse>`. Tests can provide in-memory
/// implementations to avoid OS-level IPC.
pub trait CliResponseSink: Send + 'static {
    fn send(&self, response: CliResponse) -> Result<()>;
}

impl CliResponseSink for ipc::IpcSender<CliResponse> {
    fn send(&self, response: CliResponse) -> Result<()> {
        ipc::IpcSender::send(self, response).map_err(|error| anyhow::anyhow!("{error}"))
    }
}

/// Whether the arguments, without the program's own name, are for the app
/// itself to run in the terminal: Thock without a screen, or one of the
/// commands that go with it. What each means is the app's to say.
pub fn is_app_command(arguments: &[OsString]) -> bool {
    let mut words = arguments.iter().filter_map(|argument| argument.to_str());
    let mut command = None;
    while let Some(word) = words.next() {
        match word {
            "--" => break,
            "--headless" => return true,
            _ if command.is_some() => {}
            "--user-data-dir" => {
                words.next();
            }
            _ if word.starts_with("--user-data-dir=") => {}
            _ => command = Some((word, words.clone().next())),
        }
    }
    // A folder can have the name of a command too, so a lone word is one only
    // when there is nothing to open.
    match command {
        Some(("service", Some("install" | "copy-keys" | "help" | "--help" | "-h"))) => true,
        Some((
            "owner",
            Some(
                "status" | "connect-computer" | "disconnect" | "add-address" | "sign-in"
                | "move-to" | "allow-agent" | "revoke-agent" | "--vault" | "help" | "--help" | "-h",
            ),
        )) => true,
        Some((word @ ("service" | "owner"), None)) => !Path::new(word).exists(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_command(line: &str) -> bool {
        let arguments: Vec<OsString> = line.split_whitespace().map(OsString::from).collect();
        is_app_command(&arguments)
    }

    #[test]
    fn commands_without_a_window_are_the_apps() {
        for line in [
            "--headless vault",
            "vault --headless",
            "--headless --join vault",
            "--user-data-dir data --headless vault",
            "service install vault --dry-run",
            "--user-data-dir data service install vault",
            "--user-data-dir=data owner status",
            "owner",
            "owner status",
            "owner --vault vault status",
            "owner connect-computer",
            "owner disconnect work-laptop",
            "owner add-address 192.0.2.10",
            "owner move-to",
            "owner sign-in google",
            "service copy-keys vault",
            "owner allow-agent work-laptop",
            "owner revoke-agent work-laptop",
            "owner --help",
        ] {
            assert!(is_command(line), "{line}");
        }
    }

    #[test]
    fn everything_else_still_opens_something() {
        for line in [
            "",
            "vault",
            "-n vault",
            "--foreground vault",
            "service notes.md",
            "owner notes.md",
            "vault owner status",
            "-- --headless",
            "--user-data-dir service",
            "thock://settings",
        ] {
            assert!(!is_command(line), "{line}");
        }
    }
}
