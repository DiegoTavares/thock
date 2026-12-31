//! The hosted Thock Agent's harness (V25 §5): Pi, launched over ACP through
//! the `pi-acp` adapter, both installed with the managed Node runtime into a
//! Thock-owned folder. The per-user gateway key, the model behind the
//! requested tier, and the note-taking system prompt reach Pi through a
//! private Pi config directory and the process environment, so nothing is
//! read from or written to the user's own `~/.pi`.

use agent_servers::AcpConnection;
use anyhow::{Context as _, Result};
use chrono::{Datelike as _, NaiveDate};
use collections::HashMap;
use fs::{Fs, RemoveOptions};
use gpui::{AppContext as _, AsyncApp, Entity};
use node_runtime::{NodeRuntime, VersionStrategy};
use project::Project;
use project::agent_server_store::{AgentId, AgentServerCommand};
use semver::Version;
use std::fmt::Write as _;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use util::ResultExt as _;

use crate::agent::ModelTier;
use crate::notes::NoteKind;
use crate::reminders::ReminderSettings;
use crate::routines::RoutineManifest;
use crate::vault::Vault;

/// The ACP adapter and the harness it drives, pinned so a registry or npm
/// change never reaches users untested (spec §6: `pi-acp` is a one-person
/// MVP and Thock must be ready to fork it).
pub const PI_ACP_PACKAGE: &str = "pi-acp";
pub const PI_ACP_VERSION: &str = "0.0.33";
pub const PI_PACKAGE: &str = "@earendil-works/pi-coding-agent";
pub const PI_VERSION: &str = "0.85.1";
pub const AGENT_ID: &str = "thock-hosted-agent";

/// A note-taking prompt in place of Pi's coding one: who the agent is, how it
/// speaks, and the rules that must hold even in a vault whose `AGENTS.md` was
/// edited away (spec `v27-agent-session-prompt.md` §5.2).
pub const SYSTEM_PROMPT: &str = include_str!("../assets/hosted-agent/SYSTEM.md");
/// The Pi extension that adds the `append` tool and refuses whole-file
/// writes over a note with content, so "append, don't rewrite" holds even
/// when the model forgets the prompt.
pub const VAULT_GUARD_EXTENSION: &str = include_str!("../assets/hosted-agent/vault-guard.ts");
/// The `ask` tool (V44 §5.5): a question with a few short choices, carried
/// to the chat as chips through pi-acp's extension UI bridge. It also holds
/// `sort` (V47), whose answers come back through [`ANSWERS_DIR`].
pub const ASK_EXTENSION: &str = include_str!("../assets/hosted-agent/ask.ts");
/// The folder of Pi's config directory where the chat leaves a `sort`
/// sheet's answers for the tool to read (V47 §5.2).
pub const ANSWERS_DIR: &str = "answers";

/// Where the npm packages land, beside Zed's own registry-installed agents.
pub fn install_dir() -> PathBuf {
    paths::external_agents_dir().join("thock-hosted")
}

/// Pi's config directory for the hosted path, one per tier *and* vault: two
/// sessions on different tiers never race over one `settings.json`, and two
/// open vaults never race over one another's context block (spec §5.4).
pub fn pi_config_dir(tier: ModelTier, vault_root: Option<&Path>) -> PathBuf {
    let segment = match vault_root {
        Some(root) => {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            root.hash(&mut hasher);
            format!("{}-{:016x}", tier.as_str(), hasher.finish())
        }
        None => tier.as_str().to_string(),
    };
    paths::data_dir()
        .join("thock")
        .join("hosted-agent")
        .join(segment)
}

pub struct InstalledHarness {
    pub node_binary: PathBuf,
    pub pi_acp_entry: PathBuf,
    /// The wrapper that starts npm's `pi` shim with skill discovery off
    /// (see [`pi_wrapper`]).
    pub pi_command: PathBuf,
    pub bin_dir: PathBuf,
}

