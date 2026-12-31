//! Invisible checkpoint history for Thock vaults (spec: v2-invisible-git).
//!
//! A background service that commits snapshots of the whole vault into a
//! hidden git repository whose git-dir is `<vault>/.thock/history`.
//! Because that directory is never named `.git`, Zed's worktree scanner never
//! discovers it, so it never appears in the git UI; isolation from any
//! user-managed `.git` comes from driving every command with explicit
//! `GIT_DIR`/`GIT_WORK_TREE` scoping. There is intentionally no user-facing
//! surface here: no panel, no actions, no notifications.

pub(crate) mod moved_history;

use anyhow::{Context as _, Result};
use chrono::Utc;
use fs::Fs;
use git::repository::{GitRepositoryCheckpoint, RealGitRepository};
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EntityId, Global,
    Subscription, Task,
};
use project::{Project, WorktreeId};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use util::ResultExt as _;
use workspace::Workspace;

use crate::vault::{HistoryConfig, VAULT_CONFIG_FILE, VAULT_MARKER_DIR, Vault, VaultStatus};
use crate::vault_role;

const HISTORY_DIR: &str = "history";
const CHECKPOINTS_BRANCH: &str = "checkpoints";
const CHECKPOINTS_REF: &str = "refs/heads/checkpoints";
const AUTHOR_NAME: &str = "Thock";
const AUTHOR_EMAIL: &str = "history@thock.local";
/// The history repo must always ignore its own git-dir — a snapshot would
/// otherwise include its own objects and grow without bound. So would one that
/// is on its way here or was put aside for it. `.git` is listed for clarity even
/// though git never tracks a directory with that name.
const BASE_EXCLUDES: &str =
    "/.thock/history/\n/.thock/history-incoming/\n/.thock/history-since-joining/\n/.git/\n";
const WAIT_AGAIN: Duration = Duration::from_millis(100);
const HEARTBEAT_POLL_INTERVAL: Duration = Duration::from_secs(60);

pub fn init(cx: &mut App) {
    // The same bundled-git resolution Zed itself uses; outside bundled macOS
    // builds the service falls back to the system `git`.
    let bundled_git_binary_path =
        if cfg!(target_os = "macos") && option_env!("ZED_BUNDLE").as_deref() == Some("true") {
            cx.path_for_auxiliary_executable("git").log_err()
        } else {
            None
        };
    cx.observe_new(move |workspace: &mut Workspace, _window, cx| {
        let project = workspace.project().clone();
        if !project.read(cx).is_local() {
            return;
        }
        let service =
            cx.new(|cx| HistoryService::new(project.clone(), bundled_git_binary_path.clone(), cx));
        let project_id = project.entity_id();
        cx.default_global::<GlobalHistoryServices>()
            .0
            .insert(project_id, service);
        cx.on_release(move |_, cx| {
            cx.default_global::<GlobalHistoryServices>()
                .0
                .remove(&project_id);
        })
        .detach();
    })
    .detach();
}

/// Takes a restore point of every vault in the project right before an AI
/// writes to it (spec §6.2), so whatever the AI does is one restore away. Both
/// agent panels (`agent_panel`, `chat_panel`) call it before each session, and
/// vault sync before applying a batch of writes from the phone. A no-op when
/// the project has no history service.
pub fn checkpoint_before_ai_write(project: &Entity<Project>, cx: &mut App) {
    let service = cx
        .default_global::<GlobalHistoryServices>()
        .0
        .get(&project.entity_id())
        .cloned();
    if let Some(service) = service {
        service.update(cx, |service, cx| {
            service.checkpoint_all(CheckpointTrigger::PreAiWrite, cx)
        });
    }
}

/// Takes the restore point that a handover starts from, and waits for it.
pub(crate) async fn checkpoint_for_handover(project: &Entity<Project>, cx: &mut AsyncApp) {
    let service = cx.update(|cx| {
        cx.default_global::<GlobalHistoryServices>()
            .0
            .get(&project.entity_id())
            .cloned()
    });
    let Some(service) = service else {
        return;
    };
    service.update(cx, |service, cx| {
        service.checkpoint_all(CheckpointTrigger::Handover, cx)
    });
    while service.read_with(cx, |service, _| {
        service.vaults.values().any(|vault| vault.in_flight)
    }) {
        cx.background_executor().timer(WAIT_AGAIN).await;
    }
}

