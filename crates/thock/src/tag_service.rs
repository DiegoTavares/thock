//! The tag index (spec `thock/specs/v59-health-routine.md` §5.3): one entity
//! per vault, shared by every window on it. It follows file events for the
//! vault's Markdown notes, reads their `#tags` with the shared grammar in
//! `thock_sync_core`, and answers `query` for the rest of the crate. It is
//! generic: it knows no tag by name, and it never writes into the vault, only
//! its scan cache under `.thock/cache/tags/`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local, NaiveDate};
use fs::Fs;
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, EventEmitter, Global, SharedString,
    Subscription, Task, WeakEntity, actions,
};
use language::Buffer;
use project::Project;
use serde::{Deserialize, Serialize};
use thock_sync_core::{DailyNotes, normalize_tag, parse_note_tags, tag_matches};
use util::ResultExt as _;
use workspace::Workspace;

use crate::vault::{VAULT_CONFIG_FILE, VAULT_MARKER_DIR, Vault, VaultStatus};

actions!(
    thock,
    [
        /// Rebuild the tag index from your notes.
        RebuildTags,
    ]
);

/// File events are gathered this long before a batch runs.
const BATCH_DELAY: Duration = Duration::from_millis(500);
/// A note open in an editor is read only once it has been this quiet.
const TYPING_QUIET: Duration = Duration::from_secs(2);
const CACHE_DIR: &str = "cache/tags";
const SCAN_FILE: &str = "scan.json";
/// `scan.json`'s format; a cache of another version is ignored and rebuilt.
const SCAN_VERSION: u32 = 2;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        attach_workspace_project(&project, cx);
        cx.subscribe(&project, |_, project, event, cx| {
            if matches!(event, project::Event::WorktreeAdded(_)) {
                attach_workspace_project(&project, cx);
            }
        })
        .detach();
        let project_id = project.entity_id();
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalTagServices>()
                .by_project
                .remove(&project_id);
        })
        .detach();

        workspace.register_action(|workspace, _: &RebuildTags, window, cx| {
            let Some(service) = service_for_project(workspace.project(), cx) else {
                workspace.show_error(
                    "This workspace isn't a Thock vault, so it has no tags.".to_string(),
                    cx,
                );
                return;
            };
            let rebuilt = service.update(cx, |service, cx| service.rebuild(cx));
            cx.spawn_in(window, async move |workspace, cx| {
                if let Err(error) = rebuilt.await {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(
                                format!("Couldn't rebuild the tag index: {error:#}"),
                                cx,
                            )
                        })
                        .log_err();
                }
            })
            .detach();
        });
    })
    .detach();
}

fn attach_workspace_project(project: &Entity<Project>, cx: &mut App) {
    if service_for_project(project, cx).is_some() {
        return;
    }
    let vault = project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .and_then(|root| match Vault::detect(&root) {
            VaultStatus::Valid(vault) => Some(vault),
            _ => None,
        });
    if let Some(vault) = vault {
        TagService::attach(vault, project, cx);
    }
}

#[derive(Default)]
struct GlobalTagServices {
    /// The services by canonical vault root, so two windows share one.
    by_vault: HashMap<PathBuf, WeakEntity<TagService>>,
    /// The strong handles, one per project on the vault.
    by_project: HashMap<EntityId, Entity<TagService>>,
}

impl Global for GlobalTagServices {}

/// The tag service of the vault `project` is on, if it is one.
pub fn service_for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<TagService>> {
    cx.try_global::<GlobalTagServices>()?
        .by_project
        .get(&project.entity_id())
        .cloned()
}

/// Folders of generated notes the index skips: their lines quote tagged
/// lines from elsewhere, so indexing them would count every line twice
/// (V59 §7).
const GENERATED_FOLDERS: [&str; 1] = ["health/timeline/"];

/// Whether the vault-relative `path` is a note the index reads: Markdown, in
/// no folder (nor named) with a leading dot, and not generated.
pub fn is_tag_note(path: &str) -> bool {
    let is_markdown = path
        .rsplit_once('.')
        .is_some_and(|(stem, extension)| !stem.is_empty() && extension.eq_ignore_ascii_case("md"));
    is_markdown
        && !path.split('/').any(|segment| segment.starts_with('.'))
        && !GENERATED_FOLDERS
            .iter()
            .any(|folder| path.starts_with(folder))
}

/// One tag on one line of a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedLine {
    /// The tag as written on the line, lowercase (`health/alcohol`).
    pub tag: String,
    /// Every tag on the line, lowercase, each once, `tag` among them: what
    /// a caller filters on, never a second parse of `text`.
    pub tags: Vec<String>,
    /// The note, vault-relative.
    pub path: String,
    /// The line number, counting from 1.
    pub line: usize,
    /// The day the line belongs to (§5.3): the daily note's day, a date
    /// opening the line, the front matter's `date:`, or the file's
    /// modification day, in that order.
    pub date: NaiveDate,
    /// The nearest heading above the line.
    pub heading: Option<String>,
    /// The line without its trailing HTML comments.
    pub text: String,
}