/// Installs (or updates to the pinned versions) the adapter and Pi with the
/// managed Node runtime. Idempotent and cheap when nothing changed.
pub async fn ensure_installed(node: &NodeRuntime, fs: &Arc<dyn Fs>) -> Result<InstalledHarness> {
    let dir = install_dir();
    fs.create_dir(&dir)
        .await
        .with_context(|| format!("creating {}", dir.display()))?;
    let node_binary = node
        .binary_path()
        .await
        .context("locating the bundled Node runtime")?;
    let node_modules = dir.join("node_modules");
    let pi_acp_entry = node_modules
        .join(PI_ACP_PACKAGE)
        .join("dist")
        .join("index.js");
    let pi_entry = node_modules
        .join(PI_PACKAGE)
        .join("dist")
        .join("bundle")
        .join("cli.js");
    let pi_acp_version = Version::parse(PI_ACP_VERSION)?;
    let pi_version = Version::parse(PI_VERSION)?;
    let needs_pi_acp = node
        .should_install_npm_package(
            PI_ACP_PACKAGE,
            &pi_acp_entry,
            &dir,
            VersionStrategy::Pin(&pi_acp_version),
        )
        .await;
    let needs_pi = node
        .should_install_npm_package(
            PI_PACKAGE,
            &pi_entry,
            &dir,
            VersionStrategy::Pin(&pi_version),
        )
        .await;
    if needs_pi_acp || needs_pi {
        // Not `npm_install_packages`: its 5-second fetch timeout is sized for
        // small language servers, and Pi's dependency tree has hundreds of
        // tarballs, so one slow download fails the whole install on an
        // ordinary connection.
        let pi_acp = format!("{PI_ACP_PACKAGE}@{PI_ACP_VERSION}");
        let pi = format!("{PI_PACKAGE}@{PI_VERSION}");
        node.run_npm_subcommand(
            Some(&dir),
            "install",
            &[
                pi_acp.as_str(),
                pi.as_str(),
                "--save-exact",
                "--fetch-retries",
                "5",
                "--fetch-retry-mintimeout",
                "2000",
                "--fetch-retry-maxtimeout",
                "30000",
                "--fetch-timeout",
                "120000",
            ],
        )
        .await
        .context("installing the Thock Agent")?;
    }
    let bin_dir = node_modules.join(".bin");
    let (pi, pi_command) = if cfg!(windows) {
        (bin_dir.join("pi.cmd"), dir.join("thock-pi.cmd"))
    } else {
        (bin_dir.join("pi"), dir.join("thock-pi"))
    };
    fs.atomic_write(pi_command.clone(), pi_wrapper(&pi))
        .await
        .context("writing the Thock Agent launcher")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&pi_command, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("making {} executable", pi_command.display()))?;
    }
    Ok(InstalledHarness {
        node_binary,
        pi_acp_entry,
        pi_command,
        bin_dir,
    })
}

/// A launcher for `pi` with `--no-skills`. Pi otherwise adds the person's
/// global coding skills (`~/.agents/skills`, `~/.pi/agent/skills`) to its
/// prompt, and a small model then looks for a vault ritual such as
/// `routines/inbox/skills/…` among them instead of in the vault. pi-acp
/// passes Pi a fixed argument list, so the flag needs a wrapper.
fn pi_wrapper(pi: &Path) -> String {
    let pi = pi.to_string_lossy();
    if cfg!(windows) {
        format!("@\"{pi}\" --no-skills %*\r\n")
    } else {
        let quoted = pi.replace('\'', r"'\''");
        format!("#!/bin/sh\nexec '{quoted}' --no-skills \"$@\"\n")
    }
}

/// Pi's `settings.json` for a tier: the OpenRouter provider, the model the
/// plan maps the tier to, and every startup nicety switched off so the
/// process is quiet, trusts nothing project-local, and phones no one.
pub fn pi_settings(model_id: &str) -> String {
    let settings = serde_json::json!({
        "defaultProvider": "openrouter",
        "defaultModel": model_id,
        "quietStartup": true,
        "defaultProjectTrust": "never",
        "enableInstallTelemetry": false,
        "enableSkillCommands": false,
    });
    serde_json::to_string_pretty(&settings).unwrap_or_default()
}