/// Keeps the history of an open project, as [`init`] does for a window's.
#[cfg(test)]
pub(crate) fn attach_for_test(project: &Entity<Project>, cx: &mut App) {
    let service = cx.new(|cx| HistoryService::new(project.clone(), None, cx));
    cx.default_global::<GlobalHistoryServices>()
        .0
        .insert(project.entity_id(), service);
}

/// The vaults whose history nobody may write to.
#[derive(Default)]
struct PausedHistories(HashSet<PathBuf>);

impl Global for PausedHistories {}

pub(crate) fn is_paused(root: &Path, cx: &App) -> bool {
    cx.try_global::<PausedHistories>()
        .is_some_and(|paused| paused.0.contains(root))
}

/// Stops the history of the vault in `root` until [`resume`], and waits until
/// nothing is written to it any more.
pub(crate) async fn pause(root: &Path, cx: &mut AsyncApp) {
    cx.update(|cx| {
        cx.default_global::<PausedHistories>()
            .0
            .insert(root.to_path_buf());
    });
    loop {
        let is_busy = cx.update(|cx| {
            let services = cx.default_global::<GlobalHistoryServices>().0.clone();
            let mut is_busy = false;
            for service in services.values() {
                is_busy |= service.update(cx, |service, _| service.let_go(root));
            }
            is_busy
        });
        if !is_busy {
            return;
        }
        cx.background_executor().timer(WAIT_AGAIN).await;
    }
}

pub(crate) fn resume(root: &Path, cx: &mut App) {
    cx.default_global::<PausedHistories>().0.remove(root);
    let services = cx.default_global::<GlobalHistoryServices>().0.clone();
    for service in services.values() {
        service.update(cx, |service, cx| service.sync_vaults(cx));
    }
}

#[derive(Default)]
struct GlobalHistoryServices(HashMap<EntityId, Entity<HistoryService>>);

impl Global for GlobalHistoryServices {}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CheckpointTrigger {
    Initial,
    Idle,
    Heartbeat,
    PreAiWrite,
    Handover,
    Close,
}

impl CheckpointTrigger {
    fn label(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Idle => "idle",
            Self::Heartbeat => "heartbeat",
            Self::PreAiWrite => "pre-ai-write",
            Self::Handover => "handover",
            Self::Close => "close",
        }
    }
}

enum HistoryPhase {
    Initializing,
    Ready(Arc<RealGitRepository>),
    Disabled,
}

struct VaultHistory {
    root: PathBuf,
    config: HistoryConfig,
    phase: HistoryPhase,
    /// Vault files changed since the last checkpoint attempt finished.
    dirty: bool,
    in_flight: bool,
    pending_trigger: Option<CheckpointTrigger>,
    last_checkpoint_at: Option<Instant>,
    /// Re-armed on every edit; fires the idle-debounce checkpoint. Replacing
    /// the task cancels the previous timer.
    idle_task: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

pub struct HistoryService {
    project: Entity<Project>,
    bundled_git_binary_path: Option<PathBuf>,
    executor: BackgroundExecutor,
    vaults: HashMap<WorktreeId, VaultHistory>,
    _subscriptions: Vec<Subscription>,
}

impl HistoryService {
    fn new(
        project: Entity<Project>,
        bundled_git_binary_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe(&project, Self::handle_project_event),
            cx.on_app_quit(Self::checkpoint_on_quit),
        ];
        let mut this = Self {
            project,
            bundled_git_binary_path,
            executor: cx.background_executor().clone(),
            vaults: HashMap::new(),
            _subscriptions: subscriptions,
        };
        this.sync_vaults(cx);
        this
    }

