//! Which secrets the app keeps for a vault, and copying them from the keychain
//! to where a Thock without a screen reads them (`secrets_file.rs`).

use anyhow::{Context as _, Result, anyhow};
use futures::FutureExt as _;
use gpui::{App, AppContext as _, AsyncApp};
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;
use util::ResultExt as _;

use crate::computer_service::COMPUTERS_FILE;
use crate::editor_sync::taking;
use crate::handover::{self, OFFER_FILE};
use crate::owner_sync::{CHANGES_FILE, INDEX_FILE, vault_id_in};
use crate::secrets_file::SecretsFile;
use crate::vault_sync::STATE_FILE;
use crate::{
    agent_credential, computer_service, editor_sync, google_auth, headless, plus, readwise_service,
    vault_role, vault_sync,
};

/// The keychain may first ask for its password on the screen.
const KEYCHAIN_TIME: Duration = Duration::from_secs(60);

/// A secret the app reads, if it is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeptSecret {
    /// What it is, for the person.
    pub what: &'static str,
    /// The name it is kept under.
    pub url: String,
}

impl KeptSecret {
    pub fn new(what: &'static str, url: impl Into<String>) -> Self {
        Self {
            what,
            url: url.into(),
        }
    }
}

/// Every secret the app reads for the vault in `root`. The code that reads one
/// says where it is; a new kind of secret is added here.
///
/// A copy needs few of them: the owner has the rest and does what they are
/// for.
pub(crate) fn secrets_of(root: &Path) -> Result<Vec<KeptSecret>> {
    let read = |file: &str| match std::fs::read_to_string(root.join(file)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {file}")),
    };
    let taking = read(taking::TAKING_FILE)?;
    let taking = taking
        .map(|taking| taking::kept_secret(&taking))
        .transpose()?;
    if let Some(state) = read(STATE_FILE)?.filter(|state| vault_role::is_a_copy(state)) {
        let agent = agent_credential::copied_vault_id(&state);
        return Ok(std::iter::once(editor_sync::kept_secret(&state)?)
            .chain(agent.map(|id| agent_credential::kept_own(&id)))
            .chain(taking)
            .collect());
    }
    let mut secrets = vec![vault_sync::kept_secret(), plus::kept_secret()];
    secrets.extend(taking);
    if let Some(config) = read(COMPUTERS_FILE)? {
        secrets.extend(computer_service::kept_secrets(&config)?);
    }
    secrets.extend(google_auth::kept_secrets());
    secrets.push(readwise_service::kept_secret());
    if let Some(offer) = read(OFFER_FILE)? {
        secrets.push(handover::kept_secret(&offer)?);
    }
    // A vault that was a copy keeps the agent credential it had.
    for record in [INDEX_FILE, CHANGES_FILE] {
        if let Some(id) = read(record)?.as_deref().and_then(vault_id_in) {
            secrets.push(agent_credential::kept_own(&id));
            break;
        }
    }
    Ok(secrets)
}

/// Deletes the secret under `url` from where this Thock keeps its secrets. A
/// window also deletes the same secret from the file of a service on this
/// computer, which has it after [`copy`]. A service can't reach the keychain.
pub(crate) async fn delete(url: &str, cx: &AsyncApp) -> Result<()> {
    let provider = cx.update(|cx| zed_credentials_provider::global(cx));
    let Some((_, secret)) = provider.read_credentials(url, cx).await? else {
        // A Mac says the same when its question is dismissed, and doesn't ask
        // before it deletes. It calls it an error when there was nothing.
        if let Err(error) = provider.delete_credentials(url, cx).await {
            log::debug!("Thock: no secret to delete: {error:#}");
        }
        return Ok(());
    };
    // First, as only the keychain tells which one is meant: the service can
    // have another one under the same name, which exists nowhere else.
    if let Some(file) = cx.update(|cx| file_of_a_service(cx)) {
        let url = url.to_string();
        cx.background_spawn(async move {
            match file.read(&url)? {
                Some((_, there)) if there == secret => file.delete(&url),
                _ => Ok(()),
            }
        })
        .await
        .context("deleting a key from the service's file")
        .log_err();
    }
    provider.delete_credentials(url, cx).await
}