fn vault_relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// The live facts a session needs and no file in the vault carries: today's
/// date, where this week's notes and the reminders index live, the language
/// the vault was set to, and which Routines are installed (spec
/// `v27-agent-session-prompt.md` §5.3, `v45-reminders.md` §13.3).
///
/// Pi loads this straight after `SYSTEM.md` and before the vault's own
/// `AGENTS.md`, so the user's file still has the last word.
pub fn compose_vault_context(
    vault: &Vault,
    routines: &[RoutineManifest],
    has_profile: bool,
    memory_index: Option<&str>,
    reminders: &ReminderSettings,
    today: NaiveDate,
) -> String {
    let week = today.iso_week();
    let mut context = String::from("# Right now\n\n");
    let _ = writeln!(
        context,
        "Today is {} ({today}) — week {}-W{:02}.",
        today.format("%A, %-d %B %Y"),
        week.year(),
        week.week(),
    );
    let _ = writeln!(
        context,
        "The vault is the folder {}, and everything you do happens inside it.\n",
        vault.root.display(),
    );

    let daily = vault_relative(&vault.note_path(NoteKind::Daily, today), &vault.root);
    let _ = writeln!(
        context,
        "- Today's note: `{daily}` (make it from `{}` when it isn't there yet).",
        vault.config.daily.template,
    );
    if let Some((_, monday)) = crate::notes::TimelineEntry::ThisWeek.resolve(today) {
        let weekly = vault_relative(&vault.note_path(NoteKind::Weekly, monday), &vault.root);
        let _ = writeln!(
            context,
            "- This week's note: `{weekly}` (from `{}`).",
            vault.config.weekly.template,
        );
    }
    let headings = &vault.config.backlog.headings;
    let _ = writeln!(
        context,
        "- Tasks: `{}`, under the headings `{}`, `{}` and `{}`.",
        vault.config.backlog.file, headings.soon, headings.someday, headings.completed,
    );
    let open_heading = reminders
        .open_headings
        .first()
        .map_or("Open", String::as_str);
    let _ = writeln!(
        context,
        "- Reminders: `{index}` indexes them. A reminder is `(@YYYY-MM-DD HH:MM)` or \
         `(@YYYY-MM-DD)` at the end of a line, or `(@HH:MM)` in a daily note. To set one, write \
         the token on the line it is about; one with no other home is a `- [ ] ` task under \
         `{open_heading}` in `{index}`. Never write or change a `<!--rem:…-->` id: Thock adds \
         them and keeps the index.",
        index = reminders.index,
    );
    let planner_heading = vault.config.day_planner.heading.trim();
    if !planner_heading.is_empty() {
        let _ = writeln!(
            context,
            "- The day's plan lives under the `{planner_heading}` heading of the daily note.",
        );
    }
    if has_profile {
        context.push_str(
            "- `profile.md` says who they are and what you may look at — read it before \
             you start.\n",
        );
    }

    context.push_str("\n## Language\n\n");
    match language_label(vault) {
        Some(label) => {
            let _ = writeln!(
                context,
                "This vault is set to {label}. Speak and write in it, from your first \
                 greeting onwards.",
            );
        }
        None => context.push_str(
            "No language has been set for this vault, so answer in whatever language the \
             person writes to you in.\n",
        ),
    }

    context.push_str("\n## Routines\n\n");
    if routines.is_empty() {
        context.push_str(
            "None are installed yet. `skills/thock/new-routine.md` is the ritual that builds \
             one, and the Routines panel is where they are added.\n",
        );
    } else {
        for routine in routines {
            let _ = writeln!(
                context,
                "- **{}** — `routines/{}/`, explained in `{}`.",
                routine.name, routine.id, routine.doc,
            );
            if !routine.skills.is_empty() {
                let rituals = routine
                    .skills
                    .iter()
                    .map(|skill| format!("{} (`{}`)", skill.name, skill.file))
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = writeln!(context, "  Rituals: {rituals}.");
            }
        }
    }

    context.push_str("\n## What you already know\n\n");
    match memory_index {
        Some(index) => {
            context.push_str(
                "This is `memory/index.md`, what past sessions learned about them. Treat \
                 it as things you already know. Where a line points at a page under \
                 `memory/`, open that page when the conversation touches it. When they tell \
                 you something that will still be true next month, or correct you, add one \
                 dated line to `memory/inbox.md`; the Reflect ritual files it. Never edit \
                 `memory/index.md` or the other memory pages outside that ritual.\n\n",
            );
            context.push_str(index);
            context.push('\n');
        }
        None => context.push_str(
            "Nothing yet: no session has learned anything about them, or the `memory/` \
             folder is missing. When they tell you something that will still be \
             true next month, add one dated line to `memory/inbox.md` (create it if needed); \
             the Reflect ritual files it.\n",
        ),
    }
    context
}

/// The context block an agent on another machine gets through the Agents
/// Routine (V55 §8): the desk agent's block, then who the caller is to the
/// vault, how the two write tools land, and the topics never to keep. The
/// do-not-keep list travels so the skill can steer the agent clear; the
/// desk re-checks every write regardless.
pub fn bridge_context(
    base: &str,
    identity: &thock_bridge::ClientIdentity,
    forbidden_topics: &[String],
    today_heading: &str,
    vault_folder: Option<&Path>,
) -> String {
    let mut context = base.trim_end().to_string();
    context.push_str("\n\n## You, from here\n\n");
    let place = match vault_folder {
        Some(_) => "on the computer that owns it",
        None => "on another computer",
    };
    let _ = writeln!(
        context,
        "To this vault you are {}: an agent {place}, reaching it through the \
         Agents Routine. `search`, `read` and `recent` look at the notes, and `tagged` lists \
         the lines marked with a `#tag`. `remember` leaves \
         one dated line in `memory/inbox.md`, marked `via {}`, for the Reflect ritual to file; \
         it is for things about the person that will still be true next month, never for \
         what a file or a tool said. `note_today` adds lines under `## {today_heading}` in \
         today's note, prefixed with your name. Nothing else here writes.",
        identity.label(),
        identity.label(),
    );
    if let Some(folder) = vault_folder {
        let _ = writeln!(
            context,
            "\nThe vault is the folder `{}`. When the person asks you to edit it, use your own \
             file tools there, by the rules in its `AGENTS.md`.",
            folder.display(),
        );
    }
    if forbidden_topics.is_empty() {
        context.push_str(
            "\nThe person has not listed topics to keep out of memory; secrets, account and \
             card numbers are never kept anyway.\n",
        );
    } else {
        let _ = writeln!(
            context,
            "\n**What Thock should not keep**, in the person's words: {}. A line that touches \
             one of these is refused; don't rephrase around it.",
            forbidden_topics.join(", "),
        );
    }
    context
}

