//! `thock service install` (spec `thock/specs/v65-vault-owner.md` §9.5): the
//! one file that makes the system start Thock without a screen for a vault,
//! and start it again when it fails. It shows the file and asks before it
//! writes, and never talks to the system's service manager: it says what to
//! run.

use anyhow::{Context as _, Result, bail};
use gpui::AsyncApp;
use sha2::{Digest as _, Sha256};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::secrets_file::SecretsFile;
use crate::{headless, vault_secrets};

/// Which system the file is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    Systemd,
    Launchd,
}

const HERE: System = if cfg!(target_os = "macos") {
    System::Launchd
} else {
    System::Systemd
};

pub struct Service {
    system: System,
    app: PathBuf,
    folder: PathBuf,
    user_data_dir: Option<PathBuf>,
}

/// Where this system looks for the user's services.
pub fn target_dir() -> Result<PathBuf> {
    let home = util::paths::home_dir();
    Ok(match HERE {
        System::Launchd => home.join("Library/LaunchAgents"),
        System::Systemd => match std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
            Some(config) if config.is_absolute() => config,
            _ => home.join(".config"),
        }
        .join("systemd/user"),
    })
}

impl Service {
    /// A service that runs this very program for the vault in `folder`.
    pub fn new(folder: &Path, user_data_dir: Option<String>) -> Result<Self> {
        if !cfg!(any(target_os = "macos", target_os = "linux")) {
            bail!("thock service install works on macOS and Linux only.");
        }
        headless::check_is_vault(folder)?;
        Ok(Self {
            system: HERE,
            app: std::env::current_exe().context("finding the Thock app")?,
            folder: std::fs::canonicalize(folder)?,
            user_data_dir: user_data_dir
                .map(std::path::absolute)
                .transpose()
                .context("looking for the app's folder")?,
        })
    }

    /// Writes the service into `target` and copies the vault's keys into
    /// `secrets`, asking before each.
    pub(crate) async fn install(
        &self,
        target: &Path,
        secrets: &SecretsFile,
        dry_run: bool,
        input: &mut impl BufRead,
        output: &mut impl Write,
        cx: &AsyncApp,
    ) -> Result<()> {
        if !self.write_file(target, dry_run, input, output)? {
            return Ok(());
        }
        let copied = vault_secrets::copy(&self.folder, secrets, dry_run, input, output, cx).await;
        // The service runs without them too, and they can come later.
        if let Err(error) = copied {
            writeln!(
                output,
                "{error:#}\nTo copy the vault's keys later: thock service copy-keys {}\n",
                shell_quoted(&self.folder.to_string_lossy())
            )?;
        }
        if dry_run {
            return Ok(());
        }
        self.say_what_is_next(&target.join(self.file_name()), output)
    }

