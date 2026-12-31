//! Where Thock without a screen keeps its keys and sign-ins (spec
//! `thock/specs/v65-vault-owner.md` §9.6, §12): one file that only its user
//! can read, because a service that starts with nobody logged in can't unlock
//! the keychain. It takes the keychain's place for the whole app, so nothing
//! else knows the difference.
//!
//! Nothing here ever makes the file, or its folder, readable for others, and a
//! file that is gets refused: someone may have read it already.

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use credentials_provider::CredentialsProvider;
use futures::FutureExt as _;
use gpui::{AppContext as _, AsyncApp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use util::ResultExt as _;

const FORMAT: u32 = 1;

/// The file's folder and name, under the app's config folder. The folder holds
/// nothing else, so that it can be closed to others.
const FOLDER: &str = "service";
const FILE: &str = "secrets.json";
const LOCK: &str = "secrets.lock";

/// What the file says. No `Debug`, so that it never ends up in a log.
#[derive(Serialize, Deserialize)]
struct Secrets {
    format: u32,
    /// By the address each would have in the keychain.
    #[serde(default)]
    secrets: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    username: String,
    /// Base64, as not every secret is text.
    secret: String,
}

/// The file of secrets, as the app's [`CredentialsProvider`].
#[derive(Debug, Clone)]
pub struct SecretsFile {
    path: PathBuf,
}

impl SecretsFile {
    /// The one under the app's config folder `config`.
    pub fn new(config: &Path) -> Self {
        Self {
            path: config.join(FOLDER).join(FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fails when the file is there and can't be used, with a sentence.
    pub fn check(&self) -> Result<()> {
        self.load().map(|_| ())
    }

    fn folder(&self) -> Result<&Path> {
        self.path.parent().context("the file has no folder")
    }

    /// `None` when there is no file yet.
    fn load(&self) -> Result<Option<Secrets>> {
        let folder = self.folder()?;
        match std::fs::symlink_metadata(folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("looking at {}", folder.display()));
            }
            Ok(metadata) => ensure!(
                metadata.is_dir(),
                "{} is not a folder, so Thock keeps no keys there.",
                folder.display()
            ),
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let mut file = match options.open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("opening {}", self.path.display()));
            }
        };
        // Asked of the open file, so that it can't be another one by the time
        // it is read.
        check_is_private(&file, &self.path)?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .with_context(|| format!("reading {}", self.path.display()))?;
        // The parser's own message can quote what it found.
        let Ok(secrets) = serde_json::from_str::<Secrets>(&text) else {
            bail!(
                "{} is damaged, so Thock can't read its keys. Put back a copy of it, or delete \
                 it and connect everything again.",
                self.path.display()
            );
        };
        ensure!(
            secrets.format == FORMAT,
            "{} was written by a newer Thock. Update Thock on this computer.",
            self.path.display()
        );
        Ok(Some(secrets))
    }

    /// Changes what the file holds, one process at a time. `change` says
    /// whether it did anything.
    fn change(&self, change: impl FnOnce(&mut BTreeMap<String, Entry>) -> bool) -> Result<()> {
        let folder = self.folder()?;
        make_private_folder(folder)?;
        let lock = folder.join(LOCK);
        let lock = private_file(OpenOptions::new().write(true).create(true).truncate(false))
            .open(&lock)
            .with_context(|| format!("opening {}", lock.display()))?;
        lock.lock().context("waiting for another Thock")?;
        remove_unfinished(folder).log_err();

        let known = self.load()?;
        let is_new = known.is_none();
        let mut secrets = known.unwrap_or(Secrets {
            format: FORMAT,
            secrets: BTreeMap::new(),
        });
        if !change(&mut secrets.secrets) {
            return Ok(());
        }
        let mut text = serde_json::to_string_pretty(&secrets)?;
        text.push('\n');
        self.replace(folder, &text)
            .with_context(|| format!("writing {}", self.path.display()))?;
        if is_new {
            log::warn!(
                "Thock: without a screen there is no keychain to use, so this computer's keys \
                 and sign-ins are kept in {}. Only you can read it, and whoever can read your \
                 files can read the vault and act as its owner.",
                self.path.display()
            );
        }
        Ok(())
    }

    /// Puts a new file in place of the old one, so that a crash leaves one of
    /// the two whole.
    fn replace(&self, folder: &Path, text: &str) -> Result<()> {
        let new = folder.join(format!(
            ".{FILE}.{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        let written = (|| {
            let mut file =
                private_file(OpenOptions::new().write(true).create_new(true)).open(&new)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&new, &self.path)?;
            // The new name has to last too: some of what is written here, like
            // a key, exists nowhere else.
            File::open(folder)?.sync_all()
        })();
        if written.is_err() {
            std::fs::remove_file(&new).ok();
        }
        written?;
        Ok(())
    }

    pub(crate) fn read(&self, url: &str) -> Result<Option<(String, Vec<u8>)>> {
        let Some(entry) = self
            .load()?
            .and_then(|mut secrets| secrets.secrets.remove(url))
        else {
            return Ok(None);
        };
        let Ok(secret) = base64::engine::general_purpose::STANDARD.decode(entry.secret) else {
            bail!("a key in {} is damaged", self.path.display());
        };
        Ok(Some((entry.username, secret)))
    }

    pub(crate) fn write(&self, url: String, username: String, secret: &[u8]) -> Result<()> {
        let secret = base64::engine::general_purpose::STANDARD.encode(secret);
        self.change(|secrets| {
            secrets.insert(url, Entry { username, secret });
            true
        })
    }

    pub(crate) fn delete(&self, url: &str) -> Result<()> {
        if self.load()?.is_none() {
            return Ok(());
        }
        self.change(|secrets| secrets.remove(url).is_some())
    }
}

