//! How sync changes a file of the vault (spec `v65-vault-owner.md` §8.6), and
//! the log of what it applied (§6.1).
//!
//! [`change_file`] is the one door: it never touches a file whose editor holds
//! unsaved text, and it writes through the editor when there is one. A text
//! file nobody has open is opened for the length of the change, without a
//! window, so that a person who opens it meanwhile gets the very buffer that
//! is being changed and has no old text to type over.

use anyhow::{Context as _, Result};
use chrono::{DateTime, TimeDelta, Utc};
use fs::{Fs, MTime, RemoveOptions, RenameOptions};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Entity};
use language::{Buffer, DiskState, LineEnding};
use project::Project;
use sha2::{Digest as _, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thock_sync_core::{AppliedLog, AppliedRecord, Operation};
use util::ResultExt as _;

/// What the owner did lately with changes that arrived, one JSON line each.
pub const APPLIED_LOG_FILE: &str = ".thock/sync/applied.jsonl";
const APPLIED_LOG_DAYS: i64 = 30;

/// How long the keys must rest before a note is saved for its writer, and how
/// often that is looked for before giving up: thirty seconds in all.
pub const TYPING_PAUSE: Duration = Duration::from_secs(2);
pub const TYPING_PAUSE_CHECKS: usize = 15;

/// A text file above this is not opened just to be replaced.
const OPENED_TEXT_LIMIT: u64 = 8 * 1024 * 1024;
/// How often a change starts over because the buffer moved, without unsaved
/// text, while the file was being read.
const CHANGE_ATTEMPTS: usize = 5;

/// What [`change_file`] does to the file at its path.
#[derive(Debug)]
pub enum FileChange {
    /// The file becomes these bytes, and is created when it is expected to be
    /// missing.
    Write(Vec<u8>),
    /// As `Write`, with the bytes already in a file on the same volume, which
    /// is moved into place. It is left alone unless the outcome is `Done`.
    MoveIn(PathBuf),
    Delete,
    /// The file is renamed to this path, where nothing may be.
    MoveTo(PathBuf),
}

/// How [`change_file`] ended. Anything but `Done` means nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum FileChangeOutcome {
    Done,
    /// The file is open with unsaved text.
    Busy,
    /// The file no longer holds the expected content. Read it and decide again.
    Unexpected,
}

/// Changes the file at the absolute `path`, if it still holds the content
/// whose hash is `expected` (`None`: if there is no file) and no editor holds
/// unsaved text for it. The check and the edit of an open buffer are one
/// synchronous step, so no keystroke falls between them; what is typed while
/// the disk is being written stays in the buffer as unsaved text on top of the
/// new content.
///
/// `Done` means that the change outlasts a power cut, so it may be recorded:
/// a record of a change that did not last would pass the older content off as
/// a new edit on every computer.
pub async fn change_file(
    project: &Entity<Project>,
    path: &Path,
    expected: Option<&str>,
    change: FileChange,
    cx: &mut AsyncApp,
) -> Result<FileChangeOutcome> {
    if cx.update(|cx| has_unsaved_text(project, path, cx)) {
        return Ok(FileChangeOutcome::Busy);
    }
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let mut touched = vec![path.to_path_buf()];
    if let FileChange::MoveTo(destination) = &change {
        touched.push(destination.clone());
    }
    let new_folders = missing_folders(&fs, touched.last().map_or(path, PathBuf::as_path)).await;
    let outcome = change_now(project, &fs, path, expected, change, cx).await?;
    if outcome == FileChangeOutcome::Done {
        // A new folder's own name is kept by the folder it is in.
        for path in touched.iter().chain(&new_folders) {
            fs.sync_to_disk(path)
                .await
                .with_context(|| format!("{} couldn't be kept on the disk", path.display()))?;
        }
    }
    Ok(outcome)
}

/// The folders `path` needs that aren't there yet, the innermost first.
async fn missing_folders(fs: &Arc<dyn Fs>, path: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    for folder in path.ancestors().skip(1) {
        if fs.is_dir(folder).await {
            break;
        }
        missing.push(folder.to_path_buf());
    }
    missing
}

/// [`change_file`], which may be undone by a power cut.
async fn change_now(
    project: &Entity<Project>,
    fs: &Arc<dyn Fs>,
    path: &Path,
    expected: Option<&str>,
    change: FileChange,
    cx: &mut AsyncApp,
) -> Result<FileChangeOutcome> {
    match change {
        FileChange::Write(content) => {
            let staged = staged_path(path)?;
            let outcome = async {
                // Durably, because a file system may keep the rename and not
                // yet the bytes, which leaves an empty note.
                fs.append_durably(&staged, &content).await?;
                let text = NewText::from_bytes(content);
                move_in(project, fs, path, expected, &staged, text, cx).await
            }
            .await;
            if !matches!(outcome, Ok(FileChangeOutcome::Done)) {
                let options = RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                };
                fs.remove_file(&staged, options).await.log_err();
            }
            outcome
        }
        FileChange::MoveIn(staged) => {
            let size = fs
                .metadata(&staged)
                .await?
                .with_context(|| format!("{} is missing", staged.display()))?
                .len;
            let is_open = cx.update(|cx| open_buffer(project, path, cx)).is_some();
            let text = if is_open || size <= OPENED_TEXT_LIMIT {
                NewText::from_bytes(fs.load_bytes(&staged).await?)
            } else {
                None
            };
            move_in(project, fs, path, expected, &staged, text, cx).await
        }
        FileChange::Delete => {
            let options = RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            };
            let delete = fs.remove_file(path, options);
            change_on_disk(project, fs, path, expected, delete, cx).await
        }
        FileChange::MoveTo(destination) => {
            let rename = fs.rename(
                path,
                &destination,
                RenameOptions {
                    overwrite: false,
                    ignore_if_exists: false,
                    create_parents: true,
                },
            );
            change_on_disk(project, fs, path, expected, rename, cx).await
        }
    }
}