/// Tests must not look into the file of whoever runs them.
#[cfg(test)]
pub(crate) struct ServicesFile(pub SecretsFile);

#[cfg(test)]
impl gpui::Global for ServicesFile {}

/// Where a service on this computer keeps its secrets, for a window.
fn file_of_a_service(cx: &App) -> Option<SecretsFile> {
    if headless::is_headless(cx) {
        return None;
    }
    #[cfg(test)]
    let file = cx.try_global::<ServicesFile>().map(|file| file.0.clone());
    #[cfg(not(test))]
    let file = Some(SecretsFile::new(paths::config_dir()));
    file
}

struct Found {
    secret: KeptSecret,
    username: String,
    value: Vec<u8>,
    is_there: bool,
}

/// Names what the keychain has for the vault in `root`, asks, and copies it
/// into `file`. Fails with a sentence when either can't be read.
pub(crate) async fn copy(
    root: &Path,
    file: &SecretsFile,
    dry_run: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
    cx: &AsyncApp,
) -> Result<()> {
    let secrets = secrets_of(root)?;
    file.check()?;
    writeln!(
        output,
        "Looking in the keychain for this vault's keys and sign-ins. If it asks for its \
         password, answer on this computer's screen."
    )?;
    output.flush()?;
    let in_keychain = futures::select_biased! {
        found = read_keychain(secrets, cx).fuse() => found,
        _ = cx.background_executor().timer(KEYCHAIN_TIME).fuse() => {
            Err(anyhow!("it did not answer"))
        }
    }
    .context("The keychain can't be read here, so nothing was copied")?;

    let mut found = Vec::new();
    for (secret, username, value) in in_keychain {
        let there = file.read(&secret.url)?;
        if there
            .as_ref()
            .is_some_and(|(there_name, there)| *there_name == username && *there == value)
        {
            writeln!(output, "  {}: copied already", secret.what)?;
            continue;
        }
        let is_there = there.is_some();
        let note = if is_there {
            ": the service has another one"
        } else {
            ""
        };
        writeln!(output, "  {}{note}", secret.what)?;
        found.push(Found {
            secret,
            username,
            value,
            is_there,
        });
    }
    if found.is_empty() {
        writeln!(output, "There is nothing to copy.\n")?;
        return Ok(());
    }
    writeln!(
        output,
        "They would be copied to {}, which only you can read. The keychain keeps its own.",
        file.path().display()
    )?;
    if dry_run {
        writeln!(output, "(dry run: nothing changed)\n")?;
        return Ok(());
    }

    let (there, new): (Vec<_>, Vec<_>) = found.into_iter().partition(|found| found.is_there);
    let mut copied = 0;
    for (found, question) in [
        (new, "Copy the ones the service doesn't have?"),
        (there, "Replace the ones it has with the keychain's?"),
    ] {
        if found.is_empty() || !agrees(question, input, output)? {
            continue;
        }
        for one in found {
            file.write(one.secret.url, one.username, &one.value)?;
            copied += 1;
        }
    }
    if copied == 0 {
        writeln!(output, "Nothing was copied.\n")?;
    } else {
        writeln!(
            output,
            "Copied {copied}. A service that runs already reads them when it is restarted.\n"
        )?;
    }
    Ok(())
}

async fn read_keychain(
    secrets: Vec<KeptSecret>,
    cx: &AsyncApp,
) -> Result<Vec<(KeptSecret, String, Vec<u8>)>> {
    let keychain = cx.update(|cx| zed_credentials_provider::global(cx));
    let mut found = Vec::new();
    for secret in secrets {
        if let Some((username, value)) = keychain.read_credentials(&secret.url, cx).await? {
            found.push((secret, username, value));
        }
    }
    Ok(found)
}