/// Removes what a process that died while writing left: every secret is in it.
/// Only for whoever has the lock.
fn remove_unfinished(folder: &Path) -> Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&format!(".{FILE}.")) {
            std::fs::remove_file(entry.path())
                .with_context(|| format!("removing {}", entry.path().display()))?;
        }
    }
    Ok(())
}

impl CredentialsProvider for SecretsFile {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let (this, url) = (self.clone(), url.to_string());
        cx.background_spawn(async move { this.read(&url) })
            .boxed_local()
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        let (this, url) = (self.clone(), url.to_string());
        let (username, secret) = (username.to_string(), password.to_vec());
        cx.background_spawn(async move { this.write(url, username, &secret) })
            .boxed_local()
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        let (this, url) = (self.clone(), url.to_string());
        cx.background_spawn(async move { this.delete(&url) })
            .boxed_local()
    }
}

/// Options for a file that is nobody else's from the moment it exists.
fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

#[cfg(unix)]
fn mode_of(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o777
}

fn check_is_private(file: &File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "{} is not a file.", path.display());
    #[cfg(unix)]
    ensure!(
        mode_of(&metadata) & 0o077 == 0,
        "{0} can be read by others on this computer, so Thock doesn't use the keys in it. Close \
         it with: chmod 600 '{0}'",
        path.display()
    );
    Ok(())
}