/// What listeners subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagEvent {
    /// The tagged lines changed: read them again with `query`.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ScanLine {
    /// The line's index in the note, counting from 0.
    line: usize,
    tags: Vec<String>,
    heading: Option<String>,
    text: String,
    /// The date the note itself gives the line; `None` falls back to the
    /// entry's `modified`.
    date: Option<NaiveDate>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ScanEntry {
    /// The file's modification time when it was read, as seconds and nanos.
    /// `None` when it was read from an unsaved buffer.
    mtime: Option<(u64, u32)>,
    /// The local day of that modification time.
    modified: Option<NaiveDate>,
    lines: Vec<ScanLine>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ScanCache {
    version: u32,
    /// The `[daily]` folder and filename the dates were read with: a cache
    /// read under another one is outdated, like another version.
    daily_dir: String,
    daily_filename: String,
    files: BTreeMap<String, ScanEntry>,
}

pub struct TagService {
    vault: Vault,
    projects: Vec<WeakEntity<Project>>,
    scan: BTreeMap<String, ScanEntry>,
    /// Whether `scan` was filled from `scan.json` or a full scan yet.
    scan_loaded: bool,
    /// The `[daily]` table `scan` was dated with.
    scan_daily: Option<DailyNotes>,
    /// Notes to re-read in the next batch, vault-relative.
    dirty: BTreeSet<String>,
    /// Notes the worktree reported without saying they changed (its first
    /// scan): re-read only when their mtime differs from the scan's.
    unverified: BTreeSet<String>,
    /// Notes that became ignored: dropped from the scan, never read.
    forget: BTreeSet<String>,
    /// Walk the vault and re-read every note whose mtime changed (startup).
    full_scan: bool,
    /// Ignore `scan.json` and re-read every note (`RebuildTags`).
    rebuild: bool,
    running: bool,
    loaded: bool,
    lines: Vec<TaggedLine>,
    /// The last batch's first error, until a batch runs clean.
    error: Option<SharedString>,
    loaded_waiters: Vec<oneshot::Sender<()>>,
    /// Callers of `rebuild` waiting for the rebuilding batch to finish.
    rebuild_waiters: Vec<oneshot::Sender<Result<(), SharedString>>>,
    /// Waiters for the batch that is running now.
    running_rebuild_waiters: Vec<oneshot::Sender<Result<(), SharedString>>>,
    batch_task: Option<Task<()>>,
    /// Notes read by batches, for the cache test.
    #[cfg(test)]
    reads: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TagEvent> for TagService {}

/// One batch's inputs, taken from the service.
struct Job {
    fs: Arc<dyn Fs>,
    vault: Vault,
    projects: Vec<Entity<Project>>,
    dirty: BTreeSet<String>,
    unverified: BTreeSet<String>,
    forget: BTreeSet<String>,
    full_scan: bool,
    rebuild: bool,
    scan: BTreeMap<String, ScanEntry>,
    scan_loaded: bool,
    scan_daily: Option<DailyNotes>,
}

struct JobResult {
    scan: BTreeMap<String, ScanEntry>,
    daily: DailyNotes,
    /// Paths put off because their buffer was being typed in.
    deferred: Vec<String>,
    errors: Vec<String>,
    #[cfg(test)]
    reads: usize,
}

impl TagService {
    /// The vault's service, created on first use and shared by every project
    /// on the same vault root.
    pub fn attach(vault: Vault, project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let key = std::fs::canonicalize(&vault.root).unwrap_or_else(|_| vault.root.clone());
        let existing = cx
            .default_global::<GlobalTagServices>()
            .by_vault
            .get(&key)
            .and_then(WeakEntity::upgrade);
        let service = match existing {
            Some(service) => {
                service.update(cx, |service, cx| service.add_project(project, cx));
                service
            }
            None => {
                let service = cx.new(|cx| {
                    let mut service = Self::new(vault, cx);
                    service.add_project(project, cx);
                    service
                });
                cx.default_global::<GlobalTagServices>()
                    .by_vault
                    .insert(key, service.downgrade());
                service
            }
        };
        cx.default_global::<GlobalTagServices>()
            .by_project
            .insert(project.entity_id(), service.clone());
        service
    }

    fn new(vault: Vault, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            vault,
            projects: Vec::new(),
            scan: BTreeMap::new(),
            scan_loaded: false,
            scan_daily: None,
            dirty: BTreeSet::new(),
            unverified: BTreeSet::new(),
            forget: BTreeSet::new(),
            full_scan: true,
            rebuild: false,
            running: false,
            loaded: false,
            lines: Vec::new(),
            error: None,
            loaded_waiters: Vec::new(),
            rebuild_waiters: Vec::new(),
            running_rebuild_waiters: Vec::new(),
            batch_task: None,
            #[cfg(test)]
            reads: 0,
            _subscriptions: Vec::new(),
        };
        this.schedule(cx);
        this
    }

    fn add_project(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        if self
            .projects
            .iter()
            .any(|known| known.entity_id() == project.entity_id())
        {
            return;
        }
        self.projects.push(project.downgrade());
        self._subscriptions
            .push(cx.subscribe(project, Self::handle_project_event));
        self.schedule(cx);
    }

    // -----------------------------------------------------------------------
    // Reading.

    /// The lines tagged `tag` or a tag below it (`health` finds
    /// `#health/alcohol`), dated `since..=until`, newest first, at most
    /// `limit` of them. A line carrying several matching tags appears once,
    /// under the first. A `tag` that is not one finds nothing.
    pub fn query(
        &self,
        tag: &str,
        since: Option<NaiveDate>,
        until: Option<NaiveDate>,
        limit: Option<usize>,
    ) -> Vec<TaggedLine> {
        let Some(query) = normalize_tag(tag) else {
            return Vec::new();
        };
        let mut seen: HashSet<(&str, usize)> = HashSet::new();
        let mut found: Vec<TaggedLine> = self
            .lines
            .iter()
            .filter(|line| tag_matches(&line.tag, &query))
            .filter(|line| since.is_none_or(|since| line.date >= since))
            .filter(|line| until.is_none_or(|until| line.date <= until))
            .filter(|line| seen.insert((line.path.as_str(), line.line)))
            .cloned()
            .collect();
        found.sort_by(|left, right| {
            right
                .date
                .cmp(&left.date)
                .then_with(|| left.path.cmp(&right.path))
                .then_with(|| left.line.cmp(&right.line))
        });
        if let Some(limit) = limit {
            found.truncate(limit);
        }
        found
    }

    /// Whether the first scan has finished, so `query` reflects the vault.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Resolves once the first scan has finished (at once when it has).
    pub fn when_loaded(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.loaded {
            return Task::ready(());
        }
        let (sender, receiver) = oneshot::channel();
        self.loaded_waiters.push(sender);
        cx.background_spawn(async move {
            receiver.await.ok();
        })
    }

    /// The vault this index reads.
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// A project open on the vault, while one is.
    pub fn project(&self) -> Option<Entity<Project>> {
        self.projects.iter().find_map(WeakEntity::upgrade)
    }

    /// The file system of the vault's projects, while one is open.
    pub fn fs(&self, cx: &App) -> Option<Arc<dyn Fs>> {
        self.projects
            .iter()
            .find_map(WeakEntity::upgrade)
            .map(|project| project.read(cx).fs().clone())
    }

    /// Why the last batch failed to read a note or keep its cache, if it did.
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    // -----------------------------------------------------------------------
    // Triggers.

    fn handle_project_event(
        &mut self,
        project: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        let project::Event::WorktreeUpdatedEntries(worktree_id, changes) = event else {
            return;
        };
        let snapshot = project
            .read(cx)
            .worktree_for_id(*worktree_id, cx)
            .map(|worktree| worktree.read(cx).snapshot());
        let vault_config = format!("{VAULT_MARKER_DIR}/{VAULT_CONFIG_FILE}");
        let mut touched = false;
        for (relative, _, change) in changes.iter() {
            // Ignored notes never count: the worktree doesn't list them, so
            // a rebuild couldn't find them again.
            let ignored = snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.entry_for_path(relative))
                .is_some_and(|entry| entry.is_ignored);
            let path = relative.as_unix_str();
            if path == vault_config {
                // The worktree's first scan reports this file too, so this
                // never discards the cache by itself: a batch compares the
                // `[daily]` table the scan was dated with and starts over
                // only when it changed.
                if let VaultStatus::Valid(vault) = Vault::detect(&self.vault.root) {
                    self.vault = vault;
                }
                self.full_scan = true;
                touched = true;
            } else if is_tag_note(path) && ignored {
                self.forget.insert(path.to_string());
                touched = true;
            } else if is_tag_note(path) {
                match change {
                    // The worktree's first scan reports every file; the scan
                    // cache says which of them changed while Thock was closed.
                    project::PathChange::Loaded | project::PathChange::AddedOrUpdated => {
                        self.unverified.insert(path.to_string());
                    }
                    project::PathChange::Added
                    | project::PathChange::Updated
                    | project::PathChange::Removed => {
                        self.dirty.insert(path.to_string());
                    }
                }
                touched = true;
            }
        }
        if touched {
            self.schedule(cx);
        }
    }

    /// Forgets the scan cache and reads every note again. Resolves when the
    /// rebuild has finished, with the first note or cache write that failed.
    pub fn rebuild(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let (sender, receiver) = oneshot::channel();
        self.rebuild_waiters.push(sender);
        self.rebuild = true;
        self.full_scan = true;
        self.schedule(cx);
        cx.background_spawn(async move {
            match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(anyhow!("{error}")),
                Err(_) => Err(anyhow!("the vault was closed before the tags were read")),
            }
        })
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        self.running = true;
        self.batch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BATCH_DELAY).await;
                let Ok(Some(job)) = this.update(cx, |this, cx| this.take_job(cx)) else {
                    break;
                };
                let result = Self::run_batch(job, cx).await;
                if this
                    .update(cx, |this, cx| this.finish_batch(result, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn take_job(&mut self, cx: &mut Context<Self>) -> Option<Job> {
        let has_work = !self.dirty.is_empty()
            || !self.unverified.is_empty()
            || !self.forget.is_empty()
            || self.full_scan;
        let projects: Vec<Entity<Project>> = self
            .projects
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect();
        let fs = projects
            .first()
            .map(|project| project.read(cx).fs().clone());
        let (Some(fs), true) = (fs, has_work) else {
            self.running = false;
            return None;
        };
        self.running_rebuild_waiters = if self.rebuild {
            std::mem::take(&mut self.rebuild_waiters)
        } else {
            Vec::new()
        };
        Some(Job {
            fs,
            vault: self.vault.clone(),
            projects,
            dirty: std::mem::take(&mut self.dirty),
            unverified: std::mem::take(&mut self.unverified),
            forget: std::mem::take(&mut self.forget),
            full_scan: std::mem::take(&mut self.full_scan),
            rebuild: std::mem::take(&mut self.rebuild),
            scan: self.scan.clone(),
            scan_loaded: self.scan_loaded,
            scan_daily: self.scan_daily.clone(),
        })
    }

    fn finish_batch(&mut self, result: JobResult, cx: &mut Context<Self>) {
        self.scan = result.scan;
        self.scan_loaded = true;
        self.scan_daily = Some(result.daily);
        #[cfg(test)]
        {
            self.reads += result.reads;
        }
        self.dirty.extend(result.deferred);
        self.error = result.errors.first().cloned().map(SharedString::from);
        for waiter in std::mem::take(&mut self.running_rebuild_waiters) {
            let outcome = match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            };
            waiter.send(outcome).ok();
        }
        let lines = flatten(&self.scan);
        let first = !self.loaded;
        self.loaded = true;
        if first || lines != self.lines {
            self.lines = lines;
            cx.emit(TagEvent::Changed);
        }
        for waiter in std::mem::take(&mut self.loaded_waiters) {
            waiter.send(()).ok();
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // The batch.

    async fn run_batch(mut job: Job, cx: &mut AsyncApp) -> JobResult {
        let mut errors = Vec::new();
        let daily = DailyNotes {
            dir: job.vault.config.daily.dir.clone(),
            filename: job.vault.config.daily.filename.clone(),
        };
        let cache_path = job
            .vault
            .root
            .join(VAULT_MARKER_DIR)
            .join(CACHE_DIR)
            .join(SCAN_FILE);

        // A missing, unreadable or outdated cache is a full read, never an
        // error: the notes are the truth and the cache only saves time.
        if job.rebuild {
            job.scan.clear();
        } else if !job.scan_loaded {
            if let Ok(text) = job.fs.load(&cache_path).await
                && let Ok(cache) = serde_json::from_str::<ScanCache>(&text)
                && cache.version == SCAN_VERSION
                && cache.daily_dir == daily.dir
                && cache.daily_filename == daily.filename
            {
                job.scan = cache.files;
            }
        } else if job.scan_daily.as_ref() != Some(&daily) {
            // `[daily]` changed while the vault was open: every daily note's
            // date may be different.
            job.scan.clear();
        }
        let scan_before = job.scan.clone();
        for path in &job.forget {
            job.scan.remove(path);
        }

        let mut dirty: BTreeSet<String> = job.dirty.difference(&job.forget).cloned().collect();
        let mut mtimes: HashMap<String, Option<(u64, u32)>> = HashMap::new();
        let mut candidates: BTreeSet<String> =
            job.unverified.difference(&job.forget).cloned().collect();
        let listed = if job.full_scan {
            // The listing is only the truth once the worktree has finished
            // scanning; a partial one would drop notes it hasn't reached yet.
            worktree_scanned(&job.projects, cx).await;
            let listed = list_notes(&job.projects, cx);
            candidates.extend(listed.iter().cloned());
            Some(listed)
        } else {
            None
        };
        for path in candidates {
            if dirty.contains(&path) {
                continue;
            }
            let mtime = mtime_of(&job.fs, &job.vault.root.join(&path)).await;
            let known = job.scan.get(&path).and_then(|entry| entry.mtime);
            if mtime.is_none() || known != mtime {
                dirty.insert(path.clone());
            }
            mtimes.insert(path, mtime);
        }
        // The listing is the worktree's: a note gone from it was deleted,
        // or is ignored now, and its lines go either way.
        if let Some(listed) = &listed {
            job.scan.retain(|path, _| listed.contains(path));
        }

        // An open buffer is read once it has been quiet; one still being
        // typed in waits for the next batch.
        let mut buffers: HashMap<String, Entity<Buffer>> = HashMap::new();
        let mut versions = Vec::new();
        for path in &dirty {
            if let Some(buffer) = open_buffer(&job.projects, &job.vault.root.join(path), cx) {
                versions.push((
                    path.clone(),
                    buffer.read_with(cx, |buffer, _| buffer.version()),
                ));
                buffers.insert(path.clone(), buffer);
            }
        }
        if !versions.is_empty() && !job.full_scan {
            cx.background_executor().timer(TYPING_QUIET).await;
        }
        let mut deferred = Vec::new();
        for (path, version) in versions {
            if let Some(buffer) = buffers.get(&path)
                && buffer.read_with(cx, |buffer, _| buffer.version() != version)
            {
                buffers.remove(&path);
                dirty.remove(&path);
                deferred.push(path);
            }
        }

        #[cfg(test)]
        let mut reads = 0;
        for path in &dirty {
            let abs = job.vault.root.join(path);
            let mut mtime = match mtimes.get(path) {
                Some(mtime) => *mtime,
                None => mtime_of(&job.fs, &abs).await,
            };
            let text = match buffers.get(path) {
                Some(buffer) => {
                    let (text, unsaved) =
                        buffer.read_with(cx, |buffer, _| (buffer.text(), buffer.is_dirty()));
                    // What an unsaved buffer holds is not on disk, so the
                    // next startup reads the file again.
                    if unsaved {
                        mtime = None;
                    }
                    Some(text)
                }
                None if mtime.is_some() => match job.fs.load(&abs).await {
                    Ok(text) => Some(text),
                    Err(error) => {
                        // An unreadable note is not a deleted one: its lines
                        // stay until it reads again.
                        errors.push(format!("{path}: {error:#}"));
                        continue;
                    }
                },
                None => None,
            };
            #[cfg(test)]
            {
                reads += 1;
            }
            match text {
                Some(text) => {
                    let lines = parse_note_tags(&text, path, &daily)
                        .into_iter()
                        .map(|tagged| ScanLine {
                            line: tagged.line,
                            tags: tagged.tags,
                            heading: tagged.heading,
                            text: tagged.text,
                            date: tagged.date,
                        })
                        .collect();
                    let modified = mtime
                        .and_then(local_day)
                        .or_else(|| Some(Local::now().date_naive()));
                    job.scan.insert(
                        path.clone(),
                        ScanEntry {
                            mtime,
                            modified,
                            lines,
                        },
                    );
                }
                None => {
                    job.scan.remove(path);
                }
            }
        }

        if job.scan != scan_before || job.rebuild {
            let cache = ScanCache {
                version: SCAN_VERSION,
                daily_dir: daily.dir.clone(),
                daily_filename: daily.filename.clone(),
                files: job.scan.clone(),
            };
            let written = async {
                let text = serde_json::to_string(&cache)?;
                if let Some(parent) = cache_path.parent() {
                    job.fs.create_dir(parent).await?;
                }
                job.fs.atomic_write(cache_path.clone(), text).await
            }
            .await;
            if let Err(error) = written {
                log::warn!("Thock tags: writing the scan cache: {error:#}");
                errors.push(format!("{}: {error:#}", cache_path.display()));
            }
        }

        JobResult {
            scan: job.scan,
            daily,
            deferred,
            errors,
            #[cfg(test)]
            reads,
        }
    }
}

/// A `tagged` call from the desk's own agent (V59 §5.4), read from the tool's
/// arguments. The desk agent works in the vault folder, so unlike the
/// bridge's tool it may ask for any tag, `health` included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentQuery {
    pub tag: String,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    pub limit: usize,
}

impl AgentQuery {
    const DEFAULT_LIMIT: usize = 50;
    const MAX_LIMIT: usize = 200;

    /// `{tag, since?, until?, limit?}`, or the sentence the agent gets back.
    pub fn from_arguments(arguments: &serde_json::Value) -> Result<Self, String> {
        let written = arguments
            .get("tag")
            .and_then(serde_json::Value::as_str)
            .ok_or("tagged needs a `tag`.")?;
        let tag = normalize_tag(written).ok_or_else(|| {
            format!(
                "`{}` is not a tag; a tag is a word like `health` or `health/alcohol`.",
                written.trim()
            )
        })?;
        let day = |name: &str| -> Result<Option<NaiveDate>, String> {
            match arguments.get(name).and_then(serde_json::Value::as_str) {
                Some(day) => NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d")
                    .map(Some)
                    .map_err(|_| format!("`{name}` must be a day, YYYY-MM-DD.")),
                None => Ok(None),
            }
        };
        let limit = arguments
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map(|limit| usize::try_from(limit).unwrap_or(Self::MAX_LIMIT))
            .unwrap_or(Self::DEFAULT_LIMIT)
            .clamp(1, Self::MAX_LIMIT);
        Ok(Self {
            tag,
            since: day("since")?,
            until: day("until")?,
            limit,
        })
    }

    /// The lines as the agent reads them: one per line, newest first, with
    /// the day, where it is, and the heading it sits under.
    pub fn answer(&self, service: &TagService) -> String {
        let lines = service.query(&self.tag, self.since, self.until, Some(self.limit));
        if lines.is_empty() {
            return format!("No lines are tagged #{}.", self.tag);
        }
        lines
            .iter()
            .map(|line| {
                let under = line
                    .heading
                    .as_ref()
                    .map(|heading| format!(" (under \"{heading}\")"))
                    .unwrap_or_default();
                format!(
                    "- {} `{}:{}`{under} {}",
                    line.date, line.path, line.line, line.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// One `TaggedLine` per tag per line, in path and line order.
fn flatten(scan: &BTreeMap<String, ScanEntry>) -> Vec<TaggedLine> {
    let mut lines = Vec::new();
    for (path, entry) in scan {
        for scanned in &entry.lines {
            let Some(date) = scanned.date.or(entry.modified) else {
                continue;
            };
            for tag in &scanned.tags {
                lines.push(TaggedLine {
                    tag: tag.clone(),
                    tags: scanned.tags.clone(),
                    path: path.clone(),
                    line: scanned.line + 1,
                    date,
                    heading: scanned.heading.clone(),
                    text: scanned.text.clone(),
                });
            }
        }
    }
    lines
}

fn local_day((seconds, nanos): (u64, u32)) -> Option<NaiveDate> {
    let seconds = i64::try_from(seconds).ok()?;
    let at: DateTime<Local> = DateTime::from_timestamp(seconds, nanos)?.into();
    Some(at.date_naive())
}

/// Resolves once the vault's worktree has finished its current scan, at once
/// when it isn't scanning.
pub(crate) async fn worktree_scanned(projects: &[Entity<Project>], cx: &mut AsyncApp) {
    let Some(project) = projects.first() else {
        return;
    };
    let scanned = project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next()?;
        Some(worktree.read(cx).as_local()?.scan_complete())
    });
    if let Some(scanned) = scanned {
        scanned.await;
    }
}

/// Every note the index reads, from the worktree, vault-relative: ignored
/// files are left out here and in file events alike.
pub(crate) fn list_notes(projects: &[Entity<Project>], cx: &mut AsyncApp) -> BTreeSet<String> {
    let Some(project) = projects.first() else {
        return BTreeSet::new();
    };
    project.read_with(cx, |project, cx| {
        let Some(worktree) = project.visible_worktrees(cx).next() else {
            return BTreeSet::new();
        };
        worktree
            .read(cx)
            .snapshot()
            .files(false, 0)
            .map(|entry| entry.path.as_unix_str().to_string())
            .filter(|path| is_tag_note(path))
            .collect()
    })
}

async fn mtime_of(fs: &Arc<dyn Fs>, path: &std::path::Path) -> Option<(u64, u32)> {
    let metadata = fs.metadata(path).await.ok()??;
    if metadata.is_dir {
        return None;
    }
    metadata.mtime.to_seconds_and_nanos_for_persistence()
}

fn open_buffer(
    projects: &[Entity<Project>],
    abs: &std::path::Path,
    cx: &mut AsyncApp,
) -> Option<Entity<Buffer>> {
    projects.iter().find_map(|project| {
        project.read_with(cx, |project, cx| {
            project
                .project_path_for_absolute_path(abs, cx)
                .and_then(|path| project.get_open_buffer(&path, cx))
        })
    })
}

/// Forgets every service, as closing every window would.
#[cfg(test)]
pub(crate) fn clear_services_for_test(cx: &mut App) {
    let services = cx.default_global::<GlobalTagServices>();
    services.by_project.clear();
    services.by_vault.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::VaultConfig;
    use chrono::TimeZone as _;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use settings::SettingsStore;
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;

    fn vault() -> Vault {
        Vault {
            root: PathBuf::from("/vault"),
            config: VaultConfig::default(),
        }
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    /// The day the fake file system stamps on the files the tests write.
    const FILE_DAY: &str = "2026-11-20";

    struct Setup {
        fs: Arc<FakeFs>,
        project: Entity<Project>,
        service: Entity<TagService>,
    }

    async fn setup(cx: &mut TestAppContext, tree: serde_json::Value) -> Setup {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = FakeFs::new(cx.executor());
        let noon = Local
            .from_local_datetime(&day(FILE_DAY).and_hms_opt(12, 0, 0).unwrap())
            .unwrap();
        fs.set_next_mtime(noon.into());
        fs.insert_tree("/vault", tree).await;
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        cx.run_until_parked();
        let service = cx.update(|cx| TagService::attach(vault(), &project, cx));
        settle(cx);
        Setup {
            fs,
            project,
            service,
        }
    }

    fn settle(cx: &mut TestAppContext) {
        for _ in 0..8 {
            cx.executor().advance_clock(TYPING_QUIET);
            cx.run_until_parked();
        }
    }

    async fn write(setup: &Setup, cx: &mut TestAppContext, path: &str, text: &str) {
        setup
            .fs
            .atomic_write(Path::new("/vault").join(path), text.to_string())
            .await
            .unwrap();
        settle(cx);
    }

    /// A second window's worth of service on the same disk, as after a restart.
    fn restart(setup: &Setup, cx: &mut TestAppContext) -> Entity<TagService> {
        cx.update(clear_services_for_test);
        let service = cx.update(|cx| TagService::attach(vault(), &setup.project, cx));
        settle(cx);
        service
    }

    fn summary(lines: &[TaggedLine]) -> Vec<(String, usize, String, String)> {
        lines
            .iter()
            .map(|line| {
                (
                    line.path.clone(),
                    line.line,
                    line.date.to_string(),
                    line.tag.clone(),
                )
            })
            .collect()
    }

    fn tree() -> serde_json::Value {
        json!({
            ".thock": {},
            "daily": {
                "2026-12-11.md": "# Friday\n\n## Journal\n\nTwo glasses of wine #health/alcohol\nslept badly #health #sleep\n",
            },
            "health": {
                "exams": { "blood.md": "---\ndate: 2026-10-14\n---\n# Blood panel\n\nlow vitamin D #health\n" },
            },
            "notes": {
                "log.md": "- 2026-12-09 headache #health\n- undated #health/headache\n",
                "plain.md": "nothing tagged, #123 a#b\n",
            },
            ".hidden": { "secret.md": "#health\n" },
            "templates": { "daily.md": "# {{date}}\n" },
        })
    }

    #[gpui::test]
    async fn lines_are_dated_and_queried_newest_first(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        setup.service.read_with(cx, |service, _| {
            assert!(service.is_loaded());
            let health = service.query("health", None, None, None);
            assert_eq!(
                summary(&health),
                vec![
                    // The daily note's day.
                    (
                        "daily/2026-12-11.md".into(),
                        5,
                        "2026-12-11".into(),
                        "health/alcohol".into()
                    ),
                    (
                        "daily/2026-12-11.md".into(),
                        6,
                        "2026-12-11".into(),
                        "health".into()
                    ),
                    // A date opening the line.
                    (
                        "notes/log.md".into(),
                        1,
                        "2026-12-09".into(),
                        "health".into()
                    ),
                    // No date in the note: the file's modification day.
                    (
                        "notes/log.md".into(),
                        2,
                        FILE_DAY.into(),
                        "health/headache".into()
                    ),
                    // The front matter's `date:`.
                    (
                        "health/exams/blood.md".into(),
                        6,
                        "2026-10-14".into(),
                        "health".into()
                    ),
                ]
            );
            assert_eq!(health[0].heading.as_deref(), Some("Journal"));
            assert_eq!(health[0].text, "Two glasses of wine #health/alcohol");
            assert_eq!(health[1].tags, ["health", "sleep"], "every tag on the line");

            assert_eq!(
                summary(&service.query("#Health/Alcohol", None, None, None)),
                vec![(
                    "daily/2026-12-11.md".into(),
                    5,
                    "2026-12-11".into(),
                    "health/alcohol".into()
                )]
            );
            assert_eq!(service.query("sleep", None, None, None).len(), 1);
            assert!(service.query("heal", None, None, None).is_empty());
            assert!(service.query("health/", None, None, None).is_empty());
            assert_eq!(
                summary(&service.query(
                    "health",
                    Some(day("2026-11-01")),
                    Some(day("2026-12-10")),
                    None
                )),
                vec![
                    (
                        "notes/log.md".into(),
                        1,
                        "2026-12-09".into(),
                        "health".into()
                    ),
                    (
                        "notes/log.md".into(),
                        2,
                        FILE_DAY.into(),
                        "health/headache".into()
                    ),
                ]
            );
            assert_eq!(service.query("health", None, None, Some(2)).len(), 2);
        });
        assert!(
            setup
                .fs
                .is_file(Path::new("/vault/.thock/cache/tags/scan.json"))
                .await
        );
    }

    #[gpui::test]
    async fn a_cache_hit_reads_nothing_and_a_bad_cache_reads_everything(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        // Every `.md` outside dot-folders, the template included.
        let notes = 5;
        setup
            .service
            .read_with(cx, |service, _| assert_eq!(service.reads, notes));
        let expected = setup
            .service
            .read_with(cx, |service, _| service.query("health", None, None, None));

        let service = restart(&setup, cx);
        service.read_with(cx, |service, _| {
            assert_eq!(service.reads, 0, "every mtime matched the cache");
            assert_eq!(service.query("health", None, None, None), expected);
        });

        let cache = Path::new("/vault/.thock/cache/tags/scan.json");
        for broken in ["not json", "{\"version\": 999, \"files\": {}}"] {
            setup
                .fs
                .atomic_write(cache.to_path_buf(), broken.to_string())
                .await
                .unwrap();
            let service = restart(&setup, cx);
            service.read_with(cx, |service, _| {
                assert_eq!(service.reads, notes, "{broken}: read every note again");
                assert_eq!(service.error(), None, "{broken}: never an error");
                assert_eq!(service.query("health", None, None, None), expected);
            });
        }
        setup
            .fs
            .remove_file(cache, Default::default())
            .await
            .unwrap();
        let service = restart(&setup, cx);
        service.read_with(cx, |service, _| assert_eq!(service.reads, notes));
    }

    /// A launch as the app does it: the service attaches when the workspace
    /// opens, before the worktree's first scan reports every file (the
    /// vault's `config.toml` among them) as `Loaded`.
    async fn launch(fs: &Arc<FakeFs>, vault: Vault, cx: &mut TestAppContext) -> Entity<TagService> {
        cx.update(clear_services_for_test);
        let project = Project::test(fs.clone(), [Path::new("/vault")], cx).await;
        let service = cx.update(|cx| TagService::attach(vault, &project, cx));
        settle(cx);
        service
    }

    #[gpui::test]
    async fn the_cache_survives_a_launch_and_follows_the_daily_table(cx: &mut TestAppContext) {
        let mut tree = tree();
        tree[".thock"] = json!({ "config.toml": "schema = 1\n" });
        let setup = setup(cx, tree).await;
        setup
            .service
            .read_with(cx, |service, _| assert_eq!(service.reads, 5));
        // `Project::test` finishes the worktree scan before a service can
        // subscribe, so the launch's `Loaded` event for `config.toml` is
        // modelled by another event on it: one that leaves `[daily]` alone
        // reads nothing.
        setup
            .fs
            .atomic_write(
                PathBuf::from("/vault/.thock/config.toml"),
                "schema = 1\n# touched\n".into(),
            )
            .await
            .unwrap();
        settle(cx);
        setup.service.read_with(cx, |service, _| {
            assert_eq!(service.reads, 5, "a config event alone reads nothing")
        });

        let service = launch(&setup.fs, vault(), cx).await;
        service.read_with(cx, |service, _| {
            assert_eq!(
                service.reads, 0,
                "config.toml's Loaded event kept the cache"
            );
            assert_eq!(service.query("health", None, None, None).len(), 5);
        });
        // `[daily]` moved while Thock was closed: the cache was dated under
        // the old table, so every note is read again and `daily/` notes are
        // no longer daily notes.
        let mut moved = vault();
        moved.config.daily.dir = "journal".into();
        let service = launch(&setup.fs, moved, cx).await;
        service.read_with(cx, |service, _| {
            assert_eq!(service.reads, 5);
            let wine = service.query("health/alcohol", None, None, None);
            assert_eq!(wine[0].date, day(FILE_DAY), "dated by its file now");
        });
    }

    #[gpui::test]
    async fn edits_emit_a_change_and_move_the_lines(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        let changes = Rc::new(Cell::new(0));
        let _subscription = cx.update(|cx| {
            let changes = changes.clone();
            cx.subscribe(&setup.service, move |_, event: &TagEvent, _| {
                assert_eq!(*event, TagEvent::Changed);
                changes.set(changes.get() + 1);
            })
        });

        write(
            &setup,
            cx,
            "notes/plain.md",
            "now tagged #health/late-meal\n",
        )
        .await;
        assert_eq!(changes.get(), 1);
        setup.service.read_with(cx, |service, _| {
            assert_eq!(
                summary(&service.query("health/late-meal", None, None, None)),
                vec![(
                    "notes/plain.md".into(),
                    1,
                    FILE_DAY.into(),
                    "health/late-meal".into()
                )]
            );
        });

        // An edit that leaves the tags alone is quiet.
        write(
            &setup,
            cx,
            "notes/plain.md",
            "now tagged #health/late-meal\n\nmore words\n",
        )
        .await;
        assert_eq!(changes.get(), 1);

        setup
            .fs
            .remove_file(Path::new("/vault/daily/2026-12-11.md"), Default::default())
            .await
            .unwrap();
        settle(cx);
        assert_eq!(changes.get(), 2);
        setup.service.read_with(cx, |service, _| {
            assert!(service.query("sleep", None, None, None).is_empty());
        });

        // Notes in dot-folders never count.
        write(&setup, cx, ".hidden/new.md", "#sleep\n").await;
        assert_eq!(changes.get(), 2);
    }

    #[gpui::test]
    async fn rebuild_reads_every_note_again(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        let rebuilt = setup.service.update(cx, |service, cx| service.rebuild(cx));
        settle(cx);
        rebuilt.await.unwrap();
        setup.service.read_with(cx, |service, _| {
            assert_eq!(service.reads, 10, "the first scan, then every note again");
            assert_eq!(service.query("health", None, None, None).len(), 5);
        });
    }

    #[gpui::test]
    async fn the_desk_agent_reads_any_tag_health_included(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        let query = AgentQuery::from_arguments(
            &json!({"tag": "#Health", "since": "2026-12-01", "limit": 2}),
        )
        .unwrap();
        assert_eq!(
            query,
            AgentQuery {
                tag: "health".into(),
                since: Some(day("2026-12-01")),
                until: None,
                limit: 2,
            }
        );
        setup.service.read_with(cx, |service, _| {
            assert_eq!(
                query.answer(service),
                "- 2026-12-11 `daily/2026-12-11.md:5` (under \"Journal\") Two glasses of wine #health/alcohol\n\
                 - 2026-12-11 `daily/2026-12-11.md:6` (under \"Journal\") slept badly #health #sleep"
            );
            let none = AgentQuery::from_arguments(&json!({"tag": "garden"})).unwrap();
            assert_eq!(none.answer(service), "No lines are tagged #garden.");
        });
        assert_eq!(
            AgentQuery::from_arguments(&json!({"tag": "health/"})).unwrap_err(),
            "`health/` is not a tag; a tag is a word like `health` or `health/alcohol`."
        );
        assert_eq!(
            AgentQuery::from_arguments(&json!({"tag": "health", "until": "soon"})).unwrap_err(),
            "`until` must be a day, YYYY-MM-DD."
        );
        assert_eq!(
            AgentQuery::from_arguments(&json!({"tag": "x", "limit": 9999}))
                .unwrap()
                .limit,
            200
        );
    }

    #[gpui::test]
    async fn ignored_notes_never_count(cx: &mut TestAppContext) {
        let mut tree = tree();
        tree[".git"] = json!({});
        tree[".gitignore"] = json!("drafts/\n");
        tree["drafts"] = json!({ "idea.md": "a thought #draft\n" });
        let setup = setup(cx, tree).await;
        // Opening the note makes the worktree load the ignored folder, so its
        // edits arrive as file events like any other note's.
        setup
            .project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/drafts/idea.md", cx)
            })
            .await
            .unwrap();
        write(&setup, cx, "drafts/idea.md", "edited #draft\n").await;
        setup.service.read_with(cx, |service, _| {
            assert!(service.query("draft", None, None, None).is_empty());
        });
        let rebuilt = setup.service.update(cx, |service, cx| service.rebuild(cx));
        settle(cx);
        rebuilt.await.unwrap();
        setup.service.read_with(cx, |service, _| {
            assert!(service.query("draft", None, None, None).is_empty());
            assert_eq!(service.query("health", None, None, None).len(), 5);
        });
    }

    #[gpui::test]
    async fn a_note_ignored_in_the_same_batch_is_never_read(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        setup.fs.pause_events();
        setup
            .fs
            .insert_file("/vault/notes/late.md", b"late #late\n".to_vec())
            .await;
        // Reported changed, then ignored, inside one batch window.
        setup.service.update(cx, |service, cx| {
            service.unverified.insert("notes/late.md".into());
            service.forget.insert("notes/late.md".into());
            service.schedule(cx);
        });
        cx.executor().advance_clock(BATCH_DELAY);
        cx.run_until_parked();
        setup.service.read_with(cx, |service, _| {
            assert!(service.query("late", None, None, None).is_empty());
        });
    }

    #[gpui::test]
    async fn an_open_note_is_read_only_after_typing_stops(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        let buffer = setup
            .project
            .update(cx, |project, cx| {
                project.open_local_buffer("/vault/notes/plain.md", cx)
            })
            .await
            .unwrap();
        let typed = |text: &str, cx: &mut TestAppContext| {
            buffer.update(cx, |buffer, cx| {
                let end = buffer.len();
                buffer.edit([(end..end, text)], None, cx)
            });
        };
        typed("ate late #first\n", cx);
        setup.service.update(cx, |service, cx| {
            service.dirty.insert("notes/plain.md".into());
            service.schedule(cx);
        });
        // The batch starts and waits for the buffer to be quiet; more typing
        // lands inside that wait, so the note is put off.
        cx.executor().advance_clock(BATCH_DELAY);
        cx.run_until_parked();
        typed("then #second\n", cx);
        cx.executor().advance_clock(TYPING_QUIET);
        cx.run_until_parked();
        setup.service.read_with(cx, |service, _| {
            assert!(service.query("first", None, None, None).is_empty());
        });
        // Quiet now: the next batch reads the buffer, unsaved text included.
        cx.executor().advance_clock(BATCH_DELAY);
        cx.run_until_parked();
        cx.executor().advance_clock(TYPING_QUIET);
        cx.run_until_parked();
        setup.service.read_with(cx, |service, _| {
            assert_eq!(service.query("first", None, None, None).len(), 1);
            assert_eq!(service.query("second", None, None, None).len(), 1);
        });
    }

    async fn workspace_for(
        setup: &Setup,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, gpui::VisualTestContext) {
        cx.update(|cx| {
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(setup.project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            gpui::Focusable::focus_handle(workspace, cx).focus(window, cx);
        });
        (workspace, cx.clone())
    }

    fn rebuild_from_the_palette(cx: &mut gpui::VisualTestContext) {
        cx.dispatch_action(RebuildTags);
        for _ in 0..8 {
            cx.executor().advance_clock(TYPING_QUIET);
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn the_rebuild_action_runs_from_the_workspace(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        let (workspace, mut cx) = workspace_for(&setup, cx).await;
        rebuild_from_the_palette(&mut cx);
        setup.service.read_with(&cx, |service, _| {
            assert_eq!(service.reads, 10);
            assert_eq!(service.error(), None);
        });
        workspace.read_with(&cx, |workspace, _| {
            assert!(workspace.notification_ids().is_empty());
        });
    }

    #[gpui::test]
    async fn a_failed_rebuild_is_shown_in_the_workspace(cx: &mut TestAppContext) {
        let setup = setup(cx, tree()).await;
        // Not UTF-8, so the note can't be read as text.
        setup
            .fs
            .insert_file("/vault/notes/broken.md", vec![0xff, 0xfe, b'\n'])
            .await;
        let (workspace, mut cx) = workspace_for(&setup, cx).await;
        rebuild_from_the_palette(&mut cx);
        setup.service.read_with(&cx, |service, _| {
            let error = service.error().expect("the unreadable note is the error");
            assert!(error.starts_with("notes/broken.md:"), "{error}");
            assert_eq!(service.query("health", None, None, None).len(), 5);
        });
        workspace.read_with(&cx, |workspace, _| {
            assert_eq!(workspace.notification_ids().len(), 1);
        });
    }
}