    fn handle_project_event(
        &mut self,
        _: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        match event {
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                self.sync_vaults(cx)
            }
            project::Event::WorktreeUpdatedEntries(worktree_id, changes) => {
                if changes
                    .iter()
                    .any(|(path, _, _)| path.as_unix_str() == vault_config_rel_path())
                {
                    self.sync_vaults(cx);
                }
                // Never treat our own repo's writes as edits, or every
                // checkpoint would schedule the next one forever.
                if changes
                    .iter()
                    .any(|(path, _, _)| !is_history_repo_path(path.as_unix_str()))
                {
                    self.note_edit(*worktree_id, cx);
                }
            }
            _ => {}
        }
    }

    /// Aligns the tracked vaults with the project's current visible worktrees,
    /// starting history for new vaults and dropping ones that disappeared or
    /// were disabled. Cheap enough to run on any worktree/config change.
    fn sync_vaults(&mut self, cx: &mut Context<Self>) {
        let worktrees: Vec<(WorktreeId, PathBuf)> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.abs_path().to_path_buf())
            })
            .collect();

        self.vaults
            .retain(|worktree_id, _| worktrees.iter().any(|(id, _)| id == worktree_id));

        for (worktree_id, root) in worktrees {
            let config = match Vault::detect(&root) {
                VaultStatus::Valid(vault)
                    if vault.config.history.enabled && !is_paused(&root, cx) =>
                {
                    vault.config.history
                }
                _ => {
                    self.vaults.remove(&worktree_id);
                    continue;
                }
            };
            match self.vaults.get_mut(&worktree_id) {
                Some(state) if state.root == root => state.config = config,
                _ => {
                    let state = self.start_vault(worktree_id, root, config, cx);
                    self.vaults.insert(worktree_id, state);
                }
            }
        }
    }

    /// Drops the vault in `root` unless its history is being written, which
    /// this returns.
    fn let_go(&mut self, root: &Path) -> bool {
        self.vaults.retain(|_, vault| {
            vault.pending_trigger = None;
            vault.idle_task = None;
            vault.root != root
                || vault.in_flight
                || matches!(vault.phase, HistoryPhase::Initializing)
        });
        self.vaults.values().any(|vault| vault.root == root)
    }

    fn start_vault(
        &self,
        worktree_id: WorktreeId,
        root: PathBuf,
        config: HistoryConfig,
        cx: &mut Context<Self>,
    ) -> VaultHistory {
        let git_dir = root.join(VAULT_MARKER_DIR).join(HISTORY_DIR);
        let fs = self.project.read(cx).fs().clone();
        let bundled_git_binary_path = self.bundled_git_binary_path.clone();
        let executor = self.executor.clone();

        let init_task = cx.spawn({
            let root = root.clone();
            async move |this, cx| {
                let result = cx
                    .background_spawn(open_or_init_repo(
                        fs,
                        git_dir,
                        root.clone(),
                        bundled_git_binary_path,
                        executor,
                    ))
                    .await;
                this.update(cx, |this, cx| {
                    let Some(state) = this.vaults.get_mut(&worktree_id) else {
                        return;
                    };
                    match result {
                        Ok(repository) => {
                            state.phase = HistoryPhase::Ready(repository);
                            this.try_checkpoint(worktree_id, CheckpointTrigger::Initial, cx);
                        }
                        Err(error) => {
                            log::warn!("Thock history disabled for {}: {error:#}", root.display());
                            state.phase = HistoryPhase::Disabled;
                        }
                    }
                })
                .ok();
            }
        });

        let heartbeat_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(HEARTBEAT_POLL_INTERVAL)
                    .await;
                let keep_going = this.update(cx, |this, cx| {
                    let Some(state) = this.vaults.get_mut(&worktree_id) else {
                        return false;
                    };
                    let due = state.dirty
                        && !state.in_flight
                        && matches!(state.phase, HistoryPhase::Ready(_))
                        && state
                            .last_checkpoint_at
                            .is_none_or(|at| at.elapsed() >= state.config.heartbeat);
                    if due {
                        this.try_checkpoint(worktree_id, CheckpointTrigger::Heartbeat, cx);
                    }
                    true
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        });

        VaultHistory {
            root,
            config,
            phase: HistoryPhase::Initializing,
            dirty: false,
            in_flight: false,
            pending_trigger: None,
            last_checkpoint_at: None,
            idle_task: None,
            _tasks: vec![init_task, heartbeat_task],
        }
    }

    fn note_edit(&mut self, worktree_id: WorktreeId, cx: &mut Context<Self>) {
        if vault_role::is_viewer(&self.project, cx) {
            return;
        }
        let Some(state) = self.vaults.get_mut(&worktree_id) else {
            return;
        };
        state.dirty = true;
        let debounce = state.config.idle_debounce;
        state.idle_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(debounce).await;
            this.update(cx, |this, cx| {
                this.try_checkpoint(worktree_id, CheckpointTrigger::Idle, cx)
            })
            .ok();
        }));
    }

    fn checkpoint_all(&mut self, trigger: CheckpointTrigger, cx: &mut Context<Self>) {
        let worktree_ids: Vec<WorktreeId> = self.vaults.keys().copied().collect();
        for worktree_id in worktree_ids {
            self.try_checkpoint(worktree_id, trigger, cx);
        }
    }

    fn try_checkpoint(
        &mut self,
        worktree_id: WorktreeId,
        trigger: CheckpointTrigger,
        cx: &mut Context<Self>,
    ) {
        // The Thock that acts for the vault sees every change of a file. Only
        // this one knows when an AI is about to write.
        if trigger != CheckpointTrigger::PreAiWrite && vault_role::is_viewer(&self.project, cx) {
            return;
        }
        let Some(state) = self.vaults.get_mut(&worktree_id) else {
            return;
        };
        let HistoryPhase::Ready(repository) = &state.phase else {
            return;
        };
        if is_paused(&state.root, cx) {
            return;
        }
        if state.in_flight {
            // Coalesce: at most one in-flight checkpoint plus one pending.
            state.pending_trigger = Some(trigger);
            return;
        }
        state.in_flight = true;
        state.dirty = false;
        state.idle_task = None;
        let checkpoint = checkpoint_future(repository, trigger, state.config.max_file_bytes);
        cx.spawn(async move |this, cx| {
            let result = checkpoint.await;
            this.update(cx, |this, cx| {
                this.finish_checkpoint(worktree_id, result, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_checkpoint(
        &mut self,
        worktree_id: WorktreeId,
        result: Result<Option<GitRepositoryCheckpoint>>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.vaults.get_mut(&worktree_id) else {
            return;
        };
        state.in_flight = false;
        match result {
            // A no-op (unchanged tree) still counts: the vault is known clean.
            Ok(_) => state.last_checkpoint_at = Some(Instant::now()),
            Err(error) => {
                log::debug!(
                    "Thock history: checkpoint of {} failed (will retry on the next trigger): {error:#}",
                    state.root.display()
                );
                // Prior history is intact; mark dirty so the heartbeat retries.
                state.dirty = true;
            }
        }
        if let Some(trigger) = state.pending_trigger.take() {
            self.try_checkpoint(worktree_id, trigger, cx);
        }
    }

    fn checkpoint_on_quit(&mut self, _: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let checkpoints: Vec<_> = self
            .vaults
            .values()
            .filter_map(|state| {
                if !state.dirty {
                    return None;
                }
                let HistoryPhase::Ready(repository) = &state.phase else {
                    return None;
                };
                Some(checkpoint_future(
                    repository,
                    CheckpointTrigger::Close,
                    state.config.max_file_bytes,
                ))
            })
            .collect();
        async move {
            for checkpoint in checkpoints {
                checkpoint.await.log_err();
            }
        }
    }
}

impl Drop for HistoryService {
    fn drop(&mut self) {
        // Workspace-close safety net (spec §6.2): best-effort and
        // fire-and-forget. The ref only advances on success, so dying
        // mid-write cannot damage existing history.
        for state in self.vaults.values() {
            if !state.dirty {
                continue;
            }
            let HistoryPhase::Ready(repository) = &state.phase else {
                continue;
            };
            let checkpoint = checkpoint_future(
                repository,
                CheckpointTrigger::Close,
                state.config.max_file_bytes,
            );
            self.executor
                .spawn(async move {
                    checkpoint.await.log_err();
                })
                .detach();
        }
    }
}

fn checkpoint_future(
    repository: &RealGitRepository,
    trigger: CheckpointTrigger,
    max_file_bytes: u64,
) -> impl Future<Output = Result<Option<GitRepositoryCheckpoint>>> + use<> {
    repository.checkpoint_onto_ref(
        CHECKPOINTS_REF.to_string(),
        format!(
            "checkpoint: {} {}",
            trigger.label(),
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        ),
        AUTHOR_NAME.to_string(),
        AUTHOR_EMAIL.to_string(),
        max_file_bytes,
    )
}

async fn open_or_init_repo(
    fs: Arc<dyn Fs>,
    git_dir: PathBuf,
    work_tree: PathBuf,
    bundled_git_binary_path: Option<PathBuf>,
    executor: BackgroundExecutor,
) -> Result<Arc<RealGitRepository>> {
    moved_history::adopt(&fs, &work_tree).await?;
    let system_git_binary_path = which::which("git").ok();
    if !fs.is_file(&git_dir.join("HEAD")).await {
        let git_binary_path = system_git_binary_path
            .as_deref()
            .or(bundled_git_binary_path.as_deref())
            .context("no git binary available")?;
        RealGitRepository::init_separate_git_dir(
            &git_dir,
            &work_tree,
            git_binary_path,
            CHECKPOINTS_BRANCH,
            executor.clone(),
        )
        .await?;
    }
    // Rewritten on every activation so the mandatory excludes are self-healing.
    let info_dir = git_dir.join("info");
    fs.create_dir(&info_dir).await?;
    fs.atomic_write(info_dir.join("exclude"), BASE_EXCLUDES.to_string())
        .await?;

    let repository = RealGitRepository::new_with_separate_git_dir(
        git_dir,
        work_tree,
        bundled_git_binary_path,
        system_git_binary_path,
        executor,
    )?;
    Ok(Arc::new(repository))
}

fn vault_config_rel_path() -> String {
    format!("{VAULT_MARKER_DIR}/{VAULT_CONFIG_FILE}")
}

fn is_history_repo_path(unix_path: &str) -> bool {
    // `/` ends the name of the folder, or `-incoming/` and the like do.
    unix_path
        .strip_prefix(".thock/history")
        .is_some_and(|rest| {
            let folder = rest.split('/').next().unwrap_or(rest);
            folder.is_empty() || folder == "-incoming" || folder == "-since-joining"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_repo_paths_are_filtered() {
        assert!(is_history_repo_path(".thock/history"));
        assert!(is_history_repo_path(".thock/history/objects/ab/cd"));
        assert!(!is_history_repo_path(".thock/config.toml"));
        assert!(is_history_repo_path(".thock/history-incoming/objects/ab"));
        assert!(is_history_repo_path(".thock/history-since-joining/HEAD"));
        assert!(!is_history_repo_path(".thock/history-notes.md"));
        assert!(!is_history_repo_path("daily/2026-07-21.md"));
    }

    /// A computer that edits a copy keeps a history of that copy for itself.
    #[gpui::test]
    async fn every_computer_keeps_a_history_of_its_own_files(cx: &mut gpui::TestAppContext) {
        use crate::vault_role::tests::{all_roles, vault_as};
        for role in all_roles() {
            let files = [(".thock/config.toml", "schema = 1\n"), ("a.md", "one\n")];
            let vault = vault_as(&role, &files, cx).await;
            let project = vault.project.clone();
            let service = cx.new(|cx| HistoryService::new(project, None, cx));
            crate::computer_link::tests::wait_until(cx, "a restore point is made", || {
                service.read_with(cx, |service, _| {
                    let mut vaults = service.vaults.values();
                    vaults.any(|vault| vault.last_checkpoint_at.is_some())
                })
            })
            .await;
        }
    }
}