    /// Shows the file, asks, and writes it into `target`. Returns whether to
    /// go on.
    fn write_file(
        &self,
        target: &Path,
        dry_run: bool,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> Result<bool> {
        let path = target.join(self.file_name());
        let text = self.text()?;
        let before = match std::fs::read_to_string(&path) {
            Ok(before) => Some(before),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        writeln!(output, "{}\n\n{text}", path.display())?;
        if before.as_deref() == Some(text.as_str()) {
            writeln!(output, "The file is there already, just like this.\n")?;
            return Ok(true);
        }
        if dry_run {
            writeln!(output, "(dry run: nothing changed)\n")?;
            return Ok(true);
        }
        let question = match before {
            Some(_) => "Replace the file that is there with this one?",
            None => "Write this file?",
        };
        if !vault_secrets::agrees(question, input, output)? {
            writeln!(output, "Nothing changed.")?;
            return Ok(false);
        }
        std::fs::create_dir_all(target).with_context(|| format!("making {}", target.display()))?;
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        writeln!(output, "Wrote {}.\n", path.display())?;
        Ok(true)
    }

    fn say_what_is_next(&self, path: &Path, output: &mut impl Write) -> Result<()> {
        let next = match self.system {
            System::Systemd => format!(
                "To start it now and whenever this computer starts:\n  \
                 systemctl --user daemon-reload\n  \
                 systemctl --user enable --now {}\n\
                 To keep it running while you are not logged in:\n  \
                 loginctl enable-linger\n",
                self.file_name()
            ),
            System::Launchd => format!(
                "To start it now and whenever you log in to this computer:\n  \
                 launchctl bootstrap gui/$(id -u) {}\n\
                 Running without a screen has not been tested on macOS yet.\n",
                shell_quoted(&path.to_string_lossy())
            ),
        };
        write!(
            output,
            "{next}\nWithout a screen Thock can't use the keychain, so it keeps its keys and \
             sign-ins in a file only you can read. If a window of Thock kept this vault before \
             and its keys were not copied above, copy them first, as another key would cut off \
             the computers that are connected:\n  \
             thock service copy-keys {folder}\n\
             What this computer never had is connected with thock owner connect-computer and \
             thock owner sign-in.\n\
             The app's window goes on reading the keychain and never that file, so what you \
             connect in the service has to be connected again should you go back to the window.\n",
            folder = shell_quoted(&self.folder.to_string_lossy())
        )?;
        Ok(())
    }

    /// Tells apart services for two vaults whose folders have the same name.
    fn id(&self) -> String {
        let name = self
            .folder
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let name: String = name
            .chars()
            .map(|letter| {
                if letter.is_ascii_alphanumeric() {
                    letter
                } else {
                    '-'
                }
            })
            .take(32)
            .collect();
        let name = match name.trim_matches('-') {
            "" => "vault",
            name => name,
        };
        let hash = hex::encode(Sha256::digest(self.folder.as_os_str().as_encoded_bytes()));
        format!("{name}-{}", hash.get(..8).unwrap_or(&hash))
    }

    fn file_name(&self) -> String {
        match self.system {
            System::Systemd => format!("thock-{}.service", self.id()),
            System::Launchd => format!("{}.plist", self.label()),
        }
    }

    fn label(&self) -> String {
        format!("com.thethock.service.{}", self.id())
    }

    fn arguments(&self) -> Result<Vec<String>> {
        let text = |path: &Path| {
            let text = path
                .to_str()
                .with_context(|| format!("{} is not a name a service can have", path.display()))?;
            if text.chars().any(char::is_control) {
                bail!("{text:?} is not a name a service can have");
            }
            Ok(text.to_string())
        };
        let mut arguments = vec![text(&self.app)?];
        if let Some(user_data_dir) = &self.user_data_dir {
            arguments.extend(["--user-data-dir".to_string(), text(user_data_dir)?]);
        }
        arguments.extend(["--headless".to_string(), text(&self.folder)?]);
        Ok(arguments)
    }

    fn text(&self) -> Result<String> {
        let arguments = self.arguments()?;
        Ok(match self.system {
            System::Systemd => {
                let command: Vec<String> = arguments
                    .iter()
                    .map(|argument| systemd_quoted(argument))
                    .collect();
                format!(
                    "[Unit]\n\
                     Description=Thock for the vault in {folder}\n\
                     StartLimitIntervalSec=0\n\
                     \n\
                     [Service]\n\
                     ExecStart={command}\n\
                     Restart=on-failure\n\
                     RestartSec=10\n\
                     \n\
                     [Install]\n\
                     WantedBy=default.target\n",
                    folder = self.folder.display().to_string().replace('%', "%%"),
                    command = command.join(" "),
                )
            }
            System::Launchd => {
                let log = util::paths::home_dir()
                    .join("Library/Logs")
                    .join(paths::APP_NAME)
                    .join(format!("{}.log", self.label()));
                let arguments: String = arguments
                    .iter()
                    .map(|argument| format!("        <string>{}</string>\n", xml_escaped(argument)))
                    .collect();
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                     \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <plist version=\"1.0\">\n\
                     <dict>\n    \
                         <key>Label</key>\n    \
                         <string>{label}</string>\n    \
                         <key>ProgramArguments</key>\n    \
                         <array>\n{arguments}    </array>\n    \
                         <key>RunAtLoad</key>\n    \
                         <true/>\n    \
                         <key>KeepAlive</key>\n    \
                         <dict>\n        \
                             <key>SuccessfulExit</key>\n        \
                             <false/>\n    \
                         </dict>\n    \
                         <key>ThrottleInterval</key>\n    \
                         <integer>10</integer>\n    \
                         <key>StandardErrorPath</key>\n    \
                         <string>{log}</string>\n\
                     </dict>\n\
                     </plist>\n",
                    label = self.label(),
                    log = xml_escaped(&log.to_string_lossy()),
                )
            }
        })
    }
}

/// One word of `ExecStart`, where `%` and `$` stand for other things.
fn systemd_quoted(text: &str) -> String {
    let text = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{text}\"")
}