/// Asks a question that is answered with no unless the person says yes.
pub(crate) fn agrees(
    question: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<bool> {
    write!(output, "{question} [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use crate::computer_service::tests::MemoryKeychain;
    use credentials_provider::CredentialsProvider;
    use gpui::{App, TestAppContext};
    use std::future::Future;
    use std::os::unix::fs::PermissionsExt as _;
    use std::pin::Pin;
    use std::sync::Arc;
    use zed_credentials_provider::ZedCredentialsProvider;

    const VAULT_KEY: &str = "https://plus.thethock.com/vault-key";
    const PLUS: &str = "https://plus.thethock.com/credential";
    const LISTENER: &str = "https://thethock.com/computer-link/abc";
    const COPY: &str = "https://thethock.com/computer-copy/def";
    const GOOGLE: &str = "https://thock.local/google";
    const READWISE: &str = "https://readwise.io";

    /// A vault that other computers edit, and a keychain with all it can have.
    pub(crate) async fn vault(cx: &mut TestAppContext) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join(".thock/sync")).unwrap();
        std::fs::write(folder.path().join(".thock/config.toml"), "schema = 1\n").unwrap();
        std::fs::write(folder.path().join(COMPUTERS_FILE), "identity = \"abc\"\n").unwrap();
        let keychain = MemoryKeychain::default();
        for url in [
            VAULT_KEY,
            PLUS,
            LISTENER,
            COPY,
            GOOGLE,
            READWISE,
            "https://other",
        ] {
            keychain
                .write_credentials(
                    url,
                    "",
                    format!("value of {url}").as_bytes(),
                    &cx.to_async(),
                )
                .await
                .unwrap();
        }
        cx.update(|cx| cx.set_global(ZedCredentialsProvider(Arc::new(keychain))));
        folder
    }

    async fn run(
        vault: &Path,
        file: &SecretsFile,
        dry_run: bool,
        answers: &str,
        cx: &mut TestAppContext,
    ) -> (Result<()>, String) {
        let mut output = Vec::new();
        let mut input = answers.as_bytes();
        let result = copy(
            vault,
            file,
            dry_run,
            &mut input,
            &mut output,
            &cx.to_async(),
        )
        .await;
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("value of"), "{output}");
        (result, output)
    }

    fn value(file: &SecretsFile, url: &str) -> Option<String> {
        let (_, value) = file.read(url).unwrap()?;
        Some(String::from_utf8(value).unwrap())
    }

    #[gpui::test]
    async fn everything_the_vault_has_is_copied(cx: &mut TestAppContext) {
        let vault = vault(cx).await;
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());

        for (dry_run, answers) in [(true, "y\ny\n"), (false, "n\n"), (false, "")] {
            let (result, output) = run(vault.path(), &file, dry_run, answers, cx).await;
            result.unwrap();
            for what in [
                "the vault key",
                "Thock Plus",
                "other computers",
                "Google",
                "Readwise",
            ] {
                assert!(output.contains(what), "{what} is not in {output}");
            }
            assert!(output.contains("The keychain keeps its own"), "{output}");
            assert_eq!(std::fs::read_dir(config.path()).unwrap().count(), 0);
        }

        let (result, output) = run(vault.path(), &file, false, "y\n", cx).await;
        result.unwrap();
        assert!(output.contains("Copied 5"), "{output}");
        for url in [VAULT_KEY, PLUS, LISTENER, GOOGLE, READWISE] {
            assert_eq!(value(&file, url), Some(format!("value of {url}")));
        }
        // Another vault's, and another app's.
        for url in [COPY, "https://other"] {
            assert_eq!(value(&file, url), None);
        }
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let (result, output) = run(vault.path(), &file, false, "y\n", cx).await;
        result.unwrap();
        assert!(output.contains("nothing to copy"), "{output}");
    }

    #[gpui::test]
    async fn what_the_service_has_is_replaced_only_when_asked(cx: &mut TestAppContext) {
        let vault = vault(cx).await;
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        file.write(GOOGLE.into(), String::new(), b"newer").unwrap();

        let (result, output) = run(vault.path(), &file, false, "y\nn\n", cx).await;
        result.unwrap();
        assert!(output.contains("the service has another one"), "{output}");
        assert!(output.contains("Copied 4"), "{output}");
        assert_eq!(value(&file, GOOGLE).as_deref(), Some("newer"));

        let (result, output) = run(vault.path(), &file, false, "y\n", cx).await;
        result.unwrap();
        assert!(output.contains("Copied 1"), "{output}");
        assert_eq!(value(&file, GOOGLE), Some(format!("value of {GOOGLE}")));
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// The owner does what the others are for, and the key to it is what this
    /// computer needs.
    #[gpui::test]
    async fn a_copy_takes_its_own_key(cx: &mut TestAppContext) {
        let vault = vault(cx).await;
        let state = serde_json::json!({
            "schema": 1, "role": "editor", "owner_name": "home-server", "vault_id": "the-vault",
            "epoch": 1, "name": "work-laptop", "secret_entry": "def",
            "contact": {
                "name": "home-server", "fingerprint": "00", "port": 7558, "addresses": [],
            },
        });
        std::fs::write(vault.path().join(STATE_FILE), state.to_string()).unwrap();
        let agent = agent_credential::kept_own("the-vault").url;
        let keychain = cx.update(|cx| zed_credentials_provider::global(cx));
        keychain
            .write_credentials(
                &agent,
                "",
                format!("value of {agent}").as_bytes(),
                &cx.to_async(),
            )
            .await
            .unwrap();
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        let (result, output) = run(vault.path(), &file, false, "y\n", cx).await;
        result.unwrap();
        assert!(output.contains("key to the vault's owner"), "{output}");
        assert!(value(&file, COPY).is_some());
        assert_eq!(value(&file, &agent), Some(format!("value of {agent}")));
        for url in [VAULT_KEY, PLUS, LISTENER, GOOGLE, READWISE] {
            assert_eq!(value(&file, url), None);
        }
    }

    /// While the vault is on offer, what this computer will know the new owner
    /// by is only named there.
    #[gpui::test]
    async fn the_key_of_an_open_offer_is_copied(cx: &mut TestAppContext) {
        let vault = vault(cx).await;
        let offer = serde_json::json!({
            "id": "an-offer", "to": "work-laptop", "vault_id": "the-vault", "epoch": 2, "head": 1,
            "check": "", "name": "home-server", "secret_entry": "def", "secrets": [],
            "contact": {
                "name": "work-laptop", "fingerprint": "00", "port": 7558, "addresses": [],
            },
        });
        std::fs::write(vault.path().join(OFFER_FILE), offer.to_string()).unwrap();
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        let (result, output) = run(vault.path(), &file, false, "y\n", cx).await;
        result.unwrap();
        assert!(output.contains("Copied 6"), "{output}");
        assert_eq!(value(&file, COPY), Some(format!("value of {COPY}")));
    }

    /// The keychain of a computer nobody is logged in to.
    struct NoSession;

    impl CredentialsProvider for NoSession {
        fn read_credentials<'a>(
            &'a self,
            _: &'a str,
            _: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
            Box::pin(async { Err(anyhow!("no session")) })
        }

        fn write_credentials<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: &'a [u8],
            _: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
            Box::pin(async { Err(anyhow!("no session")) })
        }

        fn delete_credentials<'a>(
            &'a self,
            _: &'a str,
            _: &'a AsyncApp,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
            Box::pin(async { Err(anyhow!("no session")) })
        }
    }

    pub(crate) fn log_out(cx: &mut App) {
        cx.set_global(ZedCredentialsProvider(Arc::new(NoSession)));
    }

    #[gpui::test]
    async fn a_keychain_that_cannot_be_read_is_an_error(cx: &mut TestAppContext) {
        let vault = vault(cx).await;
        cx.update(log_out);
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        let (result, _) = run(vault.path(), &file, false, "y\n", cx).await;
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("The keychain can't be read here"), "{error}");
        assert!(!file.path().exists());
    }
}