/// Whether the file at the absolute `path` is open with text that is not on
/// disk.
pub fn has_unsaved_text(project: &Entity<Project>, path: &Path, cx: &App) -> bool {
    open_buffer(project, path, cx).is_some_and(|buffer| buffer.read(cx).is_dirty())
}

/// Waits for the person to stop typing in the file at the absolute `path` and
/// saves it as autosave would. `false` when it still holds unsaved text:
/// `checks_left` ran out, or it is in a state autosave leaves to the person
/// (the file changed or vanished under the unsaved text). Returns at once when
/// there is nothing unsaved. `checks_left` starts at [`TYPING_PAUSE_CHECKS`]
/// and is shared by every wait of one change.
pub async fn save_after_pause(
    project: &Entity<Project>,
    path: &Path,
    checks_left: &mut usize,
    cx: &mut AsyncApp,
) -> Result<bool> {
    loop {
        // Only a weak handle is kept while waiting: closing the note without
        // saving must let go of its text, not have it saved here.
        let waiting = cx.update(|cx| {
            let buffer = open_buffer(project, path, cx)?;
            let version = buffer
                .read(cx)
                .is_dirty()
                .then(|| buffer.read(cx).version())?;
            Some((buffer.downgrade(), version))
        });
        let Some((buffer, version)) = waiting else {
            return Ok(true);
        };
        let saves_itself = buffer.read_with(cx, |buffer, _| can_autosave(buffer));
        if *checks_left == 0 || !saves_itself.unwrap_or(true) {
            return Ok(false);
        }
        *checks_left -= 1;
        cx.background_executor().timer(TYPING_PAUSE).await;
        let save = cx.update(|cx| {
            let buffer = buffer.upgrade()?;
            let state = buffer.read(cx);
            (state.version() == version && state.is_dirty() && can_autosave(state))
                .then(|| project.update(cx, |project, cx| project.save_buffer(buffer, cx)))
        });
        if let Some(save) = save {
            save.await?;
        }
    }
}

pub(crate) fn open_buffer(
    project: &Entity<Project>,
    path: &Path,
    cx: &App,
) -> Option<Entity<Buffer>> {
    let project = project.read(cx);
    let path = project.project_path_for_absolute_path(path, cx)?;
    project.get_open_buffer(&path, cx)
}

/// What `workspace::ItemHandle::can_autosave` asks, for a buffer.
fn can_autosave(buffer: &Buffer) -> bool {
    !buffer.has_conflict()
        && buffer
            .file()
            .is_some_and(|file| matches!(file.disk_state(), DiskState::Present { .. }))
}

/// Where new content waits, beside the file it will replace so that the move
/// stays on one volume. Named like the files `Fs::atomic_write` leaves for a
/// moment, with no extension that syncs.
fn staged_path(path: &Path) -> Result<PathBuf> {
    let folder = path.parent().context("the file has no folder")?;
    let name = hex::encode(rand::random::<[u8; 8]>());
    Ok(folder.join(format!(".tmp{name}")))
}

async fn hash_on_disk(fs: &Arc<dyn Fs>, path: &Path, cx: &AsyncApp) -> Result<Option<String>> {
    let fs = fs.clone();
    let path = path.to_path_buf();
    cx.background_spawn(async move {
        if !fs.is_file(&path).await {
            return Ok(None);
        }
        Ok(Some(hash_file(&fs, &path).await?.0))
    })
    .await
}