fn xml_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(system: System, folder: &str) -> Service {
        Service {
            system,
            app: "/opt/thock/libexec/thock-editor".into(),
            folder: folder.into(),
            user_data_dir: None,
        }
    }

    fn install(service: &Service, target: &Path, dry_run: bool, answer: &str) -> String {
        let mut output = Vec::new();
        service
            .write_file(target, dry_run, &mut answer.as_bytes(), &mut output)
            .unwrap();
        String::from_utf8(output).unwrap()
    }

    fn files(folder: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let home = tempfile::tempdir().unwrap();
        for system in [System::Systemd, System::Launchd] {
            let service = service(system, "/home/me/vault");
            // Not even the folder the file would go into.
            let output = install(&service, &home.path().join("services"), true, "y\n");
            assert!(output.contains(&service.text().unwrap()), "{output}");
            assert!(output.contains("dry run: nothing changed"), "{output}");
            assert_eq!(files(home.path()), Vec::<PathBuf>::new());
        }
    }

    #[test]
    fn installing_writes_exactly_what_it_showed() {
        for system in [System::Systemd, System::Launchd] {
            let home = tempfile::tempdir().unwrap();
            let target = home.path().join("services");
            let service = service(system, "/home/me/vault");
            for no in ["", "\n", "n\n", "what\n"] {
                let output = install(&service, &target, false, no);
                assert!(output.contains("Nothing changed"), "{output}");
                assert!(!target.exists());
            }
            let output = install(&service, &target, false, "y\n");
            let path = target.join(service.file_name());
            assert_eq!(files(&target), std::slice::from_ref(&path));
            let written = std::fs::read_to_string(&path).unwrap();
            assert_eq!(written, service.text().unwrap());
            assert!(
                output.starts_with(&format!("{}\n\n{written}", path.display())),
                "{output}"
            );
            // A second time there is nothing to ask.
            assert!(install(&service, &target, false, "").contains("there already"));

            std::fs::write(&path, "mine").unwrap();
            assert!(install(&service, &target, false, "n\n").contains("Replace the file"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        }
    }

    #[test]
    fn a_unit_starts_the_vault_and_starts_it_again() {
        let mut service = service(System::Systemd, "/home/me/My \"100%\" $vault");
        let unit = service.text().unwrap();
        assert!(
            unit.contains(
                "\nExecStart=\"/opt/thock/libexec/thock-editor\" \"--headless\" \
                 \"/home/me/My \\\"100%%\\\" $$vault\"\n"
            ),
            "{unit}"
        );
        assert!(unit.contains("\nRestart=on-failure\n"));
        assert!(unit.contains("\nWantedBy=default.target\n"));
        let name = service.file_name();
        assert!(name.starts_with("thock-my--100----vault-"), "{name}");
        assert!(name.ends_with(".service"), "{name}");

        service.user_data_dir = Some("/data".into());
        assert!(
            service
                .text()
                .unwrap()
                .contains("\"--user-data-dir\" \"/data\" \"--headless\"")
        );
    }

    #[test]
    fn a_launch_agent_starts_the_vault_and_starts_it_again() {
        let plist = service(System::Launchd, "/Users/me/Notes & <more>")
            .text()
            .unwrap();
        for part in [
            "<string>--headless</string>",
            "<string>/Users/me/Notes &amp; &lt;more&gt;</string>",
            "<key>RunAtLoad</key>\n    <true/>",
            "<key>SuccessfulExit</key>\n        <false/>",
        ] {
            assert!(plist.contains(part), "{part} is not in {plist}");
        }
    }

    #[test]
    fn two_vaults_with_one_name_have_two_services() {
        let name = |folder| service(System::Systemd, folder).file_name();
        assert_ne!(name("/home/me/vault"), name("/mnt/vault"));
        assert_eq!(name("/home/me/vault"), name("/home/me/vault"));
    }

    #[test]
    fn a_folder_that_would_break_the_file_is_refused() {
        let service = service(System::Systemd, "/home/me/vault\nExecStartPre=/bin/other");
        assert!(service.text().is_err());
    }

    #[test]
    fn only_a_vault_gets_a_service() {
        let folder = tempfile::tempdir().unwrap();
        let error = Service::new(folder.path(), None).err().unwrap().to_string();
        assert!(error.contains("not a Thock vault"), "{error}");
    }

    /// The file, then the keys, each asked for.
    #[cfg(unix)]
    #[gpui::test]
    async fn installing_offers_the_keys_too(cx: &mut gpui::TestAppContext) {
        use crate::vault_secrets::tests::{log_out, vault};
        let folder = vault(cx).await;
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("services");
        let secrets = SecretsFile::new(home.path());
        let service = Service {
            folder: folder.path().into(),
            ..service(System::Systemd, "")
        };
        let run = async |dry_run, mut answers: &[u8]| {
            let mut output = Vec::new();
            service
                .install(
                    &target,
                    &secrets,
                    dry_run,
                    &mut answers,
                    &mut output,
                    &cx.to_async(),
                )
                .await
                .unwrap();
            String::from_utf8(output).unwrap()
        };

        let output = run(true, b"y\ny\n").await;
        assert!(output.contains("ExecStart="), "{output}");
        assert!(output.contains("the vault key"), "{output}");
        assert_eq!(files(home.path()), Vec::<PathBuf>::new());

        // Without the service there is nothing to copy them for.
        let output = run(false, b"n\ny\n").await;
        assert!(!output.contains("the vault key"), "{output}");
        assert_eq!(files(home.path()), Vec::<PathBuf>::new());

        let output = run(false, b"y\ny\n").await;
        assert!(output.contains("Copied 5"), "{output}");
        assert!(output.contains("systemctl --user enable"), "{output}");
        let copy_keys = output.find("thock service copy-keys").unwrap();
        assert!(copy_keys < output.find("connect-computer").unwrap());
        assert!(
            output.contains("window goes on reading the keychain"),
            "{output}"
        );
        assert_eq!(files(&target).len(), 1);
        assert!(secrets.path().exists());

        // With nobody logged in the service is installed all the same.
        std::fs::remove_dir_all(&target).unwrap();
        cx.update(log_out);
        let output = run(false, b"y\ny\n").await;
        assert!(output.contains("keychain can't be read here"), "{output}");
        assert!(output.contains("thock service copy-keys"), "{output}");
        assert!(output.contains("systemctl --user enable"), "{output}");
        assert_eq!(files(&target).len(), 1);
    }
}