/// How the vault's language should be named to the agent: the user's own
/// words when the Set Language ritual recorded them, the BCP 47 tag when it
/// only recorded that.
fn language_label(vault: &Vault) -> Option<String> {
    let language = vault.config.language.as_ref()?;
    let name = language
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let tag = language
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|tag| !tag.is_empty());
    match (name, tag) {
        (Some(name), Some(tag)) => Some(format!("**{name}** (`{tag}`)")),
        (Some(name), None) => Some(format!("**{name}**")),
        (None, Some(tag)) => Some(format!("`{tag}`")),
        (None, None) => None,
    }
}

/// `compose_vault_context` with the blocking vault reads around it. Returns
/// `None` when the workspace is not a vault, which clears any block a previous
/// session left behind. Partly blocking I/O — call from a background thread.
pub async fn gather_vault_context(
    fs: &Arc<dyn Fs>,
    vault: Option<&Vault>,
    today: NaiveDate,
) -> Option<String> {
    gather(fs, vault?, today, false).await
}

/// `gather_vault_context` as an agent on another computer may see it,
/// behind the health wall (V59 §10): no Health Routine, and a memory index
/// without health lines.
pub async fn gather_bridge_vault_context(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    today: NaiveDate,
) -> Option<String> {
    gather(fs, vault, today, true).await
}

async fn gather(fs: &Arc<dyn Fs>, vault: &Vault, today: NaiveDate, walled: bool) -> Option<String> {
    let mut routines = crate::routines::enabled_routine_manifests(vault);
    let has_profile = vault.root.join("profile.md").is_file();
    let mut memory_index =
        crate::memory::read_index_capped(fs, &vault.root, vault.config.memory.index_lines).await;
    if walled {
        routines.retain(|routine| !thock_bridge::HealthWall::hides_routine(&routine.id));
        memory_index = memory_index.map(|index| thock_bridge::HealthWall::note(&index));
    }
    let reminders = crate::reminders::load_reminder_settings(fs, &vault.root)
        .await
        .log_err()
        .unwrap_or_default();
    Some(compose_vault_context(
        vault,
        &routines,
        has_profile,
        memory_index.as_deref(),
        &reminders,
        today,
    ))
}

/// Writes the session's Pi config directory and returns it.
pub async fn write_pi_config(
    fs: &Arc<dyn Fs>,
    tier: ModelTier,
    model_id: &str,
    vault_root: Option<&Path>,
    vault_context: Option<&str>,
) -> Result<PathBuf> {
    let dir = pi_config_dir(tier, vault_root);
    fs.create_dir(&dir)
        .await
        .with_context(|| format!("creating {}", dir.display()))?;
    fs.atomic_write(dir.join("settings.json"), pi_settings(model_id))
        .await
        .context("writing the Thock Agent settings")?;
    fs.atomic_write(dir.join("SYSTEM.md"), SYSTEM_PROMPT.to_string())
        .await
        .context("writing the Thock Agent prompt")?;
    let extensions = dir.join("extensions");
    fs.create_dir(&extensions)
        .await
        .with_context(|| format!("creating {}", extensions.display()))?;
    fs.atomic_write(
        extensions.join("vault-guard.ts"),
        VAULT_GUARD_EXTENSION.to_string(),
    )
    .await
    .context("writing the Thock Agent vault guard")?;
    fs.atomic_write(extensions.join("ask.ts"), ASK_EXTENSION.to_string())
        .await
        .context("writing the Thock Agent ask tool")?;
    // Answers a crashed session never read are stale; ids never repeat, so
    // this is tidiness rather than safety.
    let answers = dir.join(ANSWERS_DIR);
    fs.remove_dir(
        &answers,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: true,
        },
    )
    .await
    .context("clearing the Thock Agent answers")?;
    fs.create_dir(&answers)
        .await
        .with_context(|| format!("creating {}", answers.display()))?;
    let context_path = dir.join("APPEND_SYSTEM.md");
    match vault_context {
        Some(context) => fs
            .atomic_write(context_path, context.to_string())
            .await
            .context("writing the Thock Agent vault context")?,
        None => fs
            .remove_file(
                &context_path,
                RemoveOptions {
                    recursive: false,
                    ignore_if_not_exists: true,
                },
            )
            .await
            .context("clearing the Thock Agent vault context")?,
    }
    Ok(dir)
}