/// The hash and size of the file at `path`, read in blocks, because a vault
/// can hold files of any size. Blocks its thread: call it in the background.
pub(crate) async fn hash_file(fs: &Arc<dyn Fs>, path: &Path) -> Result<(String, u64)> {
    let mut file = fs.open_sync(path).await?;
    let mut hasher = Sha256::new();
    let mut size = 0;
    let mut block = vec![0; 128 * 1024];
    loop {
        let read = match file.read(&mut block) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        hasher.update(block.get(..read).unwrap_or_default());
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

/// New content a buffer can show.
struct NewText {
    text: Arc<str>,
    has_bom: bool,
    size: u64,
}

impl NewText {
    fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        let size = bytes.len() as u64;
        let text = String::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'))?;
        let stripped = text.strip_prefix('\u{feff}');
        Some(Self {
            has_bom: stripped.is_some(),
            text: stripped.unwrap_or(&text).into(),
            size,
        })
    }
}

/// Moves `staged` to `path`, through the file's buffer when it can have one.
async fn move_in(
    project: &Entity<Project>,
    fs: &Arc<dyn Fs>,
    path: &Path,
    expected: Option<&str>,
    staged: &Path,
    text: Option<NewText>,
    cx: &mut AsyncApp,
) -> Result<FileChangeOutcome> {
    // Never over a file that should not be there, even one made just now.
    let options = RenameOptions {
        overwrite: expected.is_some(),
        ignore_if_exists: false,
        create_parents: true,
    };
    if let Some(text) = text
        && let Some(buffer) = buffer_to_change(project, path, text.size, cx).await
    {
        return move_in_through_buffer(
            project, fs, path, expected, staged, options, &text, &buffer, cx,
        )
        .await;
    }
    let rename = fs.rename(staged, path, options);
    change_on_disk(project, fs, path, expected, rename, cx).await
}

/// The buffer the file at `path` is changed through: the open one, or one
/// opened for this. `None` for a file outside the project, or one the editor
/// cannot open, which can therefore hold no unsaved text either.
async fn buffer_to_change(
    project: &Entity<Project>,
    path: &Path,
    size: u64,
    cx: &mut AsyncApp,
) -> Option<Entity<Buffer>> {
    if let Some(buffer) = cx.update(|cx| open_buffer(project, path, cx)) {
        return Some(buffer);
    }
    if size > OPENED_TEXT_LIMIT {
        return None;
    }
    let open = project.update(cx, |project, cx| {
        let path = project.project_path_for_absolute_path(path, cx)?;
        Some(project.open_buffer(path, cx))
    })?;
    match open.await {
        Ok(buffer) => Some(buffer),
        Err(error) => {
            log::debug!("Thock: {} can't be opened: {error:#}", path.display());
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn move_in_through_buffer(
    project: &Entity<Project>,
    fs: &Arc<dyn Fs>,
    path: &Path,
    expected: Option<&str>,
    staged: &Path,
    options: RenameOptions,
    new: &NewText,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncApp,
) -> Result<FileChangeOutcome> {
    // The move keeps it, so it is the time of exactly this content, whoever
    // else writes the file afterwards.
    let mtime = fs.metadata(staged).await?.map(|metadata| metadata.mtime);
    for _ in 0..CHANGE_ATTEMPTS {
        // The version is taken before the file is read. If the buffer has not
        // moved by the time it is edited, nothing was typed and nothing was
        // saved since, so what the file held is at least as new as the buffer.
        let start = buffer.read_with(cx, |buffer, cx| {
            (!buffer.is_dirty()).then(|| (buffer.version(), buffer.diff(new.text.clone(), cx)))
        });
        let Some((version, diff)) = start else {
            return Ok(FileChangeOutcome::Busy);
        };
        let diff = diff.await;
        if hash_on_disk(fs, path, cx).await?.as_deref() != expected {
            return Ok(FileChangeOutcome::Unexpected);
        }
        let edited = buffer.update(cx, |buffer, cx| {
            (buffer.version() == version && !buffer.is_dirty())
                .then(|| BufferEdit::apply(buffer, diff, new, cx))
        });
        let Some(edited) = edited else {
            continue;
        };
        if let Err(error) = fs.rename(staged, path, options).await {
            buffer.update(cx, |buffer, cx| edited.undo(buffer, cx));
            return not_changed(fs, path, expected, error, cx).await;
        }
        // The buffer learns the file's new time while it still counts as
        // edited; learning it later would make it read the file again.
        refresh_entry(project, path, cx).await;
        buffer.update(cx, |buffer, cx| edited.saved(buffer, mtime, cx));
        return Ok(FileChangeOutcome::Done);
    }
    Ok(FileChangeOutcome::Busy)
}

/// The new content in the buffer, before it is on disk.
struct BufferEdit {
    version: clock::Global,
    transaction: Option<text::TransactionId>,
    line_ending: LineEnding,
    encoding: &'static encoding_rs::Encoding,
    has_bom: bool,
}

impl BufferEdit {
    fn apply(
        buffer: &mut Buffer,
        diff: language::Diff,
        new: &NewText,
        cx: &mut gpui::Context<Buffer>,
    ) -> Self {
        let line_ending = buffer.line_ending();
        let encoding = buffer.encoding();
        let has_bom = buffer.has_bom();
        // A reload that finishes after this edit would mark it as clashing
        // with the file.
        buffer.cancel_reload();
        // An undo step of its own, not grouped with what the person typed.
        buffer.finalize_last_transaction();
        let transaction = buffer.apply_diff(diff, cx);
        buffer.finalize_last_transaction();
        buffer.set_encoding(encoding_rs::UTF_8);
        buffer.set_has_bom(new.has_bom);
        Self {
            version: buffer.version(),
            transaction,
            line_ending,
            encoding,
            has_bom,
        }
    }

    fn saved(self, buffer: &mut Buffer, mtime: Option<MTime>, cx: &mut gpui::Context<Buffer>) {
        buffer.did_save(self.version, mtime, cx);
    }

    /// Takes the new content out again and leaves what was typed since.
    fn undo(self, buffer: &mut Buffer, cx: &mut gpui::Context<Buffer>) {
        if buffer.line_ending() != self.line_ending {
            buffer.set_line_ending(self.line_ending, cx);
        }
        buffer.set_encoding(self.encoding);
        buffer.set_has_bom(self.has_bom);
        if let Some(transaction) = self.transaction {
            buffer.undo_transaction(transaction, cx);
        }
    }
}

/// Runs `change` on a file that keeps its buffer's text, if any, as it is.
async fn change_on_disk(
    project: &Entity<Project>,
    fs: &Arc<dyn Fs>,
    path: &Path,
    expected: Option<&str>,
    change: impl Future<Output = Result<()>>,
    cx: &mut AsyncApp,
) -> Result<FileChangeOutcome> {
    let version = |cx: &mut AsyncApp| {
        cx.update(|cx| open_buffer(project, path, cx).map(|buffer| buffer.read(cx).version()))
    };
    for _ in 0..CHANGE_ATTEMPTS {
        let version_before = version(cx);
        if hash_on_disk(fs, path, cx).await?.as_deref() != expected {
            return Ok(FileChangeOutcome::Unexpected);
        }
        if cx.update(|cx| has_unsaved_text(project, path, cx)) {
            return Ok(FileChangeOutcome::Busy);
        }
        if version(cx) != version_before {
            continue;
        }
        return match change.await {
            Ok(()) => Ok(FileChangeOutcome::Done),
            Err(error) => not_changed(fs, path, expected, error, cx).await,
        };
    }
    Ok(FileChangeOutcome::Busy)
}

/// A failed change is an error, unless somebody else changing the file is what
/// made it fail.
async fn not_changed(
    fs: &Arc<dyn Fs>,
    path: &Path,
    expected: Option<&str>,
    error: anyhow::Error,
    cx: &AsyncApp,
) -> Result<FileChangeOutcome> {
    match hash_on_disk(fs, path, cx).await {
        Ok(hash) if hash.as_deref() != expected => Ok(FileChangeOutcome::Unexpected),
        _ => Err(error),
    }
}

/// Has the project look at the file now instead of at the watcher's next
/// event.
async fn refresh_entry(project: &Entity<Project>, path: &Path, cx: &mut AsyncApp) {
    let refresh = cx.update(|cx| {
        let project = project.read(cx);
        let path = project.project_path_for_absolute_path(path, cx)?;
        let worktree = project.worktree_for_id(path.worktree_id, cx)?;
        let local = worktree.read(cx).as_local()?;
        Some(local.refresh_entries_for_paths(vec![path.path]))
    });
    if let Some(mut refresh) = refresh {
        refresh.next().await;
    }
}

// --- the log ---

/// Reads the vault's log of applied changes; a missing one is empty.
pub async fn load_applied_log(fs: &Arc<dyn Fs>, root: &Path) -> Result<AppliedLog> {
    let bytes = load_applied_bytes(fs, root).await?;
    let (log, unreadable) = AppliedLog::parse(&String::from_utf8_lossy(&bytes));
    if unreadable > 0 {
        log::warn!("Thock: {unreadable} line(s) of {APPLIED_LOG_FILE} couldn't be read");
    }
    Ok(log)
}

/// Adds `record` to the log and returns once it is on the disk. Call it
/// before changing the file the record describes, never after. A picture's
/// bytes are left out of its record. The callers of one vault must take
/// turns: this reads the log's end before adding to it.
pub async fn append_applied(
    fs: &Arc<dyn Fs>,
    root: &Path,
    mut record: AppliedRecord,
) -> Result<()> {
    clear_picture(&mut record);
    let existing = load_applied_bytes(fs, root).await?;
    append_line(fs, root, &record, is_cut_short(&existing)).await
}

fn clear_picture(record: &mut AppliedRecord) {
    if let AppliedRecord::SmallWrite(record) = record
        && let Operation::PutFile { content_base64, .. } = &mut record.write.operation
    {
        content_base64.clear();
    }
}

/// A crash can cut the last line short; the next one must not join it.
fn is_cut_short(log: &[u8]) -> bool {
    log.last().is_some_and(|last| *last != b'\n')
}

async fn append_line(
    fs: &Arc<dyn Fs>,
    root: &Path,
    record: &AppliedRecord,
    on_new_line: bool,
) -> Result<()> {
    let line = format!(
        "{}{}\n",
        if on_new_line { "\n" } else { "" },
        record.to_line()?
    );
    fs.append_durably(&root.join(APPLIED_LOG_FILE), line.as_bytes())
        .await
        .with_context(|| format!("{APPLIED_LOG_FILE} couldn't be written"))
}

/// The log of an owner with other computers, which is asked about every
/// change and so is kept in memory. Whoever holds it is its only writer.
pub(crate) struct AppliedLogFile {
    fs: Arc<dyn Fs>,
    root: PathBuf,
    log: AppliedLog,
    is_cut_short: bool,
}

impl AppliedLogFile {
    pub(crate) async fn load(fs: &Arc<dyn Fs>, root: &Path) -> Result<Self> {
        let is_cut_short = is_cut_short(&load_applied_bytes(fs, root).await?);
        Ok(Self {
            fs: fs.clone(),
            root: root.to_path_buf(),
            log: load_applied_log(fs, root).await?,
            is_cut_short,
        })
    }

    pub(crate) fn log(&self) -> &AppliedLog {
        &self.log
    }

    /// As [`append_applied`].
    pub(crate) async fn append(&mut self, mut record: AppliedRecord) -> Result<()> {
        clear_picture(&mut record);
        let appended = append_line(&self.fs, &self.root, &record, self.is_cut_short).await;
        self.is_cut_short = appended.is_err();
        appended?;
        self.log.push(record);
        Ok(())
    }

    /// As [`drop_old_applied`].
    pub(crate) async fn drop_old(&mut self, now: DateTime<Utc>) -> Result<()> {
        drop_old_applied(&self.fs, &self.root, now).await?;
        self.log
            .drop_older_than(now - TimeDelta::days(APPLIED_LOG_DAYS));
        self.is_cut_short = is_cut_short(&load_applied_bytes(&self.fs, &self.root).await?);
        Ok(())
    }
}

/// Drops the log's lines from more than thirty days before `now`, along with
/// any that cannot be read. Rewrites the file only when a line is that old.
pub async fn drop_old_applied(fs: &Arc<dyn Fs>, root: &Path, now: DateTime<Utc>) -> Result<()> {
    let mut log = load_applied_log(fs, root).await?;
    let count = log.records().len();
    log.drop_older_than(now - TimeDelta::days(APPLIED_LOG_DAYS));
    if log.records().len() == count {
        return Ok(());
    }
    let mut text = String::new();
    for record in log.records() {
        text.push_str(&record.to_line()?);
        text.push('\n');
    }
    fs.atomic_write(root.join(APPLIED_LOG_FILE), text).await
}

async fn load_applied_bytes(fs: &Arc<dyn Fs>, root: &Path) -> Result<Vec<u8>> {
    let path = root.join(APPLIED_LOG_FILE);
    if !fs.is_file(&path).await {
        return Ok(Vec::new());
    }
    fs.load_bytes(&path).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use futures::FutureExt as _;
    use gpui::{Task, TestAppContext};
    use serde_json::json;
    use settings::SettingsStore;
    use thock_sync_core::content_hash;
    use thock_sync_core::{SmallWriteRecord, Write};

    const NOTE: &str = "/vault/note.md";
    const OLD: &str = "# Day\n\n- one\n- two\n";
    const NEW: &str = "# Day\n\n- one\n- from afar\n- two\n- three\n";

    async fn project_with(
        files: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Project>) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/vault", files).await;
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        (fs, project)
    }

    fn open(
        project: &Entity<Project>,
        path: &str,
        cx: &mut TestAppContext,
    ) -> Task<Result<Entity<Buffer>>> {
        project.update(cx, |project, cx| {
            let path = project
                .project_path_for_absolute_path(Path::new(path), cx)
                .unwrap();
            project.open_buffer(path, cx)
        })
    }

    fn change(
        project: &Entity<Project>,
        path: &str,
        expected: Option<&str>,
        change: FileChange,
        cx: &mut TestAppContext,
    ) -> Task<Result<FileChangeOutcome>> {
        let project = project.clone();
        let path = PathBuf::from(path);
        let expected = expected.map(|content| content_hash(content.as_bytes()));
        cx.spawn(async move |mut cx| {
            change_file(&project, &path, expected.as_deref(), change, &mut cx).await
        })
    }

    fn write(content: &str) -> FileChange {
        FileChange::Write(content.as_bytes().to_vec())
    }

    fn read(fs: &FakeFs, path: &str) -> Option<String> {
        String::from_utf8(fs.read_file_sync(path).ok()?).ok()
    }

    /// Lets the file watcher report everything, and the editor react to it.
    fn settle(cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    #[track_caller]
    fn assert_saved(buffer: &Entity<Buffer>, text: &str, cx: &mut TestAppContext) {
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), text);
            assert!(!buffer.is_dirty());
            assert!(!buffer.has_conflict());
        });
    }

    fn no_leftovers(fs: &FakeFs) -> bool {
        !fs.files()
            .iter()
            .any(|path| path.to_string_lossy().contains(".tmp"))
    }

    #[gpui::test(iterations = 5)]
    async fn an_open_note_takes_the_change_through_its_buffer(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD }), cx).await;
        let buffer = open(&project, NOTE, cx).await.unwrap();

        let outcome = change(&project, NOTE, Some(OLD), write(NEW), cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        assert_saved(&buffer, NEW, cx);
        assert_eq!(read(&fs, NOTE).as_deref(), Some(NEW));
        settle(cx);
        assert_saved(&buffer, NEW, cx);

        // Every byte arrives, also those an editor would tidy on saving.
        let mixed = "\u{feff}one\r\ntwo\nthree\r\n";
        let outcome = change(&project, NOTE, Some(NEW), write(mixed), cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        settle(cx);
        assert_saved(&buffer, "one\ntwo\nthree\n", cx);
        assert_eq!(read(&fs, NOTE).as_deref(), Some(mixed));

        // One undo step, apart from what the person wrote.
        buffer.update(cx, |buffer, cx| {
            buffer.undo(cx);
            assert_eq!(buffer.text(), NEW);
        });
        assert!(no_leftovers(&fs));
    }

    #[gpui::test]
    async fn unsaved_text_or_other_content_changes_nothing(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD, "incoming": NEW }), cx).await;
        for change_kind in 0..4 {
            let change_of_kind = || match change_kind {
                0 => write(NEW),
                1 => FileChange::MoveIn("/vault/incoming".into()),
                2 => FileChange::Delete,
                _ => FileChange::MoveTo("/vault/elsewhere/note.md".into()),
            };
            let outcome = change(&project, NOTE, Some("other"), change_of_kind(), cx).await;
            assert_eq!(outcome.unwrap(), FileChangeOutcome::Unexpected);
            let outcome = change(&project, NOTE, None, change_of_kind(), cx).await;
            assert_eq!(outcome.unwrap(), FileChangeOutcome::Unexpected);

            let buffer = open(&project, NOTE, cx).await.unwrap();
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
            let outcome = change(&project, NOTE, Some(OLD), change_of_kind(), cx).await;
            assert_eq!(outcome.unwrap(), FileChangeOutcome::Busy);
            buffer.read_with(cx, |buffer, _| {
                assert_eq!(buffer.text(), format!("typed {OLD}"));
                assert!(!buffer.has_conflict());
            });
            assert_eq!(read(&fs, NOTE).as_deref(), Some(OLD));
            assert_eq!(read(&fs, "/vault/incoming").as_deref(), Some(NEW));
            assert!(no_leftovers(&fs));
            drop(buffer);
            cx.run_until_parked();
        }
    }

    /// What a power cut then does can't be shown here, only that the disk was
    /// told in time.
    #[gpui::test]
    async fn a_change_is_on_the_disk_before_it_is_reported(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD, "incoming": NEW }), cx).await;
        let mut synced_before = 0;
        let mut synced = |fs: &FakeFs| -> Vec<String> {
            let all = fs.synced_paths();
            let new = all.iter().skip(synced_before);
            let new = new
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            synced_before = all.len();
            new
        };

        let outcome = change(&project, NOTE, Some(OLD), write(NEW), cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        // The staged bytes before they get the note's name, then the name.
        let paths = synced(&fs);
        assert_eq!(paths.len(), 2, "{paths:?}");
        assert!(paths[0].starts_with("/vault/.tmp"), "{paths:?}");
        assert_eq!(paths[1], NOTE);

        let new = "/vault/a/b/new.md";
        let incoming = FileChange::MoveIn("/vault/incoming".into());
        let outcome = change(&project, new, None, incoming, cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        assert_eq!(synced(&fs), [new, "/vault/a/b", "/vault/a"]);

        let elsewhere = "/vault/a/c/new.md";
        let outcome = change(
            &project,
            new,
            Some(NEW),
            FileChange::MoveTo(elsewhere.into()),
            cx,
        )
        .await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        assert_eq!(synced(&fs), [new, elsewhere, "/vault/a/c"]);

        let outcome = change(&project, elsewhere, Some(NEW), FileChange::Delete, cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        assert_eq!(synced(&fs), [elsewhere]);

        // Nothing is synced for a file that was not changed.
        let outcome = change(&project, NOTE, Some(OLD), FileChange::Delete, cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Unexpected);
        assert!(synced(&fs).is_empty());
    }

    #[gpui::test]
    async fn files_nobody_has_open_are_written_moved_and_deleted(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD, "incoming": NEW }), cx).await;
        let done = |outcome: Result<FileChangeOutcome>| {
            assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        };
        done(change(&project, "/vault/new/a.md", None, write(OLD), cx).await);
        assert_eq!(read(&fs, "/vault/new/a.md").as_deref(), Some(OLD));

        let incoming = FileChange::MoveIn("/vault/incoming".into());
        done(change(&project, NOTE, Some(OLD), incoming, cx).await);
        assert_eq!(read(&fs, NOTE).as_deref(), Some(NEW));
        assert_eq!(read(&fs, "/vault/incoming"), None);

        let picture = vec![0u8, 159, 146, 150];
        let write_picture = FileChange::Write(picture.clone());
        done(change(&project, "/vault/images/a.png", None, write_picture, cx).await);
        assert_eq!(fs.read_file_sync("/vault/images/a.png").unwrap(), picture);

        let move_to = FileChange::MoveTo("/vault/archives/note.md".into());
        done(change(&project, NOTE, Some(NEW), move_to, cx).await);
        assert_eq!(read(&fs, NOTE), None);
        assert_eq!(read(&fs, "/vault/archives/note.md").as_deref(), Some(NEW));

        done(
            change(
                &project,
                "/vault/new/a.md",
                Some(OLD),
                FileChange::Delete,
                cx,
            )
            .await,
        );
        assert_eq!(read(&fs, "/vault/new/a.md"), None);
        assert!(no_leftovers(&fs));
    }

    /// Notes `0.md`, `1.md`… for a race to be run once at every point where
    /// the change can be interrupted.
    const RACES: usize = 250;

    async fn race_project(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>) {
        let notes: serde_json::Map<_, _> = (0..RACES)
            .map(|index| (format!("{index}.md"), json!(OLD)))
            .collect();
        project_with(notes.into(), cx).await
    }

    /// After a race: the typed text is in the buffer, unsaved, on top of what
    /// the file holds, and saving it is not questioned.
    async fn assert_nothing_lost(
        fs: &FakeFs,
        project: &Entity<Project>,
        path: &str,
        outcome: FileChangeOutcome,
        buffer: &Entity<Buffer>,
        cx: &mut TestAppContext,
    ) {
        settle(cx);
        let on_disk = match outcome {
            FileChangeOutcome::Done => NEW,
            FileChangeOutcome::Busy => OLD,
            FileChangeOutcome::Unexpected => panic!("nobody else wrote {path}"),
        };
        assert_eq!(read(fs, path).as_deref(), Some(on_disk), "{path}");
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), format!("typed {on_disk}"), "{path}");
            assert!(buffer.is_dirty(), "{path}");
            assert!(!buffer.has_conflict(), "{path}");
        });
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .unwrap();
        settle(cx);
        assert_saved(buffer, &format!("typed {on_disk}"), cx);
        assert_eq!(read(fs, path), Some(format!("typed {on_disk}")));
    }

    #[gpui::test(iterations = 5)]
    async fn a_keystroke_during_the_change_of_an_open_note_is_never_lost(cx: &mut TestAppContext) {
        let (fs, project) = race_project(cx).await;
        let mut outcomes = Vec::new();
        for index in 0..RACES {
            let path = format!("/vault/{index}.md");
            let buffer = open(&project, &path, cx).await.unwrap();
            cx.run_until_parked();
            let changing = change(&project, &path, Some(OLD), write(NEW), cx);
            for _ in 0..index {
                cx.executor().tick();
            }
            let was_over = changing.is_ready();
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
            let outcome = changing.await.unwrap();
            assert_nothing_lost(&fs, &project, &path, outcome, &buffer, cx).await;
            outcomes.push(outcome);
            if was_over {
                // Typed after the end: every point before it has been tried.
                assert!(outcomes.contains(&FileChangeOutcome::Busy));
                assert!(no_leftovers(&fs));
                return;
            }
        }
        panic!("the change outlasted {RACES} steps");
    }

    #[gpui::test(iterations = 5)]
    async fn a_note_opened_and_typed_in_during_its_change_loses_nothing(cx: &mut TestAppContext) {
        let (fs, project) = race_project(cx).await;
        for index in 0..RACES {
            let path = format!("/vault/{index}.md");
            let changing = change(&project, &path, Some(OLD), write(NEW), cx);
            for _ in 0..index {
                cx.executor().tick();
            }
            let was_over = changing.is_ready();
            let opening = open(&project, &path, cx);
            let typing = cx.spawn(async move |mut cx| {
                let buffer = opening.await.unwrap();
                buffer.update(&mut cx, |buffer, cx| {
                    buffer.edit([(0..0, "typed ")], None, cx)
                });
                buffer
            });
            let outcome = changing.await.unwrap();
            let buffer = typing.await;
            assert_nothing_lost(&fs, &project, &path, outcome, &buffer, cx).await;
            if was_over {
                assert!(no_leftovers(&fs));
                return;
            }
        }
        panic!("the change outlasted {RACES} steps");
    }

    #[gpui::test(iterations = 5)]
    async fn a_keystroke_during_a_delete_or_a_move_stays_in_the_editor(cx: &mut TestAppContext) {
        let (fs, project) = race_project(cx).await;
        for index in 0..60 {
            let path = format!("/vault/{index}.md");
            let moved = format!("/vault/moved/{index}.md");
            let buffer = open(&project, &path, cx).await.unwrap();
            cx.run_until_parked();
            let kind = if index % 2 == 0 {
                FileChange::Delete
            } else {
                FileChange::MoveTo(PathBuf::from(&moved))
            };
            let changing = change(&project, &path, Some(OLD), kind, cx);
            for _ in 0..index / 2 {
                cx.executor().tick();
            }
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
            let outcome = changing.await.unwrap();
            settle(cx);
            buffer.read_with(cx, |buffer, _| {
                assert_eq!(buffer.text(), format!("typed {OLD}"));
                assert!(buffer.is_dirty());
                assert!(!buffer.has_conflict());
            });
            let kept = match outcome {
                FileChangeOutcome::Done if index % 2 == 0 => None,
                FileChangeOutcome::Done => Some(moved),
                _ => Some(path),
            };
            if let Some(kept) = kept {
                assert_eq!(read(&fs, &kept).as_deref(), Some(OLD));
            }
        }
    }

    #[gpui::test(iterations = 20)]
    async fn a_reload_under_way_does_not_undo_or_question_the_change(cx: &mut TestAppContext) {
        let (fs, project) = race_project(cx).await;
        for index in 0..RACES {
            let path = format!("/vault/{index}.md");
            let buffer = open(&project, &path, cx).await.unwrap();
            settle(cx);
            let changing = change(&project, &path, Some(OLD), write(NEW), cx);
            for _ in 0..index {
                cx.executor().tick();
            }
            let was_over = changing.is_ready();
            // As the watcher starts one, for a buffer without unsaved text.
            buffer.update(cx, |buffer, cx| {
                if !buffer.is_dirty() {
                    drop(buffer.reload(cx));
                }
            });
            assert_eq!(changing.await.unwrap(), FileChangeOutcome::Done);
            settle(cx);
            assert_saved(&buffer, NEW, cx);
            assert_eq!(read(&fs, &path).as_deref(), Some(NEW));
            if was_over {
                return;
            }
        }
        panic!("the change outlasted {RACES} steps");
    }

    #[gpui::test]
    async fn a_change_that_fails_leaves_the_editor_as_it_was(cx: &mut TestAppContext) {
        let (fs, project) =
            project_with(json!({ "note.md": OLD, "partial": { "a": NEW } }), cx).await;
        let buffer = open(&project, NOTE, cx).await.unwrap();
        let incoming = FileChange::MoveIn("/vault/partial/a".into());
        // The moment the new content is in the editor, it leaves the disk and
        // the person types.
        let _subscription = cx.update(|cx| {
            let fs = fs.clone();
            let mut typed = false;
            cx.subscribe(&buffer, move |buffer, event, cx| {
                if matches!(event, language::BufferEvent::Edited { .. }) && !typed {
                    typed = true;
                    assert_eq!(buffer.read(cx).text(), NEW);
                    fs.insert_symlink("/vault/partial", "/vault/nowhere".into())
                        .now_or_never()
                        .unwrap();
                    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
                }
            })
        });
        let changing = change(&project, NOTE, Some(OLD), incoming, cx);
        assert!(changing.await.is_err());
        settle(cx);
        assert_eq!(read(&fs, NOTE).as_deref(), Some(OLD));
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(buffer.text(), format!("typed {OLD}"));
            assert!(!buffer.has_conflict());
        });
    }

    #[gpui::test]
    async fn a_file_made_meanwhile_is_not_written_over(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({}), cx).await;
        for steps in 0..RACES {
            let path = format!("/vault/{steps}.md");
            let changing = change(&project, &path, None, write(NEW), cx);
            for _ in 0..steps {
                cx.executor().tick();
            }
            let was_there = read(&fs, &path).is_some();
            if !was_there {
                fs.insert_file(&path, b"mine\n".to_vec()).await;
            }
            let outcome = changing.await.unwrap();
            if was_there {
                assert_eq!(outcome, FileChangeOutcome::Done);
                return;
            }
            assert_eq!(outcome, FileChangeOutcome::Unexpected);
            assert_eq!(read(&fs, &path).as_deref(), Some("mine\n"));
        }
        panic!("the change outlasted {RACES} steps");
    }

    #[gpui::test]
    async fn text_let_go_of_during_the_pause_is_not_saved(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD }), cx).await;
        let buffer = open(&project, NOTE, cx).await.unwrap();
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
        let waiting = {
            let project = project.clone();
            cx.spawn(async move |mut cx| {
                let mut checks_left = TYPING_PAUSE_CHECKS;
                save_after_pause(&project, Path::new(NOTE), &mut checks_left, &mut cx).await
            })
        };
        cx.run_until_parked();
        drop(buffer);
        cx.update(|_| {});
        cx.executor().advance_clock(TYPING_PAUSE);
        assert!(waiting.await.unwrap());
        assert_eq!(read(&fs, NOTE).as_deref(), Some(OLD));
    }

    #[gpui::test]
    async fn a_note_that_changed_under_unsaved_text_is_left_to_the_person(cx: &mut TestAppContext) {
        let (fs, project) = project_with(json!({ "note.md": OLD }), cx).await;
        let buffer = open(&project, NOTE, cx).await.unwrap();
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "typed ")], None, cx));
        fs.insert_file(NOTE, b"by another program\n".to_vec()).await;
        settle(cx);
        let mut checks_left = TYPING_PAUSE_CHECKS;
        let saved = save_after_pause(
            &project,
            Path::new(NOTE),
            &mut checks_left,
            &mut cx.to_async(),
        )
        .await;
        assert!(!saved.unwrap());
        assert_eq!(read(&fs, NOTE).as_deref(), Some("by another program\n"));
    }

    #[gpui::test]
    async fn the_change_works_on_a_real_disk(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let path = root.join("note.md");
        std::fs::write(&path, OLD).unwrap();
        let fs: Arc<dyn Fs> = fs::RealFs::new(None, cx.executor());
        let project = Project::test(fs.clone(), [root.as_path()], cx).await;
        let path = path.to_str().unwrap();
        let buffer = open(&project, path, cx).await.unwrap();

        let outcome = change(&project, path, Some(OLD), write(NEW), cx).await;
        assert_eq!(outcome.unwrap(), FileChangeOutcome::Done);
        assert_saved(&buffer, NEW, cx);
        assert_eq!(std::fs::read_to_string(path).unwrap(), NEW);
        buffer.read_with(cx, |buffer, _| {
            assert_eq!(
                buffer.file().unwrap().disk_state().mtime(),
                buffer.saved_mtime()
            );
        });

        append_applied(&fs, &root, record("c1", Utc::now()))
            .await
            .unwrap();
        append_applied(&fs, &root, record("c2", Utc::now()))
            .await
            .unwrap();
        let log = load_applied_log(&fs, &root).await.unwrap();
        assert_eq!(log.records().len(), 2);
    }

    // --- the log ---

    fn record(client_id: &str, at: DateTime<Utc>) -> AppliedRecord {
        AppliedRecord::SmallWrite(SmallWriteRecord {
            at,
            path: "note.md".into(),
            before: None,
            after: content_hash(client_id.as_bytes()),
            write: Write::new(
                client_id,
                "note.md",
                Operation::Create {
                    content: client_id.into(),
                },
            ),
        })
    }

    #[gpui::test]
    async fn the_log_drops_lines_older_than_thirty_days(cx: &mut TestAppContext) {
        let fake = FakeFs::new(cx.executor());
        let fs: Arc<dyn Fs> = fake.clone();
        let root = Path::new("/vault");
        let now = Utc::now();
        assert_eq!(
            load_applied_log(&fs, root).await.unwrap().records().len(),
            0
        );
        drop_old_applied(&fs, root, now).await.unwrap();
        assert!(!fs.is_file(&root.join(APPLIED_LOG_FILE)).await);

        let old = record("old", now - TimeDelta::days(31));
        let recent = record("recent", now - TimeDelta::days(29));
        let new = record("new", now);
        for record in [&old, &recent, &new] {
            append_applied(&fs, root, record.clone()).await.unwrap();
        }
        drop_old_applied(&fs, root, now).await.unwrap();
        let log = load_applied_log(&fs, root).await.unwrap();
        assert_eq!(log.records(), [recent, new]);

        // Nothing old: the file is not written again.
        let writes = fake.write_count_for_path(root.join(APPLIED_LOG_FILE));
        drop_old_applied(&fs, root, now).await.unwrap();
        assert_eq!(
            fake.write_count_for_path(root.join(APPLIED_LOG_FILE)),
            writes
        );
    }

    #[gpui::test]
    async fn a_line_cut_short_does_not_spoil_the_next(cx: &mut TestAppContext) {
        let fake = FakeFs::new(cx.executor());
        let fs: Arc<dyn Fs> = fake.clone();
        let root = Path::new("/vault");
        let path = root.join(APPLIED_LOG_FILE);
        let (first, second) = (record("first", Utc::now()), record("second", Utc::now()));
        append_applied(&fs, root, first.clone()).await.unwrap();
        let mut cut = fs.load(&path).await.unwrap();
        cut.push_str(r#"{"small_write":{"at":"20"#);
        fake.insert_file(&path, cut.into_bytes()).await;

        append_applied(&fs, root, second.clone()).await.unwrap();
        let log = load_applied_log(&fs, root).await.unwrap();
        assert_eq!(log.records(), [first, second]);
        assert_eq!(fs.load(&path).await.unwrap().lines().count(), 3);
    }

    #[gpui::test]
    async fn a_picture_is_logged_without_its_bytes(cx: &mut TestAppContext) {
        let fs: Arc<dyn Fs> = FakeFs::new(cx.executor());
        let root = Path::new("/vault");
        let picture = AppliedRecord::SmallWrite(SmallWriteRecord {
            at: Utc::now(),
            path: "images/a.png".into(),
            before: None,
            after: "ab12".into(),
            write: Write::new(
                "c1",
                "images/a.png",
                Operation::PutFile {
                    content_base64: "AAAA".into(),
                    content_hash: "ab12".into(),
                },
            ),
        });
        append_applied(&fs, root, picture).await.unwrap();
        let text = fs.load(&root.join(APPLIED_LOG_FILE)).await.unwrap();
        assert!(!text.contains("AAAA"));
        let log = load_applied_log(&fs, root).await.unwrap();
        assert_eq!(log.records().len(), 1);
        assert_eq!(log.chain("images/a.png", None, "ab12"), None);
    }
}