/// Makes `folder` one that only its user can look into. One that others could
/// look into is closed; the files in it are checked on their own.
pub(crate) fn make_private_folder(folder: &Path) -> Result<()> {
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("making {}", parent.display()))?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("making {}", folder.display()));
        }
        _ => {}
    }
    let metadata = std::fs::symlink_metadata(folder)?;
    ensure!(
        metadata.is_dir(),
        "{} is not a folder, so Thock can't use it.",
        folder.display()
    );
    #[cfg(unix)]
    if mode_of(&metadata) & 0o077 != 0 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("closing {} to others", folder.display()))?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::os::unix::fs::PermissionsExt as _;

    fn mode(path: &Path) -> u32 {
        mode_of(&std::fs::symlink_metadata(path).unwrap())
    }

    #[gpui::test]
    async fn secrets_are_kept_in_a_file_only_their_user_can_read(cx: &mut TestAppContext) {
        let config = tempfile::tempdir().unwrap();
        // As most config folders are.
        std::fs::set_permissions(config.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = SecretsFile::new(config.path());
        file.check().unwrap();
        let cx = cx.to_async();
        assert_eq!(file.read_credentials("a", &cx).await.unwrap(), None);
        file.delete_credentials("a", &cx).await.unwrap();
        assert!(!file.path().exists());

        let secret = [0, 159, 146, 150];
        file.write_credentials("a", "me@example.com", &secret, &cx)
            .await
            .unwrap();
        file.write_credentials("b", "other", b"text", &cx)
            .await
            .unwrap();
        let folder = file.path().parent().unwrap();
        assert_eq!(mode(folder), 0o700);
        for entry in std::fs::read_dir(folder).unwrap() {
            assert_eq!(mode(&entry.unwrap().path()), 0o600);
        }
        // The config folder itself is as the person had it.
        assert_eq!(mode(config.path()), 0o755);

        // Another start of the app finds them.
        let file = SecretsFile::new(config.path());
        assert_eq!(
            file.read_credentials("a", &cx).await.unwrap(),
            Some(("me@example.com".to_string(), secret.to_vec()))
        );
        file.delete_credentials("a", &cx).await.unwrap();
        assert_eq!(file.read_credentials("a", &cx).await.unwrap(), None);
        assert!(file.read_credentials("b", &cx).await.unwrap().is_some());
        assert_eq!(mode(file.path()), 0o600);
    }

    /// The mode is there from the first moment, not put right afterwards.
    #[test]
    fn a_new_file_is_private_before_anything_is_written() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new");
        let file = private_file(OpenOptions::new().write(true).create_new(true))
            .open(&path)
            .unwrap();
        assert_eq!(mode_of(&file.metadata().unwrap()), 0o600);
    }

    #[test]
    fn a_file_others_can_read_is_refused() {
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        file.write("a".into(), "me".into(), b"secret").unwrap();
        for open in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(open)).unwrap();
            let before = std::fs::read(file.path()).unwrap();
            let error = format!("{:#}", file.read("a").unwrap_err());
            assert!(error.contains("can be read by others"), "{error}");
            assert!(error.contains("chmod 600"), "{error}");
            assert!(file.check().is_err());
            assert!(file.write("b".into(), "me".into(), b"x").is_err());
            assert!(file.delete("a").is_err());
            assert_eq!(std::fs::read(file.path()).unwrap(), before);
            assert_eq!(mode(file.path()), open);
        }
    }

    #[test]
    fn a_link_in_its_place_is_refused() {
        let config = tempfile::tempdir().unwrap();
        let elsewhere = config.path().join("elsewhere");
        std::fs::write(&elsewhere, "{\"format\":1}").unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
        let file = SecretsFile::new(config.path());
        make_private_folder(file.path().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, file.path()).unwrap();
        assert!(file.check().is_err());
    }

    #[test]
    fn what_a_crash_left_is_removed() {
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        file.write("a".into(), "me".into(), b"secret").unwrap();
        let folder = file.path().parent().unwrap();
        let left = folder.join(".secrets.json.0123456789abcdef");
        std::fs::copy(file.path(), &left).unwrap();
        std::fs::write(folder.join("mine.txt"), "mine").unwrap();
        file.write("b".into(), "me".into(), b"secret").unwrap();
        assert!(!left.exists());
        assert!(folder.join("mine.txt").exists());
        assert!(file.read("a").unwrap().is_some());

        std::fs::copy(file.path(), &left).unwrap();
        file.delete("a").unwrap();
        assert!(!left.exists());
    }

    /// Writing over it would lose the only copy of a key.
    #[test]
    fn a_damaged_file_is_never_written_over() {
        let config = tempfile::tempdir().unwrap();
        let file = SecretsFile::new(config.path());
        file.write("a".into(), "me".into(), b"secret").unwrap();
        std::fs::write(file.path(), "{\"format\":1,\"secrets\":{\"a\":\"c2VjcmV0").unwrap();
        let error = format!(
            "{:#}",
            file.write("b".into(), "me".into(), b"x").unwrap_err()
        );
        assert!(error.contains("damaged"), "{error}");
        assert!(!error.contains("c2VjcmV0"), "{error}");
        assert!(
            std::fs::read_to_string(file.path())
                .unwrap()
                .contains("c2VjcmV0")
        );

        std::fs::write(file.path(), "{\"format\":2,\"secrets\":{}}").unwrap();
        let error = format!("{:#}", file.read("a").unwrap_err());
        assert!(error.contains("newer Thock"), "{error}");
    }
}