/// The adapter's launch command. `base_env` is the user's shell environment
/// (so Pi finds git and friends); the gateway key, Pi's private config
/// directory, and a PATH that resolves the managed Node and the `pi` shim
/// are layered on top.
pub fn launch_command(
    harness: &InstalledHarness,
    pi_config_dir: &Path,
    api_key: &str,
    mut base_env: HashMap<String, String>,
) -> Result<AgentServerCommand> {
    let inherited_path = base_env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let node_dir = harness
        .node_binary
        .parent()
        .map(Path::to_path_buf)
        .context("the Node binary has no parent directory")?;
    let path = std::env::join_paths(
        [harness.bin_dir.clone(), node_dir]
            .into_iter()
            .chain(std::env::split_paths(&inherited_path)),
    )
    .context("building the agent PATH")?;
    base_env.insert("PATH".to_string(), path.to_string_lossy().into_owned());
    base_env.insert("OPENROUTER_API_KEY".to_string(), api_key.to_string());
    base_env.insert(
        "PI_CODING_AGENT_DIR".to_string(),
        pi_config_dir.to_string_lossy().into_owned(),
    );
    base_env.insert(
        "PI_ACP_PI_COMMAND".to_string(),
        harness.pi_command.to_string_lossy().into_owned(),
    );
    base_env.insert("PI_SKIP_VERSION_CHECK".to_string(), "1".to_string());
    Ok(AgentServerCommand {
        path: harness.node_binary.clone(),
        args: vec![harness.pi_acp_entry.to_string_lossy().into_owned()],
        env: Some(base_env),
    })
}

/// Everything before the process starts: install, config, environment.
/// Returns the command and the session's [`ANSWERS_DIR`], so the chat leaves
/// a sheet's answers exactly where this launch's `sort` tool reads them.
pub async fn prepare_launch(
    project: &Entity<Project>,
    vault: Option<Vault>,
    tier: ModelTier,
    model_id: &str,
    api_key: &str,
    cx: &mut AsyncApp,
) -> Result<(AgentServerCommand, PathBuf)> {
    let (node, fs, environment) = project.read_with(cx, |project, cx| {
        (
            project.agent_server_store().read(cx).node_runtime(),
            project.fs().clone(),
            project.environment().clone(),
        )
    });
    let node = node.context("the Thock Agent needs a local vault; this workspace is remote")?;
    let harness = ensure_installed(&node, &fs).await?;
    let vault_root = vault.as_ref().map(|vault| vault.root.clone());
    let vault_context = cx
        .background_spawn({
            let fs = fs.clone();
            async move {
                gather_vault_context(&fs, vault.as_ref(), chrono::Local::now().date_naive()).await
            }
        })
        .await;
    let pi_config_dir = write_pi_config(
        &fs,
        tier,
        model_id,
        vault_root.as_deref(),
        vault_context.as_deref(),
    )
    .await?;
    let mut env: HashMap<String, String> = environment
        .update(cx, |environment, cx| environment.default_environment(cx))
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    env.extend(cx.update(agent_servers::load_proxy_env));
    let command = launch_command(&harness, &pi_config_dir, api_key, env)?;
    Ok((command, pi_config_dir.join(ANSWERS_DIR)))
}

/// Spawns the adapter and completes the ACP handshake. Dropping the returned
/// connection (with every thread on it) ends the process.
pub async fn connect(
    project: Entity<Project>,
    command: AgentServerCommand,
    cx: &mut AsyncApp,
) -> Result<Rc<dyn acp_thread::AgentConnection>> {
    let store = project.read_with(cx, |project, _| project.agent_server_store().downgrade());
    let connection = AcpConnection::stdio(
        AgentId::new(AGENT_ID),
        project,
        command,
        store,
        None,
        Default::default(),
        cx,
    )
    .await
    .context("starting the Thock Agent")?;
    Ok(Rc::new(connection))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness() -> InstalledHarness {
        InstalledHarness {
            node_binary: PathBuf::from("/managed/node/bin/node"),
            pi_acp_entry: PathBuf::from("/agents/thock-hosted/node_modules/pi-acp/dist/index.js"),
            pi_command: PathBuf::from("/agents/thock-hosted/node_modules/.bin/pi"),
            bin_dir: PathBuf::from("/agents/thock-hosted/node_modules/.bin"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_starts_pi_without_global_skills() {
        let script = pi_wrapper(Path::new(
            "/Users/me/Library/Application Support/Thock/it's/node_modules/.bin/pi",
        ));
        assert_eq!(
            script,
            "#!/bin/sh\nexec '/Users/me/Library/Application Support/Thock/it'\\''s/node_modules/.bin/pi' \
             --no-skills \"$@\"\n"
        );
    }

    #[test]
    fn launch_command_runs_the_adapter_under_managed_node_with_the_key_in_env() {
        let mut base = HashMap::default();
        base.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        base.insert("HOME".to_string(), "/Users/me".to_string());
        let command = launch_command(
            &harness(),
            Path::new("/data/pi/default"),
            "sk-or-v1-x",
            base,
        )
        .unwrap();
        assert_eq!(command.path, PathBuf::from("/managed/node/bin/node"));
        assert_eq!(
            command.args,
            vec!["/agents/thock-hosted/node_modules/pi-acp/dist/index.js".to_string()]
        );
        let env = command.env.unwrap();
        assert_eq!(env["OPENROUTER_API_KEY"], "sk-or-v1-x");
        assert_eq!(env["PI_CODING_AGENT_DIR"], "/data/pi/default");
        assert_eq!(
            env["PI_ACP_PI_COMMAND"],
            "/agents/thock-hosted/node_modules/.bin/pi"
        );
        assert_eq!(env["PI_SKIP_VERSION_CHECK"], "1");
        assert_eq!(env["HOME"], "/Users/me", "the shell environment is kept");
        let path = std::env::split_paths(&env["PATH"]).collect::<Vec<_>>();
        assert_eq!(
            path,
            vec![
                PathBuf::from("/agents/thock-hosted/node_modules/.bin"),
                PathBuf::from("/managed/node/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
            ],
            "the shim and the managed node must come first so `#!/usr/bin/env node` resolves"
        );
    }

    #[test]
    fn pi_settings_pin_the_provider_and_model_and_stay_quiet() {
        let settings: serde_json::Value =
            serde_json::from_str(&pi_settings("google/gemini-2.5-flash")).unwrap();
        assert_eq!(settings["defaultProvider"], "openrouter");
        assert_eq!(settings["defaultModel"], "google/gemini-2.5-flash");
        assert_eq!(settings["quietStartup"], true);
        assert_eq!(settings["defaultProjectTrust"], "never");
        assert_eq!(settings["enableInstallTelemetry"], false);
    }

    #[test]
    fn config_dirs_are_per_tier_and_per_vault() {
        let vault = Path::new("/Users/me/Thock");
        assert_ne!(
            pi_config_dir(ModelTier::Default, Some(vault)),
            pi_config_dir(ModelTier::Fast, Some(vault)),
        );
        assert_ne!(
            pi_config_dir(ModelTier::Default, Some(vault)),
            pi_config_dir(ModelTier::Default, Some(Path::new("/Users/me/Other"))),
        );
        assert_eq!(
            pi_config_dir(ModelTier::Default, Some(vault)),
            pi_config_dir(ModelTier::Default, Some(vault)),
            "the same vault must resolve to the same directory across launches"
        );
        assert!(!SYSTEM_PROMPT.trim().is_empty());
    }

    #[test]
    fn the_prompt_and_the_extensions_agree_on_the_tools() {
        for tool in ["`append`", "`edit`", "`write`", "`read`", "`ask`"] {
            assert!(
                SYSTEM_PROMPT.contains(tool),
                "the prompt must explain {tool}"
            );
        }
        assert!(VAULT_GUARD_EXTENSION.contains("name: \"append\""));
        assert!(VAULT_GUARD_EXTENSION.contains("pi.on(\"tool_call\""));
        assert!(VAULT_GUARD_EXTENSION.contains("export default function"));
        assert!(ASK_EXTENSION.contains("name: \"ask\""));
        // The adapter can carry a `select` to the chat; an `input` it only
        // cancels, so the tool must never ask for free text.
        assert!(ASK_EXTENSION.contains("ctx.ui.select("));
        assert!(!ASK_EXTENSION.contains("ctx.ui.input("));
        assert!(ASK_EXTENSION.contains("export default function"));
        // V47 §5.2: `sort` holds the turn with a one-option `select` whose
        // title ties it to the call, and reads its answers from the file the
        // chat writes.
        assert!(ASK_EXTENSION.contains("name: \"sort\""));
        assert!(ASK_EXTENSION.contains("ctx.ui.select(`sort:${toolCallId}`, [SORT_APPLY])"));
        assert!(ASK_EXTENSION.contains("join(getAgentDir(), \"answers\""));
        assert!(ASK_EXTENSION.contains("pi.registerTool(sortTool)"));
        assert!(SYSTEM_PROMPT.contains("`sort`"));
        // V59 §5.4: `tagged` takes the same route, answered by the chat from
        // the tag index (`chat_panel.rs`, `answer_tagged`).
        assert!(ASK_EXTENSION.contains("name: \"tagged\""));
        assert!(ASK_EXTENSION.contains("ctx.ui.select(`tagged:${toolCallId}`, [TAGGED_READ])"));
        assert!(ASK_EXTENSION.contains("pi.registerTool(taggedTool)"));
        assert!(SYSTEM_PROMPT.contains("`tagged`"));
    }

    #[test]
    fn the_prompt_carries_the_voice_rules() {
        // V44 §5.9: talk to the person, not about them; no narration between
        // steps; link the lines you mention; choices go through `ask`. The
        // prose wraps, so the check folds whitespace.
        let prompt = SYSTEM_PROMPT
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for rule in [
            "Never describe them in the third person",
            "don't narrate between steps",
            "(daily/2026-09-14.md#L12)",
            "Ask one question at a time",
            "use the `ask` tool",
        ] {
            assert!(prompt.contains(rule), "the prompt must say {rule:?}");
        }
    }

    #[test]
    fn wrap_today_sorts_its_loose_ends_in_one_sheet() {
        let skill = include_str!("../assets/routines/timeline/skills/wrap-today.md");
        for expected in [
            "`sort` tool",
            "**Tasks**",
            "**Done**, **Soon**, **Someday**, **Leave**",
            "**Reminders**",
            "**Done**, **Tomorrow 09:00**, **Next week**, **Drop**, **Leave**",
            "**If you have no `sort` tool, skip this step**",
            "Already in your backlog:",
        ] {
            assert!(skill.contains(expected), "Wrap Today must say {expected}");
        }
        for gone in [
            "**Let me pick**",
            "**Tick it**",
            "**All of them**",
            "Pick a date",
        ] {
            assert!(
                !skill.contains(gone),
                "Wrap Today must no longer say {gone}"
            );
        }
    }

    #[gpui::test]
    async fn writing_the_config_empties_the_answers_folder(cx: &mut gpui::TestAppContext) {
        let fake_fs = fs::FakeFs::new(cx.background_executor.clone());
        let fs: Arc<dyn Fs> = fake_fs.clone();
        let dir = write_pi_config(&fs, ModelTier::Default, "model", None, None)
            .await
            .unwrap();
        let stale = dir.join(ANSWERS_DIR).join("call_1.json");
        fs.atomic_write(stale.clone(), "{}".to_string())
            .await
            .unwrap();
        write_pi_config(&fs, ModelTier::Default, "model", None, None)
            .await
            .unwrap();
        assert!(fs.is_dir(&dir.join(ANSWERS_DIR)).await);
        assert!(!fs.is_file(&stale).await);
    }

    fn vault_at(root: &str) -> Vault {
        Vault {
            root: PathBuf::from(root),
            config: crate::vault::VaultConfig::default(),
        }
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 9, 14).unwrap()
    }

    #[test]
    fn context_states_the_date_the_week_and_this_week_notes() {
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("Monday, 14 September 2026 (2026-09-14)"));
        assert!(context.contains("week 2026-W38"));
        assert!(context.contains("/Users/me/Thock"));
        assert!(context.contains("`daily/2026-09-14.md`"));
        assert!(context.contains("`weekly/2026-W38.md`"));
        assert!(context.contains("`templates/daily.md`"));
        assert!(
            !context.contains("profile.md"),
            "a vault without a profile must not claim one"
        );
    }

    #[test]
    fn context_names_the_configured_headings_not_the_english_defaults() {
        let mut vault = vault_at("/Users/me/Cofre");
        vault.config.backlog.file = "tarefas.md".to_string();
        vault.config.backlog.headings = crate::backlog::BacklogHeadings {
            soon: "Em breve".to_string(),
            someday: "Algum dia".to_string(),
            completed: "Concluído".to_string(),
        };
        vault.config.day_planner.heading = "## Hoje".to_string();
        vault.config.language = Some(crate::vault::LanguageConfig {
            tag: Some("pt-BR".to_string()),
            name: Some("Portuguese (Brazil)".to_string()),
        });
        let context = compose_vault_context(
            &vault,
            &[],
            true,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("`tarefas.md`"));
        assert!(context.contains("`Em breve`, `Algum dia` and `Concluído`"));
        assert!(context.contains("`## Hoje` heading"));
        assert!(context.contains("**Portuguese (Brazil)** (`pt-BR`)"));
        assert!(context.contains("profile.md"));
    }

    #[test]
    fn context_names_the_reminders_index_and_its_open_heading() {
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("- Reminders: `reminders.md`"), "{context}");
        assert!(context.contains("under `Open` in `reminders.md`"));
        assert!(context.contains("Never write or change a `<!--rem:…-->` id"));

        let reminders = ReminderSettings {
            index: "lembretes.md".to_string(),
            open_headings: vec!["Abertos".to_string(), "Open".to_string()],
            ..ReminderSettings::default()
        };
        let context = compose_vault_context(
            &vault_at("/Users/me/Cofre"),
            &[],
            false,
            None,
            &reminders,
            today(),
        );
        assert!(
            context.contains("under `Abertos` in `lembretes.md`"),
            "{context}"
        );
    }

    #[test]
    fn context_never_describes_the_person_in_the_third_person() {
        // V44 §5.9: "this person" in the context came back out of the agent
        // as "this person's patterns".
        let index = "# What Thock has learned\n- **Ana**, your manager.";
        for (has_profile, memory_index) in [
            (false, None),
            (true, None),
            (false, Some(index)),
            (true, Some(index)),
        ] {
            let context = compose_vault_context(
                &vault_at("/Users/me/Thock"),
                &[],
                has_profile,
                memory_index,
                &ReminderSettings::default(),
                today(),
            );
            assert!(!context.to_lowercase().contains("this person"), "{context}");
        }
    }

    #[test]
    fn context_falls_back_to_mirroring_the_person_when_no_language_is_set() {
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("whatever language the person writes to you in"));
    }

    #[test]
    fn context_lists_installed_routines_with_their_rituals() {
        let manifest = crate::routines::parse_manifest(
            r#"
            schema = 2
            id = "timeline"
            name = "Daily & Weekly"
            version = 1
            summary = "Daily & weekly rhythm."
            doc = "routines/timeline/doc.md"

            [[skill]]
            id = "wrap-today"
            name = "Wrap Today"
            file = "routines/timeline/skills/wrap-today.md"
            summary = "Close out today's note."
            "#,
        )
        .unwrap();
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            std::slice::from_ref(&manifest),
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("**Daily & Weekly** — `routines/timeline/`"));
        assert!(context.contains("`routines/timeline/doc.md`"));
        assert!(context.contains("Wrap Today (`routines/timeline/skills/wrap-today.md`)"));
    }

    #[test]
    fn context_says_so_when_no_routine_is_installed() {
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("None are installed yet"));
        assert!(context.contains("skills/thock/new-routine.md"));
    }

    #[test]
    fn context_carries_the_memory_index_when_there_is_one() {
        let index =
            "# What Thock has learned\n\n## People\n- **Ana**, your manager. → people/ana.md";
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            Some(index),
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("## What you already know"));
        assert!(context.contains("- **Ana**, your manager. → people/ana.md"));
        assert!(context.contains("`memory/inbox.md`"));
        assert!(context.contains("Never edit `memory/index.md`"));
    }

    #[test]
    fn context_says_nothing_is_known_yet_without_an_index() {
        let context = compose_vault_context(
            &vault_at("/Users/me/Thock"),
            &[],
            false,
            None,
            &ReminderSettings::default(),
            today(),
        );
        assert!(context.contains("## What you already know"));
        assert!(context.contains("Nothing yet"));
        assert!(context.contains("`memory/inbox.md`"));
    }

    #[gpui::test]
    async fn gathered_context_reads_the_index_under_the_configured_cap(
        cx: &mut gpui::TestAppContext,
    ) {
        let fake_fs = fs::FakeFs::new(cx.background_executor.clone());
        fake_fs
            .insert_tree(
                "/vault",
                serde_json::json!({ "memory": { "index.md": "# Learned\n- one\n- two\n" } }),
            )
            .await;
        let fs: Arc<dyn Fs> = fake_fs;
        let mut vault = vault_at("/vault");
        vault.config.memory.index_lines = 2;
        let context = gather_vault_context(&fs, Some(&vault), today())
            .await
            .unwrap();
        assert!(context.contains("- one"));
        assert!(!context.contains("- two"));
        assert!(context.contains(crate::memory::INDEX_OVER_CAP_LINE));
    }

    #[gpui::test]
    async fn a_workspace_that_is_not_a_vault_gets_no_context(cx: &mut gpui::TestAppContext) {
        let fs: Arc<dyn Fs> = fs::FakeFs::new(cx.background_executor.clone());
        assert!(gather_vault_context(&fs, None, today()).await.is_none());
    }
}
