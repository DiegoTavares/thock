//! Routines (V7 spec): life-domain bundles defined by a `routine.toml` file
//! living in the vault at `routines/<id>/routine.toml`. The app-shipped
//! catalog is one way such a file gets there; the user's own agent authoring
//! one is the other. Discovery, validation, activation, provenance (the hash
//! lockfile), and removal all treat both origins identically.

use ::fs::Fs;
use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::agent::ModelTier;
use crate::notes::{NoteKind, TimelineEntry};
use crate::vault::{OnboardingState, VAULT_MARKER_DIR, Vault, write_if_missing};

pub const TIMELINE_ROUTINE_ID: &str = "timeline";
pub const INBOX_ROUTINE_ID: &str = "inbox";
pub const LIFESTYLE_ROUTINE_ID: &str = "lifestyle";
pub const READING_ROUTINE_ID: &str = "reading";
pub const AGENTS_ROUTINE_ID: &str = "agents";
pub const HEALTH_ROUTINE_ID: &str = "health";
/// Vault-visible home of Routine definitions: `routines/<id>/routine.toml`.
pub const ROUTINES_DIR: &str = "routines";
pub const ROUTINE_MANIFEST_FILE: &str = "routine.toml";
/// App-owned provenance (`files.lock`) under `.thock/`.
pub const INSTALLED_ROUTINES_DIR: &str = "routines";
const FILES_LOCK_FILE: &str = "files.lock";
/// Where a newer shipped version of a user-edited file waits for the Update
/// Rituals ritual (V29): `.thock/pending/<vault-relative path>`.
pub const PENDING_UPDATES_DIR: &str = "pending";
/// Hashes of the shipped versions already staged or applied per path, so a
/// version the user declined is never staged twice (V29 §5.2).
const UPDATES_LOCK_FILE: &str = "updates.lock";
/// Hashes of the core files as last shipped, the core-file counterpart of a
/// Routine's `files.lock` (V29 §5.1).
const CORE_FILES_LOCK_FILE: &str = "core-files.lock";
pub const UPDATE_RITUALS_SKILL_PATH: &str = "skills/thock/update-rituals.md";
const UPDATE_RITUALS_SKILL: &str = include_str!("../assets/skills/update-rituals.md");
/// Pre-V7 provenance locations, migrated by `reconcile_vault`.
const LEGACY_INSTALLED_AREAS_DIR: &str = "areas";
const LEGACY_MANIFEST_FILE: &str = "manifest.toml";

/// Core-owned materialized files (not part of any Routine): the
/// `routine.toml` format reference agents read, the New Routine and Set
/// Profile rituals, and the vault-root agent instructions every CLI reads.
pub const ROUTINES_REFERENCE_PATH: &str = "routines/ROUTINES.md";
pub const NEW_ROUTINE_SKILL_PATH: &str = "skills/thock/new-routine.md";
pub const SET_LANGUAGE_SKILL_PATH: &str = "skills/thock/set-language.md";
pub const SET_PROFILE_SKILL_PATH: &str = "skills/thock/set-profile.md";
pub const CUSTOMIZE_APP_SKILL_PATH: &str = "skills/thock/customize-app.md";
pub const AGENT_INSTRUCTIONS_PATH: &str = "AGENTS.md";
const ROUTINES_REFERENCE: &str = include_str!("../assets/routines/ROUTINES.md");
const NEW_ROUTINE_SKILL: &str = include_str!("../assets/skills/new-routine.md");
const SET_LANGUAGE_SKILL: &str = include_str!("../assets/skills/set-language.md");
const SET_PROFILE_SKILL: &str = include_str!("../assets/skills/set-profile.md");
const CUSTOMIZE_APP_SKILL: &str = include_str!("../assets/skills/customize-app.md");
const AGENT_INSTRUCTIONS: &str = include_str!("../assets/AGENTS.md");

/// Per-CLI names for the vault-root instruction file, each linked to
/// `AGENTS.md`: Claude Code reads `CLAUDE.md`, Gemini CLI reads `GEMINI.md`
/// (and declined to read `AGENTS.md` by default); Codex, Jules and Cursor
/// read `AGENTS.md` natively.
const AGENT_INSTRUCTION_LINKS: &[&str] = &["CLAUDE.md", "GEMINI.md"];

const TIMELINE_MANIFEST: &str = include_str!("../assets/routines/timeline/routine.toml");
const TIMELINE_DOC: &str = include_str!("../assets/routines/timeline/doc.md");
const TIMELINE_WEEK_REVIEW_SKILL: &str =
    include_str!("../assets/routines/timeline/skills/week-review.md");
const TIMELINE_WRAP_TODAY_SKILL: &str =
    include_str!("../assets/routines/timeline/skills/wrap-today.md");
const TIMELINE_WRAP_YESTERDAY_SKILL: &str =
    include_str!("../assets/routines/timeline/skills/wrap-yesterday.md");
const TIMELINE_ONBOARDING_SKILL: &str =
    include_str!("../assets/routines/timeline/skills/onboarding.md");
const TIMELINE_REFLECT_SKILL: &str = include_str!("../assets/routines/timeline/skills/reflect.md");
const TIMELINE_CONNECT_GOOGLE_WORKSPACE_SKILL: &str =
    include_str!("../assets/routines/timeline/skills/connect-google-workspace.md");
const TIMELINE_DASHBOARD_HTML: &str = include_str!("../assets/routines/timeline/assets/index.html");
const TIMELINE_DASHBOARD_SEED: &str =
    include_str!("../assets/routines/timeline/assets/data.seed.js");

const INBOX_MANIFEST: &str = include_str!("../assets/routines/inbox/routine.toml");
const INBOX_DOC: &str = include_str!("../assets/routines/inbox/doc.md");
const INBOX_TRIAGE_POLICY: &str = include_str!("../assets/routines/inbox/triage-policy.md");
const INBOX_TRIAGE_SKILL: &str = include_str!("../assets/routines/inbox/skills/triage-inbox.md");
const INBOX_SETUP_SKILL: &str = include_str!("../assets/routines/inbox/skills/setup-inbox.md");
const INBOX_REFRESH_POLICY_SKILL: &str =
    include_str!("../assets/routines/inbox/skills/refresh-inbox-policy.md");

const READING_MANIFEST: &str = include_str!("../assets/routines/reading/routine.toml");
const READING_DOC: &str = include_str!("../assets/routines/reading/doc.md");
const READING_CONNECT_READWISE_SKILL: &str =
    include_str!("../assets/routines/reading/skills/connect-readwise.md");
const READING_WEEK_SKILL: &str = include_str!("../assets/routines/reading/skills/reading-week.md");

const AGENTS_MANIFEST: &str = include_str!("../assets/routines/agents/routine.toml");
const AGENTS_DOC: &str = include_str!("../assets/routines/agents/doc.md");
const AGENTS_AGENT_DOC: &str = include_str!("../assets/routines/agents/AGENT.md");
const AGENTS_CONNECT_SKILL: &str =
    include_str!("../assets/routines/agents/skills/connect-agent.md");
const AGENTS_MEMORY_SKILL: &str =
    include_str!("../assets/routines/agents/skills/thock-memory/SKILL.md");
const AGENTS_README_SEED: &str = include_str!("../assets/routines/agents/assets/agents-readme.md");

const HEALTH_MANIFEST: &str = include_str!("../assets/routines/health/routine.toml");
const HEALTH_DOC: &str = include_str!("../assets/routines/health/doc.md");
pub(crate) const HEALTH_CONVENTIONS: &str =
    include_str!("../assets/routines/health/conventions.md");
const HEALTH_CHECK_IN_SEED: &str = include_str!("../assets/routines/health/check-in.md");
const HEALTH_MEDICATIONS_SEED: &str = include_str!("../assets/routines/health/medications.md");
const HEALTH_NOTES_SEED: &str = include_str!("../assets/routines/health/notes.md");
pub(crate) const HEALTH_DASHBOARD_HTML: &str =
    include_str!("../assets/routines/health/assets/index.html");
const HEALTH_CHECK_SKILL: &str = include_str!("../assets/routines/health/skills/health-check.md");
pub(crate) const HEALTH_IMPORT_EXAM_SKILL: &str =
    include_str!("../assets/routines/health/skills/import-exam.md");
const HEALTH_SETUP_SKILL: &str = include_str!("../assets/routines/health/skills/setup-health.md");

const LIFESTYLE_MANIFEST: &str = include_str!("../assets/routines/lifestyle/routine.toml");
const LIFESTYLE_DOC: &str = include_str!("../assets/routines/lifestyle/doc.md");
const LIFESTYLE_COACH: &str = include_str!("../assets/routines/lifestyle/coach.md");
const LIFESTYLE_MONEY_RITUAL_SKILL: &str =
    include_str!("../assets/routines/lifestyle/skills/money-ritual.md");
const LIFESTYLE_PLAN_RECHECK_SKILL: &str =
    include_str!("../assets/routines/lifestyle/skills/plan-recheck.md");
const LIFESTYLE_CONNECT_FINANCE_DATA_SKILL: &str =
    include_str!("../assets/routines/lifestyle/skills/connect-finance-data.md");
const LIFESTYLE_SETUP_SKILL: &str =
    include_str!("../assets/routines/lifestyle/skills/set-up-lifestyle.md");
const LIFESTYLE_DASHBOARD_HTML: &str =
    include_str!("../assets/routines/lifestyle/assets/index.html");
const LIFESTYLE_DASHBOARD_SEED: &str =
    include_str!("../assets/routines/lifestyle/assets/data.seed.js");

/// The parsed shape of a `routine.toml` (V7 spec §6, schema 2). Parsing is
/// lenient-forward: unknown keys are collected and warned about, never fatal,
/// so agent typos produce a visible warning instead of a dead Routine.
#[derive(Debug, Deserialize)]
struct RoutineManifestContent {
    schema: Option<u32>,
    id: String,
    name: String,
    version: Option<u32>,
    summary: Option<String>,
    icon: Option<String>,
    doc: String,
    agent_doc: Option<String>,
    #[serde(default)]
    link: Vec<RoutineLinkContent>,
    #[serde(default)]
    scaffold: Vec<ScaffoldEntryContent>,
    #[serde(default)]
    skill: Vec<RoutineSkillContent>,
    #[serde(default)]
    collection: Vec<RoutineCollectionContent>,
    /// Deprecated schema-1 alias for `[[link]] kind = "browser"`.
    #[serde(default)]
    surface: Vec<RoutineSurfaceContent>,
    onboarding: Option<OnboardingContent>,
    #[serde(flatten)]
    unknown: toml::Table,
}

#[derive(Debug, Deserialize)]
struct OnboardingContent {
    skill: String,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl RoutineManifestContent {
    fn resolve(self) -> Result<RoutineManifest> {
        let mut warnings = Vec::new();
        collect_unknown_keys(&mut warnings, "", &self.unknown);
        let mut links = Vec::new();
        for link in self.link {
            links.push(link.resolve(&mut warnings));
        }
        for surface in self.surface {
            links.push(surface.resolve(&mut warnings));
        }
        let mut skills = Vec::new();
        for skill in self.skill {
            skills.push(skill.resolve(&mut warnings));
        }
        let mut collections: Vec<RoutineCollection> = Vec::new();
        for collection in self.collection {
            let collection = collection.resolve(&mut warnings);
            if collections
                .iter()
                .any(|existing| existing.id == collection.id)
            {
                warnings.push(format!(
                    "duplicate collection id {:?}; keeping the first",
                    collection.id
                ));
                continue;
            }
            collections.push(collection);
        }
        let mut scaffold = Vec::new();
        for entry in self.scaffold {
            scaffold.push(entry.resolve(&mut warnings)?);
        }
        if let Some(onboarding) = &self.onboarding {
            collect_unknown_keys(&mut warnings, "onboarding.", &onboarding.unknown);
        }
        validate_routine_id(&self.id)?;
        Ok(RoutineManifest {
            schema: self.schema.unwrap_or(1),
            id: self.id,
            name: self.name,
            version: self.version.unwrap_or(1),
            summary: self.summary.unwrap_or_default(),
            icon: self.icon,
            doc: self.doc,
            agent_doc: self.agent_doc,
            links,
            collections,
            scaffold,
            skills,
            onboarding: self.onboarding.map(|onboarding| RoutineOnboarding {
                skill: onboarding.skill,
            }),
            warnings,
        })
    }
}

fn collect_unknown_keys(warnings: &mut Vec<String>, prefix: &str, unknown: &toml::Table) {
    for key in unknown.keys() {
        warnings.push(format!("unknown key {prefix}{key}"));
    }
}

/// Routine ids double as directory and registry names, so keep them to a
/// predictable, path-safe shape.
fn validate_routine_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !valid {
        bail!("Routine id {id:?} must be lowercase letters, digits, '-', or '_'");
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct RoutineLinkContent {
    id: Option<String>,
    name: String,
    #[serde(default)]
    open: String,
    /// A named action to dispatch instead of opening a file (V41 §10), such
    /// as `thock::OpenInbox`.
    action: Option<String>,
    kind: Option<String>,
    icon: Option<String>,
    group: Option<String>,
    #[serde(default)]
    create: bool,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl RoutineLinkContent {
    fn resolve(self, warnings: &mut Vec<String>) -> RoutineLink {
        collect_unknown_keys(warnings, "link.", &self.unknown);
        let action = self.action.filter(|action| !action.trim().is_empty());
        if action.is_none() && self.open.trim().is_empty() {
            warnings.push(format!(
                "link {:?} has neither `open` nor `action`; it will do nothing",
                self.name
            ));
        }
        let kind = match self.kind.as_deref() {
            None | Some("editor") => LinkKind::Editor,
            Some("preview") => LinkKind::Preview,
            Some("browser") => LinkKind::Browser,
            Some(other) => {
                warnings.push(format!(
                    "unknown link kind {other:?} on {:?} (expected editor | preview | browser); \
                     opening in the editor",
                    self.name
                ));
                LinkKind::Editor
            }
        };
        RoutineLink {
            id: self
                .id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| slugify(&self.name)),
            name: self.name,
            open: self.open,
            action,
            kind,
            icon: self.icon.filter(|icon| !icon.is_empty()),
            group: self.group.filter(|group| !group.is_empty()),
            create: self.create,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RoutineCollectionContent {
    id: Option<String>,
    name: String,
    path: String,
    group_by: Option<String>,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl RoutineCollectionContent {
    fn resolve(self, warnings: &mut Vec<String>) -> RoutineCollection {
        collect_unknown_keys(warnings, "collection.", &self.unknown);
        RoutineCollection {
            id: self
                .id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| slugify(&self.name)),
            name: self.name,
            path: self.path.trim_end_matches('/').to_string(),
            group_by: self.group_by.filter(|field| !field.is_empty()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RoutineSurfaceContent {
    /// Schema 1's surface kind ("dashboard"); accepted and ignored — every
    /// surface maps to a browser link.
    #[allow(dead_code)]
    kind: Option<String>,
    name: String,
    open: String,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl RoutineSurfaceContent {
    fn resolve(self, warnings: &mut Vec<String>) -> RoutineLink {
        collect_unknown_keys(warnings, "surface.", &self.unknown);
        RoutineLink {
            id: slugify(&self.name),
            name: self.name,
            open: self.open,
            action: None,
            kind: LinkKind::Browser,
            icon: None,
            group: None,
            create: false,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ScaffoldEntryContent {
    kind: String,
    path: String,
    source: Option<String>,
    upgrade: Option<bool>,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl ScaffoldEntryContent {
    fn resolve(self, warnings: &mut Vec<String>) -> Result<ScaffoldEntry> {
        collect_unknown_keys(warnings, "scaffold.", &self.unknown);
        match self.kind.as_str() {
            "dir" => Ok(ScaffoldEntry::Dir { path: self.path }),
            "file" => Ok(ScaffoldEntry::File {
                path: self.path,
                source: self.source,
                upgrade: self.upgrade.unwrap_or(false),
            }),
            other => bail!("unknown scaffold kind {other:?} (expected \"dir\" or \"file\")"),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RoutineSkillContent {
    id: String,
    name: String,
    file: String,
    kind: Option<String>,
    model: Option<String>,
    summary: Option<String>,
    icon: Option<String>,
    #[serde(default)]
    reads: Vec<String>,
    #[serde(default)]
    writes: Vec<String>,
    #[serde(flatten)]
    unknown: toml::Table,
}

impl RoutineSkillContent {
    fn resolve(self, warnings: &mut Vec<String>) -> RoutineSkill {
        collect_unknown_keys(warnings, "skill.", &self.unknown);
        let kind = match self.kind.as_deref() {
            None | Some("ritual") => SkillKind::Ritual,
            Some("setup") => SkillKind::Setup,
            Some(other) => {
                warnings.push(format!(
                    "unknown skill kind {other:?} on {:?} (expected ritual | setup); \
                     listing it as a ritual",
                    self.name
                ));
                SkillKind::Ritual
            }
        };
        let model = match self.model.as_deref() {
            None | Some("default") => ModelTier::Default,
            Some("fast") => ModelTier::Fast,
            Some(other) => {
                warnings.push(format!(
                    "unknown skill model {other:?} on {:?} (expected default | fast); \
                     using the default model",
                    self.name
                ));
                ModelTier::Default
            }
        };
        RoutineSkill {
            id: self.id,
            name: self.name,
            file: self.file,
            kind,
            model,
            summary: self.summary.unwrap_or_default(),
            icon: self.icon.filter(|icon| !icon.is_empty()),
            reads: self.reads,
            writes: self.writes,
        }
    }
}

fn slugify(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutineManifest {
    pub schema: u32,
    pub id: String,
    pub name: String,
    pub version: u32,
    pub summary: String,
    /// Named icon from a small `IconName` subset; `None` or an unknown name
    /// falls back to `Blocks` (the panel owns the mapping).
    pub icon: Option<String>,
    /// Vault-relative path of the human explainer doc.
    pub doc: String,
    /// Vault-relative agent-facing conventions file (convention only; the
    /// app never injects it).
    pub agent_doc: Option<String>,
    /// The Routine's navigation rows, in order.
    pub links: Vec<RoutineLink>,
    /// Folders whose notes the panel lists as collapsible groups.
    pub collections: Vec<RoutineCollection>,
    pub scaffold: Vec<ScaffoldEntry>,
    pub skills: Vec<RoutineSkill>,
    /// The agentic-onboarding ritual (V5 §7.1), when the Routine ships one.
    pub onboarding: Option<RoutineOnboarding>,
    /// Non-fatal parse findings (unknown keys, unknown link kinds), surfaced
    /// as log lines so agent typos are visible rather than silently dropped.
    pub warnings: Vec<String>,
}

/// The `[onboarding]` manifest table: which materialized skill file the
/// auto-launched setup session reads. The file is also expected to appear as
/// a regular `[[skill]]` entry so materialization, removal, and the skills
/// list treat it like any other skill.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutineOnboarding {
    /// Vault-relative path of the onboarding skill file.
    pub skill: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// Open in a regular editor buffer.
    Editor,
    /// Open in rendered-markdown viewing mode.
    Preview,
    /// A vault HTML page in Thock's web pane where the platform has one (V61);
    /// a web address or any other file opens with the system handler.
    Browser,
}

impl LinkKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Editor => "editor",
            Self::Preview => "preview",
            Self::Browser => "browser",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutineLink {
    /// Stable handle for keybindings (`thock::OpenLink`); defaults to
    /// the slugified name.
    pub id: String,
    pub name: String,
    /// Vault-relative path, possibly containing date templates (§6). Empty
    /// when the link dispatches an `action` instead.
    pub open: String,
    /// A named action the row dispatches instead of opening `open` (V41
    /// §10), for a Routine whose destination is a Thock view.
    pub action: Option<String>,
    pub kind: LinkKind,
    /// Named icon overriding the row default; `None` or an unknown name
    /// falls back to the default for the link's kind (the panel owns the
    /// mapping).
    pub icon: Option<String>,
    /// Optional group label. Grouped links are demoted out of the panel's
    /// primary list into a collapsed disclosure row carrying this label, so
    /// a Routine can keep rarely-used destinations without spending rows on
    /// them (V11 §4).
    pub group: Option<String>,
    /// Create the target from the matching note template when missing,
    /// like the core Today action.
    pub create: bool,
}

/// A `[[collection]]`: every note directly inside a vault folder, listed by
/// title under one collapsed group row — optionally nested one level deeper
/// by a field the notes carry (frontmatter `key:` or a `- Key: value` line).
#[derive(Debug, Clone, PartialEq)]
pub struct RoutineCollection {
    /// Stable handle; entries are bindable as `thock::OpenLink` with link
    /// id `<collection id>/<note stem>`. Defaults to the slugified name.
    pub id: String,
    pub name: String,
    /// Vault-relative folder. Not recursive.
    pub path: String,
    pub group_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScaffoldEntry {
    Dir {
        path: String,
    },
    /// `path` is the vault-relative destination. `source` is the asset path
    /// within a catalog package; vault-authored Routines use bare
    /// declarations (`source = None`) feeding the lockfile and removal.
    File {
        path: String,
        source: Option<String>,
        /// Whether a newer shipped version replaces an unmodified copy in
        /// place, like a skill file (V29). Off by default: most scaffold
        /// files are seeds the user owns once written.
        upgrade: bool,
    },
}

/// What a skill is _for_, which decides where the panel puts it (V11 §3).
/// A ritual recurs and earns a row; a setup step runs once and lives behind
/// the section's collapsed Setup row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SkillKind {
    #[default]
    Ritual,
    Setup,
}

impl SkillKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ritual => "ritual",
            Self::Setup => "setup",
        }
    }

    pub fn is_setup(self) -> bool {
        matches!(self, Self::Setup)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutineSkill {
    pub id: String,
    pub name: String,
    /// Vault-relative path of the skill file.
    pub file: String,
    /// Recurring ritual (the default) or one-time setup step.
    pub kind: SkillKind,
    /// The model tier the launch command resolves against
    /// (`crate::agent::ConnectedAgent::command_for`); `model = "fast"` in
    /// the manifest marks mechanical skills.
    pub model: ModelTier,
    pub summary: String,
    /// Named icon overriding the row default; `None` or an unknown name
    /// falls back to the skill default (the panel owns the mapping).
    pub icon: Option<String>,
    /// Declared read scope; surfaced only, not enforced.
    pub reads: Vec<String>,
    /// Declared write scope; surfaced only, not enforced.
    pub writes: Vec<String>,
}

pub fn parse_manifest(manifest_toml: &str) -> Result<RoutineManifest> {
    toml::from_str::<RoutineManifestContent>(manifest_toml)
        .context("parsing routine.toml")?
        .resolve()
}

/// Renders a manifest back to `routine.toml` (schema 2). Used when migration
/// has to point a definition at preserved (user-modified) file paths; the
/// output carries no comments.
fn render_manifest_toml(manifest: &RoutineManifest) -> Result<String> {
    fn is_false(value: &bool) -> bool {
        !value
    }

    #[derive(Serialize)]
    struct LinkOut<'a> {
        id: &'a str,
        name: &'a str,
        open: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<&'a str>,
        kind: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        icon: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        group: Option<&'a str>,
        #[serde(skip_serializing_if = "is_false")]
        create: bool,
    }

    #[derive(Serialize)]
    struct CollectionOut<'a> {
        id: &'a str,
        name: &'a str,
        path: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        group_by: Option<&'a str>,
    }

    #[derive(Serialize)]
    struct ScaffoldOut<'a> {
        kind: &'a str,
        path: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<&'a str>,
        #[serde(skip_serializing_if = "is_false")]
        upgrade: bool,
    }

    #[derive(Serialize)]
    struct SkillOut<'a> {
        id: &'a str,
        name: &'a str,
        file: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<&'a str>,
        #[serde(skip_serializing_if = "str::is_empty")]
        summary: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        icon: Option<&'a str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        reads: &'a Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        writes: &'a Vec<String>,
    }

    #[derive(Serialize)]
    struct OnboardingOut<'a> {
        skill: &'a str,
    }

    #[derive(Serialize)]
    struct ManifestOut<'a> {
        schema: u32,
        id: &'a str,
        name: &'a str,
        version: u32,
        #[serde(skip_serializing_if = "str::is_empty")]
        summary: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        icon: Option<&'a str>,
        doc: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_doc: Option<&'a str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        link: Vec<LinkOut<'a>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        collection: Vec<CollectionOut<'a>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        scaffold: Vec<ScaffoldOut<'a>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        skill: Vec<SkillOut<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        onboarding: Option<OnboardingOut<'a>>,
    }

    let out = ManifestOut {
        schema: 2,
        id: &manifest.id,
        name: &manifest.name,
        version: manifest.version,
        summary: &manifest.summary,
        icon: manifest.icon.as_deref(),
        doc: &manifest.doc,
        agent_doc: manifest.agent_doc.as_deref(),
        link: manifest
            .links
            .iter()
            .map(|link| LinkOut {
                id: &link.id,
                name: &link.name,
                open: &link.open,
                action: link.action.as_deref(),
                kind: link.kind.as_str(),
                icon: link.icon.as_deref(),
                group: link.group.as_deref(),
                create: link.create,
            })
            .collect(),
        collection: manifest
            .collections
            .iter()
            .map(|collection| CollectionOut {
                id: &collection.id,
                name: &collection.name,
                path: &collection.path,
                group_by: collection.group_by.as_deref(),
            })
            .collect(),
        scaffold: manifest
            .scaffold
            .iter()
            .map(|entry| match entry {
                ScaffoldEntry::Dir { path } => ScaffoldOut {
                    kind: "dir",
                    path,
                    source: None,
                    upgrade: false,
                },
                ScaffoldEntry::File {
                    path,
                    source,
                    upgrade,
                } => ScaffoldOut {
                    kind: "file",
                    path,
                    source: source.as_deref(),
                    upgrade: *upgrade,
                },
            })
            .collect(),
        skill: manifest
            .skills
            .iter()
            .map(|skill| SkillOut {
                id: &skill.id,
                name: &skill.name,
                file: &skill.file,
                // The default stays absent so a re-rendered definition keeps
                // reading like the hand-written one.
                kind: skill.kind.is_setup().then(|| skill.kind.as_str()),
                model: (skill.model != ModelTier::Default).then(|| skill.model.as_str()),
                summary: &skill.summary,
                icon: skill.icon.as_deref(),
                reads: &skill.reads,
                writes: &skill.writes,
            })
            .collect(),
        onboarding: manifest
            .onboarding
            .as_ref()
            .map(|onboarding| OnboardingOut {
                skill: &onboarding.skill,
            }),
    };
    toml::to_string_pretty(&out).context("serializing routine.toml")
}

/// Vault-relative root under which Claude Code discovers project skills. Its
/// files are generated from the manifest, not shipped as static assets.
pub const CLAUDE_SKILLS_DIR: &str = ".claude/skills";

/// Vault-relative root under which Gemini CLI discovers project commands.
/// Generated from the manifest like the Claude bridges.
pub const GEMINI_COMMANDS_DIR: &str = ".gemini/commands";

/// A file a Routine ships into the vault, pairing the vault-relative
/// destination with the asset path inside the catalog package it came from
/// (when it has one).
struct DeclaredFile {
    /// Whether a newer shipped version may replace an unmodified copy in
    /// place, or be staged for the Update Rituals ritual when the user edited
    /// it (V29). Seeds like the dashboard's `data.js` are the user's data
    /// once written and never upgrade.
    upgradeable: bool,
    destination: String,
    source: Option<String>,
}

/// A slash-command bridge generated from a skill's manifest entry —
/// `.claude/skills/<id>/SKILL.md` for Claude Code, `.gemini/commands/<id>.toml`
/// for Gemini CLI. Each CLI only discovers commands under its own directory,
/// so every Routine skill gets a thin bridge per CLI whose body points back to
/// the canonical skill file — keeping one source of truth for the ritual
/// itself.
struct AgentBridge {
    destination: String,
    content: String,
}

fn yaml_quote(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            // YAML forbids raw C0, DEL and C1 characters in a scalar.
            control if control.is_control() => {
                escaped.push_str(&format!("\\u{:04X}", control as u32));
            }
            other => escaped.push(other),
        }
    }
    format!("\"{escaped}\"")
}

fn toml_quote(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            control if (control as u32) < 0x20 => {
                escaped.push_str(&format!("\\u{:04X}", control as u32));
            }
            other => escaped.push(other),
        }
    }
    format!("\"{escaped}\"")
}

fn claude_bridge_content(skill: &RoutineSkill) -> String {
    let mut content = format!(
        "---\nname: {name}\ndescription: {description}\ndisable-model-invocation: true\n---\n\n\
         This is a Thock Routine skill. Read and follow the full instructions in\n\
         `{file}` (relative to the vault root), then carry out the ritual it describes.\n\
         It appends to your notes and never rewrites what you wrote.\n",
        name = yaml_quote(&skill.name),
        description = yaml_quote(&skill.summary),
        file = skill.file,
    );
    if !skill.reads.is_empty() {
        content.push_str(&format!("\nReads: {}\n", skill.reads.join(", ")));
    }
    if !skill.writes.is_empty() {
        content.push_str(&format!("Writes: {}\n", skill.writes.join(", ")));
    }
    content
}

fn gemini_bridge_content(skill: &RoutineSkill) -> String {
    let mut prompt = format!(
        "This is a Thock Routine skill. Read and follow the full instructions in \
         {file} (relative to the vault root), then carry out the ritual it describes. \
         It appends to your notes and never rewrites what you wrote.",
        file = skill.file,
    );
    if !skill.reads.is_empty() {
        prompt.push_str(&format!(" Reads: {}.", skill.reads.join(", ")));
    }
    if !skill.writes.is_empty() {
        prompt.push_str(&format!(" Writes: {}.", skill.writes.join(", ")));
    }
    format!(
        "description = {description}\nprompt = {prompt}\n",
        description = toml_quote(&skill.summary),
        prompt = toml_quote(&prompt),
    )
}

fn agent_bridge_files(manifest: &RoutineManifest) -> Vec<AgentBridge> {
    manifest
        .skills
        .iter()
        .flat_map(|skill| {
            [
                AgentBridge {
                    destination: format!("{CLAUDE_SKILLS_DIR}/{}/SKILL.md", skill.id),
                    content: claude_bridge_content(skill),
                },
                AgentBridge {
                    destination: format!("{GEMINI_COMMANDS_DIR}/{}.toml", skill.id),
                    content: gemini_bridge_content(skill),
                },
            ]
        })
        .collect()
}

/// Every vault file the manifest declares as the Routine's own, in a stable
/// order: the definition itself, docs, skills, then scaffold files. This is
/// the set the lockfile hashes and removal is allowed to touch.
fn declared_files(manifest: &RoutineManifest) -> Vec<DeclaredFile> {
    let mut files = vec![
        DeclaredFile {
            upgradeable: false,
            destination: vault_manifest_rel_path(&manifest.id),
            source: None,
        },
        DeclaredFile {
            upgradeable: true,
            destination: manifest.doc.clone(),
            source: Some("doc.md".to_string()),
        },
    ];
    if let Some(agent_doc) = &manifest.agent_doc {
        files.push(DeclaredFile {
            upgradeable: false,
            destination: agent_doc.clone(),
            source: None,
        });
    }
    for skill in &manifest.skills {
        files.push(DeclaredFile {
            upgradeable: true,
            destination: skill.file.clone(),
            source: Some(format!("skills/{}.md", skill.id)),
        });
    }
    for entry in &manifest.scaffold {
        if let ScaffoldEntry::File {
            path,
            source,
            upgrade,
        } = entry
        {
            files.push(DeclaredFile {
                upgradeable: *upgrade,
                destination: path.clone(),
                source: source.clone(),
            });
        }
    }
    files
}

// --- Shipped-file upgrades (V29) ---

fn pending_updates_dir(vault_root: &Path) -> PathBuf {
    vault_root.join(VAULT_MARKER_DIR).join(PENDING_UPDATES_DIR)
}

fn updates_lock_path(vault_root: &Path) -> PathBuf {
    vault_root.join(VAULT_MARKER_DIR).join(UPDATES_LOCK_FILE)
}

fn core_files_lock_path(vault_root: &Path) -> PathBuf {
    vault_root.join(VAULT_MARKER_DIR).join(CORE_FILES_LOCK_FILE)
}

fn load_lock_at(path: &Path) -> Result<Option<FilesLock>> {
    match read_optional(path)? {
        Some(raw) => Ok(Some(
            toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?,
        )),
        None => Ok(None),
    }
}

fn write_lock_at(path: &Path, lock: &FilesLock) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let raw = toml::to_string_pretty(lock).context("serializing lock")?;
    fs::write(path, raw).with_context(|| format!("writing {}", path.display()))
}

/// Brings one shipped file up to date without ever losing the user's words:
/// a missing file is written; a file identical to the shipped one needs
/// nothing; a file whose hash still matches what the app last shipped
/// (`previous_hash`) is untouched by the user and is replaced in place; any
/// other content is the user's edit, so the shipped version is staged under
/// `.thock/pending/` for the Update Rituals ritual to merge, once per shipped
/// version. Blocking I/O.
fn upgrade_shipped_file(
    vault_root: &Path,
    relative: &str,
    packaged: &str,
    previous_hash: Option<&str>,
) -> Result<()> {
    let path = vault_file_path(vault_root, relative)?;
    let pending = pending_updates_dir(vault_root).join(relative);
    match read_optional(&path)? {
        None => {
            write_if_missing(&path, packaged)?;
            clear_pending(&pending)
        }
        Some(current) if current == packaged => clear_pending(&pending),
        Some(current) if previous_hash == Some(content_hash(current.as_bytes()).as_str()) => {
            fs::write(&path, packaged).with_context(|| format!("writing {}", path.display()))?;
            clear_pending(&pending)
        }
        Some(_) => stage_pending(vault_root, relative, &pending, packaged),
    }
}

fn clear_pending(pending: &Path) -> Result<()> {
    match fs::remove_file(pending) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", pending.display())),
    }
}

/// Stages `packaged` for `relative` unless this exact shipped version was
/// already offered: the updates lock remembers what the ritual has seen, so
/// a declined update stays declined until the next release changes the file.
fn stage_pending(vault_root: &Path, relative: &str, pending: &Path, packaged: &str) -> Result<()> {
    let lock_path = updates_lock_path(vault_root);
    let lock = load_lock_at(&lock_path)?.unwrap_or_default();
    if lock.files.get(relative) == Some(&content_hash(packaged.as_bytes())) {
        return Ok(());
    }
    write_pending(vault_root, relative, pending, packaged)
}

fn write_pending(vault_root: &Path, relative: &str, pending: &Path, packaged: &str) -> Result<()> {
    let lock_path = updates_lock_path(vault_root);
    let mut lock = load_lock_at(&lock_path)?.unwrap_or_default();
    let hash = content_hash(packaged.as_bytes());
    if let Some(parent) = pending.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(pending, packaged).with_context(|| format!("writing {}", pending.display()))?;
    lock.files.insert(relative.to_string(), hash);
    write_lock_at(&lock_path, &lock)
}

/// What shows that a vault's copy of a ritual already has its health step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthStep {
    /// A heading line containing these words.
    Heading(&'static str),
    /// These words anywhere, read across line wrapping.
    Words(&'static str),
}

/// The rituals that carry the Health Routine's steps, each with what shows a
/// vault's copy already has them: Wrap tags the day's lines, Week Review
/// writes `### Health`, Reflect and Rebuild Memory keep health and the health
/// tag out of `memory/`.
pub const HEALTH_RITUALS: [(&str, HealthStep); 4] = [
    (
        "routines/timeline/skills/wrap-today.md",
        HealthStep::Heading("Tag the day's health lines"),
    ),
    (
        "routines/timeline/skills/week-review.md",
        HealthStep::Words("Add a short `### Health` paragraph"),
    ),
    (
        crate::memory::REFLECT_SKILL_PATH,
        HealthStep::Words("No health tag in memory, ever"),
    ),
    (
        crate::memory::REBUILD_MEMORY_SKILL_PATH,
        HealthStep::Words("No health tag in memory, ever"),
    ),
];

fn has_health_step(text: &str, step: HealthStep) -> bool {
    match step {
        HealthStep::Heading(words) => text
            .lines()
            .any(|line| line.trim_start().starts_with('#') && line.contains(words)),
        HealthStep::Words(words) => text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains(words),
    }
}

/// Offers the shipped version of each of `HEALTH_RITUALS` again, through the
/// Update Rituals pending folder (V29), when the vault's copy lacks the
/// health step. Enabling Health is a new reason to take an update the person
/// may have declined before it mattered, so the updates lock doesn't hold it
/// back; a copy that has the step (merged, or written by hand) is left alone.
/// An untouched older copy is replaced in place as on reconcile; an edited
/// one is only staged, never written. A ritual missing from the vault is left
/// for its Routine, and Timeline's rituals are offered only while Timeline is
/// enabled. Blocking I/O.
pub fn offer_health_rituals(vault_root: &Path) -> Result<()> {
    let timeline_enabled = match crate::vault::Vault::detect(vault_root) {
        crate::vault::VaultStatus::Valid(vault) => vault
            .config
            .routines
            .installed
            .iter()
            .any(|entry| entry.id == TIMELINE_ROUTINE_ID && entry.enabled),
        _ => false,
    };
    let core_lock = load_lock_at(&core_files_lock_path(vault_root))?;
    let mut rituals = Vec::new();
    for (relative, packaged) in shipped_core_files() {
        if let Some((_, marker)) = HEALTH_RITUALS.iter().find(|(path, _)| *path == relative) {
            let previous = core_lock
                .as_ref()
                .and_then(|lock| lock.files.get(relative).cloned());
            rituals.push((relative.to_string(), *marker, packaged, previous));
        }
    }
    if timeline_enabled && let Some(timeline) = catalog_routine(TIMELINE_ROUTINE_ID)? {
        let timeline_lock = load_files_lock(vault_root, TIMELINE_ROUTINE_ID)?;
        for file in declared_files(&timeline.manifest) {
            let Some(source) = &file.source else {
                continue;
            };
            let Some((_, marker)) = HEALTH_RITUALS
                .iter()
                .find(|(path, _)| *path == file.destination)
            else {
                continue;
            };
            let Some(packaged) = timeline.asset(source) else {
                continue;
            };
            let previous = timeline_lock
                .as_ref()
                .and_then(|lock| lock.files.get(&file.destination).cloned());
            rituals.push((file.destination.clone(), *marker, packaged, previous));
        }
    }
    for (relative, marker, packaged, previous_hash) in rituals {
        let path = vault_file_path(vault_root, &relative)?;
        let Some(current) = read_optional(&path)? else {
            continue;
        };
        if has_health_step(&current, marker) {
            continue;
        }
        upgrade_shipped_file(vault_root, &relative, packaged, previous_hash.as_deref())?;
        let pending = pending_updates_dir(vault_root).join(&relative);
        if read_optional(&path)?.as_deref() != Some(packaged) && !pending.exists() {
            write_pending(vault_root, &relative, &pending, packaged)?;
        }
    }
    Ok(())
}

/// Vault-relative paths with a newer shipped version waiting under
/// `.thock/pending/`, sorted. Empty when nothing is pending. Blocking I/O.
pub fn pending_updates(vault_root: &Path) -> Vec<String> {
    let dir = pending_updates_dir(vault_root);
    let mut found = Vec::new();
    collect_pending(&dir, &dir, &mut found);
    found.sort();
    found
}

fn collect_pending(base: &Path, dir: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_pending(base, &path, found);
        } else if let Ok(relative) = path.strip_prefix(base) {
            found.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// The core files every vault carries and the content the app ships for
/// them, in vault-relative form. `AGENTS.md` is on the list even though the
/// Set Language ritual appends to it: that edit makes it "modified", so a
/// newer shipped version is staged rather than written over it.
fn shipped_core_files() -> Vec<(&'static str, &'static str)> {
    vec![
        (ROUTINES_REFERENCE_PATH, ROUTINES_REFERENCE),
        (NEW_ROUTINE_SKILL_PATH, NEW_ROUTINE_SKILL),
        (SET_LANGUAGE_SKILL_PATH, SET_LANGUAGE_SKILL),
        (SET_PROFILE_SKILL_PATH, SET_PROFILE_SKILL),
        (CUSTOMIZE_APP_SKILL_PATH, CUSTOMIZE_APP_SKILL),
        (UPDATE_RITUALS_SKILL_PATH, UPDATE_RITUALS_SKILL),
        (
            crate::memory::REFLECT_SKILL_PATH,
            crate::memory::REFLECT_SKILL,
        ),
        (
            crate::memory::REBUILD_MEMORY_SKILL_PATH,
            crate::memory::REBUILD_MEMORY_SKILL,
        ),
        (AGENT_INSTRUCTIONS_PATH, AGENT_INSTRUCTIONS),
        (
            crate::getting_started::CUSTOMIZE_PATH,
            crate::getting_started::CUSTOMIZE_NOTE,
        ),
        (
            crate::getting_started::WELCOME_TOUR_SKILL_PATH,
            crate::getting_started::WELCOME_TOUR_SKILL,
        ),
    ]
}

/// A Routine package shipped inside the Thock binary.
pub struct CatalogRoutine {
    pub manifest: RoutineManifest,
    manifest_toml: &'static str,
    assets: &'static [(&'static str, &'static str)],
}

impl CatalogRoutine {
    fn asset(&self, source: &str) -> Option<&'static str> {
        self.assets
            .iter()
            .find(|(path, _)| *path == source)
            .map(|(_, contents)| *contents)
    }
}

/// The app-shipped Routine catalog, in gallery order.
pub fn catalog() -> Result<Vec<CatalogRoutine>> {
    Ok(vec![
        CatalogRoutine {
            manifest: parse_manifest(TIMELINE_MANIFEST)
                .context("parsing the bundled Timeline Routine manifest")?,
            manifest_toml: TIMELINE_MANIFEST,
            assets: &[
                ("doc.md", TIMELINE_DOC),
                ("skills/week-review.md", TIMELINE_WEEK_REVIEW_SKILL),
                ("skills/wrap-today.md", TIMELINE_WRAP_TODAY_SKILL),
                ("skills/wrap-yesterday.md", TIMELINE_WRAP_YESTERDAY_SKILL),
                ("skills/onboarding.md", TIMELINE_ONBOARDING_SKILL),
                ("skills/reflect.md", TIMELINE_REFLECT_SKILL),
                (
                    "skills/connect-google-workspace.md",
                    TIMELINE_CONNECT_GOOGLE_WORKSPACE_SKILL,
                ),
                ("assets/index.html", TIMELINE_DASHBOARD_HTML),
                ("assets/data.seed.js", TIMELINE_DASHBOARD_SEED),
            ],
        },
        CatalogRoutine {
            manifest: parse_manifest(INBOX_MANIFEST)
                .context("parsing the bundled Inbox Routine manifest")?,
            manifest_toml: INBOX_MANIFEST,
            assets: &[
                ("doc.md", INBOX_DOC),
                ("triage-policy.md", INBOX_TRIAGE_POLICY),
                ("skills/triage-inbox.md", INBOX_TRIAGE_SKILL),
                ("skills/setup-inbox.md", INBOX_SETUP_SKILL),
                ("skills/refresh-inbox-policy.md", INBOX_REFRESH_POLICY_SKILL),
            ],
        },
        CatalogRoutine {
            manifest: parse_manifest(LIFESTYLE_MANIFEST)
                .context("parsing the bundled Lifestyle Routine manifest")?,
            manifest_toml: LIFESTYLE_MANIFEST,
            assets: &[
                ("doc.md", LIFESTYLE_DOC),
                ("coach.md", LIFESTYLE_COACH),
                ("skills/money-ritual.md", LIFESTYLE_MONEY_RITUAL_SKILL),
                ("skills/plan-recheck.md", LIFESTYLE_PLAN_RECHECK_SKILL),
                (
                    "skills/connect-finance-data.md",
                    LIFESTYLE_CONNECT_FINANCE_DATA_SKILL,
                ),
                ("skills/set-up-lifestyle.md", LIFESTYLE_SETUP_SKILL),
                ("assets/index.html", LIFESTYLE_DASHBOARD_HTML),
                ("assets/data.seed.js", LIFESTYLE_DASHBOARD_SEED),
            ],
        },
        CatalogRoutine {
            manifest: parse_manifest(READING_MANIFEST)
                .context("parsing the bundled Reading Routine manifest")?,
            manifest_toml: READING_MANIFEST,
            assets: &[
                ("doc.md", READING_DOC),
                ("skills/connect-readwise.md", READING_CONNECT_READWISE_SKILL),
                ("skills/reading-week.md", READING_WEEK_SKILL),
            ],
        },
        CatalogRoutine {
            manifest: parse_manifest(AGENTS_MANIFEST)
                .context("parsing the bundled Agents Routine manifest")?,
            manifest_toml: AGENTS_MANIFEST,
            assets: &[
                ("doc.md", AGENTS_DOC),
                ("AGENT.md", AGENTS_AGENT_DOC),
                ("skills/connect-agent.md", AGENTS_CONNECT_SKILL),
                ("skills/thock-memory/SKILL.md", AGENTS_MEMORY_SKILL),
                ("assets/agents-readme.md", AGENTS_README_SEED),
            ],
        },
        CatalogRoutine {
            manifest: parse_manifest(HEALTH_MANIFEST)
                .context("parsing the bundled Health Routine manifest")?,
            manifest_toml: HEALTH_MANIFEST,
            assets: &[
                ("doc.md", HEALTH_DOC),
                ("conventions.md", HEALTH_CONVENTIONS),
                ("check-in.md", HEALTH_CHECK_IN_SEED),
                ("medications.md", HEALTH_MEDICATIONS_SEED),
                ("notes.md", HEALTH_NOTES_SEED),
                ("assets/index.html", HEALTH_DASHBOARD_HTML),
                ("skills/health-check.md", HEALTH_CHECK_SKILL),
                ("skills/import-exam.md", HEALTH_IMPORT_EXAM_SKILL),
                ("skills/setup-health.md", HEALTH_SETUP_SKILL),
            ],
        },
    ])
}

pub fn catalog_routine(routine_id: &str) -> Result<Option<CatalogRoutine>> {
    Ok(catalog()?
        .into_iter()
        .find(|routine| routine.manifest.id == routine_id))
}

/// Joins a manifest-declared vault-relative path onto the vault root,
/// rejecting absolute paths and `..` so a manifest can never reach outside
/// the vault.
pub fn vault_file_path(vault_root: &Path, relative: &str) -> Result<PathBuf> {
    let relative_path = Path::new(relative);
    let plain = !relative_path.as_os_str().is_empty()
        && relative_path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if !plain {
        bail!("Routine path {relative:?} must be a plain vault-relative path");
    }
    Ok(vault_root.join(relative_path))
}

fn installed_routine_dir(vault_root: &Path, routine_id: &str) -> PathBuf {
    vault_root
        .join(VAULT_MARKER_DIR)
        .join(INSTALLED_ROUTINES_DIR)
        .join(routine_id)
}

fn files_lock_path(vault_root: &Path, routine_id: &str) -> PathBuf {
    installed_routine_dir(vault_root, routine_id).join(FILES_LOCK_FILE)
}

fn legacy_installed_manifest_path(vault_root: &Path, routine_id: &str) -> PathBuf {
    installed_routine_dir(vault_root, routine_id).join(LEGACY_MANIFEST_FILE)
}

fn vault_manifest_rel_path(routine_id: &str) -> String {
    format!("{ROUTINES_DIR}/{routine_id}/{ROUTINE_MANIFEST_FILE}")
}

pub fn vault_manifest_path(vault_root: &Path, routine_id: &str) -> PathBuf {
    vault_root
        .join(ROUTINES_DIR)
        .join(routine_id)
        .join(ROUTINE_MANIFEST_FILE)
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Loads a Routine's definition from `routines/<id>/routine.toml`, if
/// present. The manifest's `id` must match the directory name.
pub fn load_vault_manifest(vault_root: &Path, routine_id: &str) -> Result<Option<RoutineManifest>> {
    let manifest_path = vault_manifest_path(vault_root, routine_id);
    let Some(manifest_toml) = read_optional(&manifest_path)? else {
        return Ok(None);
    };
    let manifest = parse_manifest(&manifest_toml)
        .with_context(|| format!("parsing {}", manifest_path.display()))?;
    if manifest.id != routine_id {
        bail!(
            "routine.toml id {:?} doesn't match its directory {routine_id:?}",
            manifest.id
        );
    }
    Ok(Some(manifest))
}

/// Loads the pre-V7 app-owned provenance manifest, if one is still around.
fn load_legacy_installed_manifest(
    vault_root: &Path,
    routine_id: &str,
) -> Result<Option<RoutineManifest>> {
    for path in [
        legacy_installed_manifest_path(vault_root, routine_id),
        vault_root
            .join(VAULT_MARKER_DIR)
            .join(LEGACY_INSTALLED_AREAS_DIR)
            .join(routine_id)
            .join(LEGACY_MANIFEST_FILE),
    ] {
        if let Some(manifest_toml) = read_optional(&path)? {
            return parse_manifest(&manifest_toml)
                .with_context(|| format!("parsing {}", path.display()))
                .map(Some);
        }
    }
    Ok(None)
}

// --- The hash lockfile (§5.3) ---

/// `.thock/routines/<id>/files.lock`: the content hash of every declared
/// file at install/activation time. Removal compares current content against
/// these hashes, so "preserve modified files" works identically for catalog
/// and vault-authored Routines.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FilesLock {
    #[serde(default)]
    files: BTreeMap<String, String>,
}

fn content_hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn load_files_lock(vault_root: &Path, routine_id: &str) -> Result<Option<FilesLock>> {
    let path = files_lock_path(vault_root, routine_id);
    let Some(raw) = read_optional(&path)? else {
        return Ok(None);
    };
    toml::from_str(&raw)
        .with_context(|| format!("parsing {}", path.display()))
        .map(Some)
}

fn write_files_lock(vault_root: &Path, routine_id: &str, lock: &FilesLock) -> Result<()> {
    let path = files_lock_path(vault_root, routine_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let serialized = toml::to_string_pretty(lock).context("serializing files.lock")?;
    fs::write(&path, serialized).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// The lockfile for a catalog install: hashes of the *shipped* contents
/// (assets and the packaged manifest), not whatever is on disk — so files the
/// user edited before or after install always classify as modified.
fn catalog_files_lock(routine: &CatalogRoutine) -> FilesLock {
    let mut lock = FilesLock::default();
    for file in declared_files(&routine.manifest) {
        let shipped = if file.destination == vault_manifest_rel_path(&routine.manifest.id) {
            Some(routine.manifest_toml)
        } else {
            file.source
                .as_deref()
                .and_then(|source| routine.asset(source))
        };
        if let Some(shipped) = shipped {
            lock.files
                .insert(file.destination, content_hash(shipped.as_bytes()));
        }
    }
    lock
}

/// The lockfile for a vault-authored activation: hashes of the files as they
/// exist right now — the agent-authored content is the pristine baseline.
fn on_disk_files_lock(vault_root: &Path, manifest: &RoutineManifest) -> Result<FilesLock> {
    let mut lock = FilesLock::default();
    for file in declared_files(manifest) {
        let path = vault_file_path(vault_root, &file.destination)?;
        match fs::read(&path) {
            Ok(contents) => {
                lock.files.insert(file.destination, content_hash(&contents));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        }
    }
    Ok(lock)
}

// --- Discovery & activation (§5.2, §7.1) ---

/// A `routines/<id>/routine.toml` found in the vault. Invalid definitions are
/// carried as errors so the picker can render them as visible error rows.
#[derive(Debug)]
pub struct DiscoveredRoutine {
    /// The directory name (the would-be Routine id).
    pub id: String,
    pub manifest: Result<RoutineManifest, String>,
}

/// Scans `routines/*/routine.toml` (one directory level). Blocking I/O.
pub fn discover_routines(vault_root: &Path) -> Vec<DiscoveredRoutine> {
    let routines_dir = vault_root.join(ROUTINES_DIR);
    let Ok(entries) = fs::read_dir(&routines_dir) else {
        return Vec::new();
    };
    let mut discovered = Vec::new();
    for entry in entries.flatten() {
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !entry.path().join(ROUTINE_MANIFEST_FILE).is_file() {
            continue;
        }
        let manifest = load_vault_manifest(vault_root, &id)
            .map_err(|error| format!("{error:#}"))
            .and_then(|manifest| {
                manifest.ok_or_else(|| "routine.toml disappeared mid-scan".to_string())
            });
        discovered.push(DiscoveredRoutine { id, manifest });
    }
    discovered.sort_by(|a, b| a.id.cmp(&b.id));
    discovered
}

/// A cheap fingerprint of everything the panel renders from outside the
/// vault config: the discovered manifests and the pending ready markers.
/// `refresh_vault_status` folds this into its compared snapshot so a new or
/// edited `routine.toml` re-renders without a registry write (§9 trap 2).
pub fn refresh_fingerprint(vault_root: &Path) -> Vec<(String, String)> {
    let mut fingerprint = Vec::new();
    let routines_dir = vault_root.join(ROUTINES_DIR);
    if let Ok(entries) = fs::read_dir(&routines_dir) {
        for entry in entries.flatten() {
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if let Ok(contents) = fs::read(entry.path().join(ROUTINE_MANIFEST_FILE)) {
                fingerprint.push((id, content_hash(&contents)));
            }
        }
    }
    for marker in pending_ready_markers(vault_root) {
        fingerprint.push((format!("ready:{marker}"), String::new()));
    }
    for path in pending_updates(vault_root) {
        fingerprint.push((format!("update:{path}"), String::new()));
    }
    fingerprint.extend(crate::getting_started::fingerprint(vault_root));
    fingerprint.sort();
    fingerprint
}

/// Activates a discovered (vault-authored or hand-copied) Routine: validate,
/// record the hash lockfile, create declared scaffold dirs, generate the
/// slash-command bridges, and register it enabled. Registration happens last so
/// a failed activation never leaves a registered-but-broken Routine behind.
/// Blocking I/O — call from a background thread.
pub fn activate_routine(vault_root: &Path, routine_id: &str) -> Result<RoutineManifest> {
    let manifest = load_vault_manifest(vault_root, routine_id)?
        .with_context(|| format!("no routine.toml for {routine_id:?} in this vault"))?;
    for file in declared_files(&manifest) {
        vault_file_path(vault_root, &file.destination)?;
    }
    for entry in &manifest.scaffold {
        if let ScaffoldEntry::Dir { path } = entry {
            let dir = vault_file_path(vault_root, path)?;
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
    }
    write_files_lock(
        vault_root,
        routine_id,
        &on_disk_files_lock(vault_root, &manifest)?,
    )?;
    for bridge in agent_bridge_files(&manifest) {
        write_if_missing(
            &vault_file_path(vault_root, &bridge.destination)?,
            &bridge.content,
        )?;
    }
    let has_onboarding = manifest.onboarding.is_some();
    let version = manifest.version;
    crate::vault::update_routines_registry(vault_root, |installed| {
        if let Some(entry) = installed.iter_mut().find(|entry| entry.id == routine_id) {
            entry.enabled = true;
            entry.version = version;
        } else {
            let mut entry =
                crate::vault::InstalledRoutine::new(routine_id.to_string(), true, version);
            if has_onboarding {
                entry.onboarding_state = Some(OnboardingState::Pending);
                entry.onboarding_installed_at = Some(Utc::now());
            }
            installed.push(entry);
        }
    })?;
    clear_ready_marker(vault_root, routine_id);
    Ok(manifest)
}

// --- The New Routine ritual's ready marker (§7.2) ---

fn ready_marker_dir(vault_root: &Path) -> PathBuf {
    vault_root
        .join(VAULT_MARKER_DIR)
        .join("state")
        .join("routine-ready")
}

pub fn ready_marker_path(vault_root: &Path, routine_id: &str) -> PathBuf {
    ready_marker_dir(vault_root).join(routine_id)
}

/// Routine ids whose authoring ritual reported completion and which await
/// activation. Blocking I/O.
pub fn pending_ready_markers(vault_root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(ready_marker_dir(vault_root)) else {
        return Vec::new();
    };
    let mut markers: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    markers.sort();
    markers
}

fn clear_ready_marker(vault_root: &Path, routine_id: &str) {
    let marker = ready_marker_path(vault_root, routine_id);
    match fs::remove_file(&marker) {
        Ok(()) => prune_empty_parents(vault_root, &marker),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::warn!(
            "Thock: couldn't remove the ready marker {}: {error}",
            marker.display()
        ),
    }
}

// --- Catalog install, reconcile (§7.3) ---

/// Writes a catalog Routine's editable files into the vault (create-if-
/// missing, never clobbering), including its live `routine.toml` definition,
/// and records the hash lockfile under `.thock/routines/<id>/`.
/// Idempotent; missing files are re-materialized. When the catalog ships a
/// newer definition, an *unmodified* `routine.toml` is upgraded in place;
/// a user-edited one keeps its edits and misses the upgrade, with a log line
/// (V7 decision 8). Blocking I/O — call from a background thread.
pub fn materialize_routine(vault_root: &Path, routine: &CatalogRoutine) -> Result<()> {
    for entry in &routine.manifest.scaffold {
        if let ScaffoldEntry::Dir { path } = entry {
            let dir = vault_file_path(vault_root, path)?;
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
    }
    let previous_lock = load_files_lock(vault_root, &routine.manifest.id)?;
    for file in declared_files(&routine.manifest) {
        let Some(source) = &file.source else {
            continue;
        };
        let contents = routine.asset(source).with_context(|| {
            format!(
                "the {} Routine package has no asset {source:?}",
                routine.manifest.id
            )
        })?;
        if file.upgradeable {
            let previous_hash = previous_lock
                .as_ref()
                .and_then(|lock| lock.files.get(&file.destination))
                .map(String::as_str);
            upgrade_shipped_file(vault_root, &file.destination, contents, previous_hash)?;
        } else {
            write_if_missing(&vault_file_path(vault_root, &file.destination)?, contents)?;
        }
    }
    for bridge in agent_bridge_files(&routine.manifest) {
        write_if_missing(
            &vault_file_path(vault_root, &bridge.destination)?,
            &bridge.content,
        )?;
    }

    let routine_id = &routine.manifest.id;
    let manifest_path = vault_manifest_path(vault_root, routine_id);
    let existing = read_optional(&manifest_path)?;
    match existing {
        None => {
            write_if_missing(&manifest_path, routine.manifest_toml)?;
        }
        Some(existing) if existing == routine.manifest_toml => {}
        Some(existing) => {
            let recorded_hash = previous_lock
                .as_ref()
                .and_then(|lock| lock.files.get(&vault_manifest_rel_path(routine_id)));
            if recorded_hash == Some(&content_hash(existing.as_bytes())) {
                fs::write(&manifest_path, routine.manifest_toml)
                    .with_context(|| format!("writing {}", manifest_path.display()))?;
            } else {
                log::info!(
                    "Thock: routines/{routine_id}/routine.toml was modified by the user; \
                     keeping it and skipping the packaged v{} update",
                    routine.manifest.version
                );
                return Ok(());
            }
        }
    }
    write_files_lock(vault_root, routine_id, &catalog_files_lock(routine))?;
    Ok(())
}

/// Health was added, but offering the rituals that carry its steps failed
/// (V59 §8.3). The Routine is on; only the offer needs the person's attention.
#[derive(Debug)]
pub struct HealthRitualsNotOffered(anyhow::Error);

impl std::fmt::Display for HealthRitualsNotOffered {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Health is on, but Thock couldn't offer the rituals that use it: {:#}",
            self.0
        )
    }
}

impl std::error::Error for HealthRitualsNotOffered {}

/// Materializes a catalog Routine and registers it (enabled) in the vault
/// config. Registration comes after the files, so a failed install never
/// leaves a registered-but-missing Routine behind. Enabling Health then
/// offers the rituals that carry its steps (`offer_health_rituals`); that
/// runs after registration, so a failure there leaves Health on and returns
/// `HealthRitualsNotOffered` with the cause. For Routines that ship an
/// onboarding ritual, only a genuinely new registry entry (first install, or
/// a re-add after full removal) enters the onboarding flow as `pending`:
/// re-enabling, reinstalling files, and pre-V5/scaffolded entries never
/// (re)trigger setup (V5 locked decision 14). Blocking I/O — call from a
/// background thread.
pub fn install_routine(vault_root: &Path, routine_id: &str) -> Result<()> {
    let routine = catalog_routine(routine_id)?
        .with_context(|| format!("no Routine {routine_id:?} in the catalog"))?;
    materialize_routine(vault_root, &routine)?;
    let has_onboarding = routine.manifest.onboarding.is_some();
    crate::vault::update_routines_registry(vault_root, |installed| {
        if let Some(entry) = installed.iter_mut().find(|entry| entry.id == routine_id) {
            entry.enabled = true;
            entry.version = routine.manifest.version;
        } else {
            let mut entry = crate::vault::InstalledRoutine::new(
                routine_id.to_string(),
                true,
                routine.manifest.version,
            );
            if has_onboarding {
                entry.onboarding_state = Some(OnboardingState::Pending);
                entry.onboarding_installed_at = Some(Utc::now());
            }
            installed.push(entry);
        }
    })?;
    if routine_id == HEALTH_ROUTINE_ID {
        offer_health_rituals(vault_root).map_err(HealthRitualsNotOffered)?;
    }
    Ok(())
}

/// Where an agent reports Routine setup as done (V5 §5.4): the filesystem is
/// the one channel the app and the terminal-hosted agent share. The path
/// contract is spelled out in each Routine's onboarding skill file.
pub fn onboarding_marker_path(vault_root: &Path, routine_id: &str) -> PathBuf {
    vault_root
        .join(VAULT_MARKER_DIR)
        .join("state")
        .join("onboarded")
        .join(routine_id)
}

/// How long a `pending` onboarding may sit without a marker before the app
/// re-prompts once and goes quiet (V5 §7.4).
pub fn onboarding_expiry() -> chrono::Duration {
    chrono::Duration::hours(24)
}

/// What the app should do for a Routine's onboarding right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OnboardingCheck {
    Nothing,
    /// The done marker appeared: persist `onboarded`, clear the badge, open
    /// the capabilities tour.
    MarkOnboarded,
    /// 24 h passed with no marker: persist `expired`, then re-prompt once.
    PromptExpiry,
}

/// The onboarding state machine (V5 §7.4), pure for testability:
/// pending → onboarded | expired, and expired → onboarded (a late "Set up
/// with AI" run can still finish). `state == None` is a pre-V5 or scaffolded
/// install — treated as expired from the start, so it never badges or
/// prompts, but a marker still completes it.
pub fn check_onboarding(
    state: Option<OnboardingState>,
    installed_at: Option<DateTime<Utc>>,
    marker_exists: bool,
    now: DateTime<Utc>,
) -> OnboardingCheck {
    match state {
        Some(OnboardingState::Onboarded) => OnboardingCheck::Nothing,
        Some(OnboardingState::Pending) => {
            if marker_exists {
                OnboardingCheck::MarkOnboarded
            } else if installed_at
                .is_none_or(|installed_at| now - installed_at > onboarding_expiry())
            {
                OnboardingCheck::PromptExpiry
            } else {
                OnboardingCheck::Nothing
            }
        }
        Some(OnboardingState::Expired) | None => {
            if marker_exists {
                OnboardingCheck::MarkOnboarded
            } else {
                OnboardingCheck::Nothing
            }
        }
    }
}

/// Persists an onboarding state transition. Returns whether anything changed,
/// so callers fire one-shot effects (the tour, the expiry re-prompt) exactly
/// once even when checks race. Blocking I/O — call from a background thread.
pub fn set_onboarding_state(
    vault_root: &Path,
    routine_id: &str,
    state: OnboardingState,
) -> Result<bool> {
    let mut changed = false;
    crate::vault::update_routines_registry(vault_root, |installed| {
        if let Some(entry) = installed.iter_mut().find(|entry| entry.id == routine_id)
            && entry.onboarding_state != Some(state)
        {
            entry.onboarding_state = Some(state);
            changed = true;
        }
    })?;
    Ok(changed)
}

/// Writes the core-owned Routine authoring files (the format reference and
/// the New Routine ritual) and the vault-root agent instructions —
/// create-if-missing, like the rest of the vault scaffold.
pub fn materialize_core_files(vault_root: &Path) -> Result<()> {
    let lock_path = core_files_lock_path(vault_root);
    let previous_lock = load_lock_at(&lock_path)?;
    let mut lock = FilesLock::default();
    for (relative, packaged) in shipped_core_files() {
        let previous_hash = previous_lock
            .as_ref()
            .and_then(|lock| lock.files.get(relative))
            .map(String::as_str);
        upgrade_shipped_file(vault_root, relative, packaged, previous_hash)?;
        lock.files
            .insert(relative.to_string(), content_hash(packaged.as_bytes()));
    }
    write_lock_at(&lock_path, &lock)?;
    crate::memory::materialize(vault_root)?;
    for link_name in AGENT_INSTRUCTION_LINKS {
        link_agent_instructions(vault_root, link_name)?;
    }
    // The guide is regenerated per release and never hand-edited in
    // practice, but it is also not a ritual to merge: create-if-missing.
    write_if_missing(
        &vault_root.join(crate::getting_started::GUIDE_PATH),
        crate::getting_started::GUIDE_HTML,
    )?;
    Ok(())
}

/// Points `link_name` at `AGENTS.md` (V18 §5.1) so every CLI reads the same
/// instruction file. An existing file — including a dangling symlink or a
/// hand-written CLAUDE.md — is never touched. Where the filesystem refuses a
/// symlink, a one-line pointer file stands in so scaffolding never fails
/// over it.
fn link_agent_instructions(vault_root: &Path, link_name: &str) -> Result<()> {
    let link = vault_root.join(link_name);
    if link.symlink_metadata().is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    match std::os::unix::fs::symlink(AGENT_INSTRUCTIONS_PATH, &link) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => log::warn!(
            "Thock: couldn't link {link_name} to {AGENT_INSTRUCTIONS_PATH} ({error}); \
             writing a pointer file instead"
        ),
    }
    write_if_missing(
        &link,
        &format!("Read `{AGENT_INSTRUCTIONS_PATH}` in this folder and follow it.\n"),
    )
}

/// What [`reconcile_vault`] leaves to do in a copy of a vault that another
/// computer owns (V65 §9.1): the links to `AGENTS.md`, which don't travel. It
/// makes no file, since any file here is sent to the owner. Blocking I/O.
pub fn link_instructions_in_copy(vault_root: &Path) -> Result<()> {
    if !vault_root.join(AGENT_INSTRUCTIONS_PATH).is_file() {
        return Ok(());
    }
    #[cfg(unix)]
    for link_name in AGENT_INSTRUCTION_LINKS {
        let link = vault_root.join(link_name);
        match std::os::unix::fs::symlink(AGENT_INSTRUCTIONS_PATH, &link) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(error).with_context(|| format!("linking {}", link.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The per-vault-open reconcile pass: migrates pre-V7 layouts (§2), keeps the
/// core authoring files present, and re-materializes every enabled catalog
/// Routine (create-if-missing) so a vault opened after an app update gains
/// newly shipped files without a manual reinstall. Vault-authored Routines
/// have no package to restore from and are left alone. Idempotent and never
/// clobbers user edits. Blocking I/O — call from a background thread.
pub fn reconcile_vault(vault: &Vault) -> Result<()> {
    migrate_pre_v7(vault)?;
    materialize_core_files(&vault.root)?;
    for entry in &vault.config.routines.installed {
        if !entry.enabled {
            continue;
        }
        if let Some(routine) = catalog_routine(&entry.id)? {
            materialize_routine(&vault.root, &routine)?;
        }
    }
    Ok(())
}

// --- Pre-V7 migration (§2) ---

/// One-time, conservative migration of a pre-V7 vault:
/// - `.thock/areas/<id>/` moves to `.thock/routines/<id>/`
///   (app-owned provenance, moved silently);
/// - registered Routines without a `routine.toml` get one written from the
///   catalog (or their legacy installed manifest), with shipped files moved
///   to the `routines/<id>/` layout only when they are unmodified —
///   user-edited files stay put and the written definition points at them;
/// - the registry key migrates from `[[areas.installed]]` to
///   `[[routines.installed]]` on the next registry write (the caller's
///   config rewrite), which older builds can no longer read (decision 4).
fn migrate_pre_v7(vault: &Vault) -> Result<()> {
    let root = &vault.root;
    let legacy_dir = root.join(VAULT_MARKER_DIR).join(LEGACY_INSTALLED_AREAS_DIR);
    if legacy_dir.is_dir() {
        let new_dir = root.join(VAULT_MARKER_DIR).join(INSTALLED_ROUTINES_DIR);
        fs::create_dir_all(&new_dir).with_context(|| format!("creating {}", new_dir.display()))?;
        for entry in fs::read_dir(&legacy_dir)
            .with_context(|| format!("reading {}", legacy_dir.display()))?
            .flatten()
        {
            let destination = new_dir.join(entry.file_name());
            if !destination.exists() {
                fs::rename(entry.path(), &destination).with_context(|| {
                    format!(
                        "moving {} to {}",
                        entry.path().display(),
                        destination.display()
                    )
                })?;
            }
        }
        if let Err(error) = fs::remove_dir(&legacy_dir) {
            log::debug!(
                "Thock: left {} behind after migration: {error}",
                legacy_dir.display()
            );
        }
    }

    let mut migrated = Vec::new();
    for entry in &vault.config.routines.installed {
        if vault_manifest_path(root, &entry.id).is_file() {
            continue;
        }
        let Some(legacy_manifest) = load_legacy_installed_manifest(root, &entry.id)? else {
            continue;
        };
        let version = migrate_installed_routine(root, &entry.id, &legacy_manifest)?;
        migrated.push((entry.id.clone(), version));
    }

    // The registry-key rename is committed by any registry rewrite; force one
    // here so a migrated vault is consistently on the new key, with each
    // entry stamped with the version its migrated definition carries.
    if !migrated.is_empty() {
        crate::vault::update_routines_registry(root, |installed| {
            for (id, version) in &migrated {
                if let Some(entry) = installed.iter_mut().find(|entry| entry.id == *id) {
                    entry.version = *version;
                }
            }
        })?;
    }
    Ok(())
}

/// Returns the version of the definition it wrote.
fn migrate_installed_routine(
    root: &Path,
    routine_id: &str,
    legacy: &RoutineManifest,
) -> Result<u32> {
    let catalog_routine = catalog_routine(routine_id)?;
    let (mut manifest, packaged_toml, lock) = match &catalog_routine {
        Some(routine) => (
            routine.manifest.clone(),
            Some(routine.manifest_toml),
            catalog_files_lock(routine),
        ),
        // A registered non-catalog bundle: keep its declared layout as-is.
        None => (legacy.clone(), None, FilesLock::default()),
    };
    let mut lock = lock;
    let mut kept_in_place = false;

    if let Some(routine) = &catalog_routine {
        // Pair the legacy destinations with the new layout's by asset source,
        // then move unmodified files and leave edited ones where they are
        // (the definition below points at whichever path survived).
        let legacy_by_source: Vec<(String, String)> = declared_files(legacy)
            .into_iter()
            .filter_map(|file| Some((file.source?, file.destination)))
            .collect();
        let mut relocate = |source: &str, new_destination: &mut String| -> Result<()> {
            let Some((_, old_rel)) = legacy_by_source
                .iter()
                .find(|(legacy_source, _)| legacy_source == source)
            else {
                return Ok(());
            };
            if old_rel == new_destination.as_str() {
                return Ok(());
            }
            let old_path = vault_file_path(root, old_rel)?;
            let Some(current) = read_optional(&old_path)? else {
                return Ok(());
            };
            let unmodified = routine.asset(source).is_some_and(|asset| current == asset);
            let new_path = vault_file_path(root, new_destination)?;
            if unmodified && !new_path.exists() {
                if let Some(parent) = new_path.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                fs::rename(&old_path, &new_path).with_context(|| {
                    format!("moving {} to {}", old_path.display(), new_path.display())
                })?;
                prune_empty_parents(root, &old_path);
            } else {
                // Never-clobber: the definition keeps pointing at the file
                // the user (or a collision) left in place. Its lockfile entry
                // moves with it so removal still classifies it correctly.
                if let Some(hash) = lock.files.remove(new_destination.as_str()) {
                    lock.files.insert(old_rel.clone(), hash);
                }
                *new_destination = old_rel.clone();
                kept_in_place = true;
                log::info!(
                    "Thock: {old_rel} was modified (or its new home exists); the migrated \
                     {routine_id} Routine keeps it in place"
                );
            }
            Ok(())
        };

        let mut doc = manifest.doc.clone();
        relocate("doc.md", &mut doc)?;
        manifest.doc = doc;
        let mut skills = manifest.skills.clone();
        for skill in &mut skills {
            let source = format!("skills/{}.md", skill.id);
            let mut file = skill.file.clone();
            relocate(&source, &mut file)?;
            if let Some(onboarding) = &mut manifest.onboarding
                && onboarding.skill == skill.file
            {
                onboarding.skill = file.clone();
            }
            skill.file = file;
        }
        manifest.skills = skills;
    }

    // Refresh the generated bridges: one that still matches its legacy
    // generated content is app-owned and follows the new skill paths; an
    // edited one is the user's and stays.
    let legacy_bridges = agent_bridge_files(legacy);
    for bridge in agent_bridge_files(&manifest) {
        let path = vault_file_path(root, &bridge.destination)?;
        let legacy_content = legacy_bridges
            .iter()
            .find(|legacy_bridge| legacy_bridge.destination == bridge.destination)
            .map(|legacy_bridge| legacy_bridge.content.as_str());
        match read_optional(&path)? {
            None => write_if_missing(&path, &bridge.content)?,
            Some(current) if Some(current.as_str()) == legacy_content => {
                fs::write(&path, &bridge.content)
                    .with_context(|| format!("writing {}", path.display()))?;
            }
            Some(_) => {}
        }
    }

    let manifest_toml = match (packaged_toml, kept_in_place) {
        (Some(packaged), false) => packaged.to_string(),
        _ => render_manifest_toml(&manifest)?,
    };
    let manifest_path = vault_manifest_path(root, routine_id);
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&manifest_path, &manifest_toml)
        .with_context(|| format!("writing {}", manifest_path.display()))?;
    if kept_in_place {
        // The rendered definition points at preserved files; recording no
        // hash for it makes later reconciles treat it as user-modified, so
        // a packaged upgrade can never clobber the preserved paths.
        lock.files.remove(&vault_manifest_rel_path(routine_id));
    } else {
        lock.files.insert(
            vault_manifest_rel_path(routine_id),
            content_hash(manifest_toml.as_bytes()),
        );
    }
    if catalog_routine.is_none() {
        // No shipped baseline exists; record the current content so removal
        // can at least delete what stays untouched from here on.
        lock = on_disk_files_lock(root, &manifest)?;
    }
    write_files_lock(root, routine_id, &lock)?;

    let legacy_manifest_path = legacy_installed_manifest_path(root, routine_id);
    match fs::remove_file(&legacy_manifest_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::warn!(
            "Thock: couldn't remove {}: {error}",
            legacy_manifest_path.display()
        ),
    }
    Ok(manifest.version)
}

// --- Registry state & loading (§7.1) ---

/// Disables a Routine in the registry without touching any files.
pub fn deactivate_routine(vault_root: &Path, routine_id: &str) -> Result<()> {
    crate::vault::update_routines_registry(vault_root, |installed| {
        if let Some(entry) = installed.iter_mut().find(|entry| entry.id == routine_id) {
            entry.enabled = false;
        }
    })
}

/// An enabled registry entry as the panel renders it: its live manifest, or
/// a visible error when the definition is missing or invalid — never a
/// silent skip (§3 criterion 3).
#[derive(Debug)]
pub enum RoutineLoad {
    Loaded(RoutineManifest),
    Invalid { id: String, error: String },
}

impl RoutineLoad {
    pub fn id(&self) -> &str {
        match self {
            Self::Loaded(manifest) => &manifest.id,
            Self::Invalid { id, .. } => id,
        }
    }
}

/// The vault's enabled Routines, in registry order, loaded from their
/// on-disk `routine.toml` (catalog fallback only for pre-V7 entries that
/// haven't been migrated yet).
pub fn enabled_routines(vault: &Vault) -> Vec<RoutineLoad> {
    let mut routines = Vec::new();
    for entry in &vault.config.routines.installed {
        if !entry.enabled {
            continue;
        }
        let load = match load_vault_manifest(&vault.root, &entry.id) {
            Ok(Some(manifest)) => {
                for warning in &manifest.warnings {
                    log::warn!("Thock: routines/{}/routine.toml: {warning}", entry.id);
                }
                RoutineLoad::Loaded(manifest)
            }
            Ok(None) => match load_legacy_installed_manifest(&vault.root, &entry.id) {
                Ok(Some(manifest)) => RoutineLoad::Loaded(manifest),
                Ok(None) => match catalog_routine(&entry.id) {
                    Ok(Some(routine)) => RoutineLoad::Loaded(routine.manifest),
                    Ok(None) => RoutineLoad::Invalid {
                        id: entry.id.clone(),
                        error: format!(
                            "routines/{}/routine.toml is missing and the Routine is not in \
                             the catalog",
                            entry.id
                        ),
                    },
                    Err(error) => RoutineLoad::Invalid {
                        id: entry.id.clone(),
                        error: format!("{error:#}"),
                    },
                },
                Err(error) => RoutineLoad::Invalid {
                    id: entry.id.clone(),
                    error: format!("{error:#}"),
                },
            },
            Err(error) => RoutineLoad::Invalid {
                id: entry.id.clone(),
                error: format!("{error:#}"),
            },
        };
        routines.push(load);
    }
    routines
}

/// The manifests of the enabled Routines that loaded cleanly.
pub fn enabled_routine_manifests(vault: &Vault) -> Vec<RoutineManifest> {
    enabled_routines(vault)
        .into_iter()
        .filter_map(|load| match load {
            RoutineLoad::Loaded(manifest) => Some(manifest),
            RoutineLoad::Invalid { .. } => None,
        })
        .collect()
}

// --- Link resolution (§6 date templates) ---

/// A link's `open` value with its date templates resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLink {
    pub relative_path: String,
    /// The note the path stands for, when the template used a date token —
    /// what create-if-missing creates from the matching template.
    pub note: Option<(NoteKind, NaiveDate)>,
}

/// Resolves the closed template vocabulary — {today} {yesterday} {tomorrow}
/// {this_week} {last_week} — against the vault's `[daily]`/`[weekly]`
/// filename config. {this_month} is always `YYYY-MM`: it names a generated
/// monthly file, not a note with a configurable name. Unknown tokens are
/// errors; no format strings come from manifests.
pub fn resolve_link(vault: &Vault, open: &str, today: NaiveDate) -> Result<ResolvedLink> {
    let mut resolved = String::with_capacity(open.len());
    let mut note = None;
    let mut rest = open;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            bail!("unclosed template token in {open:?}");
        };
        resolved.push_str(&rest[..start]);
        let token = &rest[start + 1..start + end];
        if token == "this_month" {
            resolved.push_str(&today.format("%Y-%m").to_string());
            rest = &rest[start + end + 1..];
            continue;
        }
        let entry = match token {
            "today" => TimelineEntry::Today,
            "yesterday" => TimelineEntry::Yesterday,
            "tomorrow" => TimelineEntry::Tomorrow,
            "this_week" => TimelineEntry::ThisWeek,
            "last_week" => TimelineEntry::LastWeek,
            other => bail!("unknown template token {{{other}}} in {open:?}"),
        };
        let (kind, date) = entry
            .resolve(today)
            .with_context(|| format!("{{{token}}} has no valid date for {today}"))?;
        resolved.push_str(&crate::notes::format_date(
            date,
            &vault.notes_config(kind).filename,
        ));
        if note.is_none() {
            note = Some((kind, date));
        }
        rest = &rest[start + end + 1..];
    }
    resolved.push_str(rest);
    Ok(ResolvedLink {
        relative_path: resolved,
        note,
    })
}

/// Ensures a `create = true` link's target exists: date-template links are
/// created from their note kind's template (like the core Today action);
/// plain links get an empty file. Returns the absolute path.
pub async fn ensure_link_target(
    fs: &Arc<dyn Fs>,
    vault: &Vault,
    create: bool,
    resolved: &ResolvedLink,
    time: NaiveTime,
) -> Result<PathBuf> {
    let path = vault_file_path(&vault.root, &resolved.relative_path)?;
    if !create {
        return Ok(path);
    }
    match resolved.note {
        Some((kind, date)) => {
            crate::notes::ensure_note_at(fs, vault, kind, date, time, &path).await?;
        }
        None => crate::notes::create_file_if_missing(fs, &path, "").await?,
    }
    Ok(path)
}

// --- Removal (§7.3) ---

/// What removing a Routine's files would do, computed before the user
/// confirms.
#[derive(Debug, PartialEq)]
pub struct RemovalPlan {
    pub routine_name: String,
    /// The Routine has no catalog package — it was authored in this vault
    /// (provenance hint, V7 decision 11).
    pub vault_authored: bool,
    /// Vault-relative declared files still matching their recorded hash.
    pub delete: Vec<String>,
    /// Vault-relative declared files modified since install/activation;
    /// always preserved.
    pub keep_modified: Vec<String>,
}

/// Compares the Routine's declared files against the hash lockfile recorded
/// at install/activation (§5.3); for pre-V7 installs without a lockfile, the
/// catalog bytes remain the fallback baseline. Files that differ — edited by
/// the user or their LLM — are preserved, never deleted. Blocking I/O — call
/// from a background thread.
pub fn plan_removal(vault_root: &Path, routine_id: &str) -> Result<RemovalPlan> {
    let catalog_routine = catalog_routine(routine_id)?;
    let manifest = match load_vault_manifest(vault_root, routine_id) {
        Ok(Some(manifest)) => manifest,
        // A broken or missing definition must not block removal: fall back
        // to the legacy or packaged manifest to know what was shipped.
        Ok(None) | Err(_) => match load_legacy_installed_manifest(vault_root, routine_id)? {
            Some(manifest) => manifest,
            None => catalog_routine
                .as_ref()
                .map(|routine| routine.manifest.clone())
                .with_context(|| {
                    format!("Routine {routine_id:?} has no routine.toml and is not in the catalog")
                })?,
        },
    };

    let lock = load_files_lock(vault_root, routine_id)?;
    let mut plan = RemovalPlan {
        routine_name: manifest.name.clone(),
        vault_authored: catalog_routine.is_none(),
        delete: Vec::new(),
        keep_modified: Vec::new(),
    };
    for file in declared_files(&manifest) {
        let path = vault_file_path(vault_root, &file.destination)?;
        let current = match fs::read(&path) {
            Ok(current) => current,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        let unmodified = match &lock {
            Some(lock) => lock
                .files
                .get(&file.destination)
                .is_some_and(|recorded| *recorded == content_hash(&current)),
            // Pre-V7 fallback: compare against the catalog asset bytes.
            None => catalog_routine
                .as_ref()
                .and_then(|routine| {
                    file.source
                        .as_deref()
                        .and_then(|source| routine.asset(source))
                })
                .is_some_and(|original| current == original.as_bytes()),
        };
        if unmodified {
            plan.delete.push(file.destination);
        } else {
            plan.keep_modified.push(file.destination);
        }
    }
    // Slash-command bridges are generated, not shipped as assets, so compare
    // each against its freshly generated content instead of a recorded hash.
    for bridge in agent_bridge_files(&manifest) {
        let path = vault_file_path(vault_root, &bridge.destination)?;
        let current = match fs::read_to_string(&path) {
            Ok(current) => current,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        if current == bridge.content {
            plan.delete.push(bridge.destination);
        } else {
            plan.keep_modified.push(bridge.destination);
        }
    }
    Ok(plan)
}

#[derive(Debug, PartialEq)]
pub struct RemovalOutcome {
    pub deleted: Vec<String>,
    pub kept_modified: Vec<String>,
}

/// Deletes the Routine's unmodified declared files, its provenance record,
/// and its registry entry. Recomputes the plan at deletion time so edits made
/// while the confirmation dialog was open are still preserved. Blocking I/O —
/// call from a background thread.
pub fn delete_routine(vault_root: &Path, routine_id: &str) -> Result<RemovalOutcome> {
    let plan = plan_removal(vault_root, routine_id)?;
    let mut deleted = Vec::new();
    for destination in &plan.delete {
        let path = vault_file_path(vault_root, destination)?;
        match fs::remove_file(&path) {
            Ok(()) => {
                deleted.push(destination.clone());
                prune_empty_parents(vault_root, &path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("deleting {}", path.display()));
            }
        }
    }

    // The markers are app-owned state, not user files. Left behind, they
    // would instantly "complete" the onboarding of a future reinstall (or
    // re-toast a dead ready marker).
    let marker = onboarding_marker_path(vault_root, routine_id);
    match fs::remove_file(&marker) {
        Ok(()) => prune_empty_parents(vault_root, &marker),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("deleting {}", marker.display()));
        }
    }
    clear_ready_marker(vault_root, routine_id);

    let installed_dir = installed_routine_dir(vault_root, routine_id);
    if installed_dir.exists() {
        fs::remove_dir_all(&installed_dir)
            .with_context(|| format!("deleting {}", installed_dir.display()))?;
        // `installed_dir` is now gone; prune from it as the deleted entry so
        // pruning starts at its parent (`.thock/routines/`). The walk
        // stops at `.thock/` because config.toml keeps it non-empty.
        prune_empty_parents(vault_root, &installed_dir);
    }

    crate::vault::update_routines_registry(vault_root, |installed| {
        installed.retain(|entry| entry.id != routine_id);
    })?;

    Ok(RemovalOutcome {
        deleted,
        kept_modified: plan.keep_modified,
    })
}

/// Removes now-empty directories left behind by a deleted file, walking up
/// toward (but never past) the vault root.
fn prune_empty_parents(vault_root: &Path, deleted_file: &Path) {
    let mut current = deleted_file.parent();
    while let Some(directory) = current {
        if directory == vault_root || !directory.starts_with(vault_root) {
            break;
        }
        // remove_dir refuses to delete non-empty directories, which is
        // exactly the stop condition; any failure just means the directory
        // stays behind.
        if fs::remove_dir(directory).is_err() {
            break;
        }
        current = directory.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{VAULT_CONFIG_FILE, VaultStatus, scaffold_vault};

    fn detect(root: &Path) -> Vault {
        match Vault::detect(root) {
            VaultStatus::Valid(vault) => vault,
            other => panic!("expected valid vault, got {other:?}"),
        }
    }

    #[test]
    fn inbox_catalog_routine_parses() {
        let catalog = catalog().unwrap();
        let routine = catalog
            .iter()
            .find(|routine| routine.manifest.id == INBOX_ROUTINE_ID)
            .expect("the Inbox Routine ships in the catalog");
        let manifest = &routine.manifest;
        assert_eq!(manifest.schema, 2);
        assert_eq!(manifest.icon.as_deref(), Some("envelope"));
        assert_eq!(manifest.doc, "routines/inbox/Inbox.md");
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        // The Inbox row opens the view (V41 §10); the log hides in a group;
        // there is still no row that opens the raw inbox/ folder.
        assert_eq!(manifest.links.len(), 2);
        assert_eq!(manifest.links[0].name, "Inbox");
        assert_eq!(
            manifest.links[0].action.as_deref(),
            Some("thock::OpenInbox")
        );
        assert_eq!(manifest.links[0].open, "");
        assert_eq!(manifest.links[0].group.as_deref(), Some("Today"));
        assert_eq!(manifest.links[1].open, "archives/inbox/triage-log.md");
        assert_eq!(manifest.links[1].action, None);
        assert_eq!(manifest.links[1].group.as_deref(), Some("History"));
        let skills: Vec<(&str, bool)> = manifest
            .skills
            .iter()
            .map(|skill| (skill.id.as_str(), skill.kind.is_setup()))
            .collect();
        assert_eq!(
            skills,
            vec![
                ("triage-inbox", false),
                ("setup-inbox", true),
                ("refresh-inbox-policy", false)
            ]
        );
        // Triage is mechanical filing against an explicit policy — it runs
        // on the fast tier; setup is judgment and stays on the default. The
        // weekly refresh runs on the fast tier like Reflect (V57 §6).
        assert_eq!(manifest.skills[0].model, ModelTier::Fast);
        assert_eq!(manifest.skills[1].model, ModelTier::Default);
        assert_eq!(manifest.skills[2].model, ModelTier::Fast);
        // The landing zone is scaffolded even though capture doesn't depend
        // on the Routine; the default policy ships as an editable file.
        assert!(
            manifest
                .scaffold
                .iter()
                .any(|entry| matches!(entry, ScaffoldEntry::Dir { path } if path == "inbox"))
        );
        let onboarding = manifest.onboarding.as_ref().unwrap();
        assert!(
            manifest
                .skills
                .iter()
                .any(|skill| skill.file == onboarding.skill)
        );
        for file in declared_files(manifest) {
            if let Some(source) = &file.source {
                assert!(routine.asset(source).is_some(), "missing asset {source:?}");
            }
        }
    }

    #[test]
    fn lifestyle_catalog_routine_parses() {
        let catalog = catalog().unwrap();
        let routine = catalog
            .iter()
            .find(|routine| routine.manifest.id == LIFESTYLE_ROUTINE_ID)
            .expect("the Lifestyle Routine ships in the catalog");
        let manifest = &routine.manifest;
        assert_eq!(manifest.schema, 2);
        assert_eq!(manifest.icon.as_deref(), Some("person"));
        assert_eq!(manifest.doc, "routines/lifestyle/Lifestyle.md");
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        // The coach is the agent_doc AND a scaffolded file: the scaffold
        // entry is what gives the agent_doc destination a shipped asset.
        assert_eq!(
            manifest.agent_doc.as_deref(),
            Some("routines/lifestyle/coach.md")
        );
        assert!(manifest.scaffold.iter().any(|entry| matches!(
            entry,
            ScaffoldEntry::File { path, .. } if path == "routines/lifestyle/coach.md"
        )));
        // Plan and dashboard in reach; the Vision demoted to "The long view";
        // log.md deliberately gets no row (V14 §13.2).
        let links: Vec<(&str, Option<&str>)> = manifest
            .links
            .iter()
            .map(|link| (link.open.as_str(), link.group.as_deref()))
            .collect();
        assert_eq!(
            links,
            vec![
                ("lifestyle/plan.md", None),
                ("lifestyle/vision.md", Some("The long view")),
                ("lifestyle/site/index.html", None),
            ]
        );
        assert_eq!(manifest.links[2].kind, LinkKind::Browser);
        // Every skill here is judgment, not filing — no fast tier anywhere.
        let skills: Vec<(&str, bool, ModelTier)> = manifest
            .skills
            .iter()
            .map(|skill| (skill.id.as_str(), skill.kind.is_setup(), skill.model))
            .collect();
        assert_eq!(
            skills,
            vec![
                ("money-ritual", false, ModelTier::Default),
                ("plan-recheck", false, ModelTier::Default),
                ("connect-finance-data", true, ModelTier::Default),
                ("set-up-lifestyle", true, ModelTier::Default),
            ]
        );
        let onboarding = manifest.onboarding.as_ref().unwrap();
        assert!(
            manifest
                .skills
                .iter()
                .any(|skill| skill.file == onboarding.skill)
        );
        for file in declared_files(manifest) {
            if let Some(source) = &file.source {
                assert!(routine.asset(source).is_some(), "missing asset {source:?}");
            }
        }
    }

    #[test]
    fn health_catalog_routine_parses() {
        let routine = catalog_routine(HEALTH_ROUTINE_ID)
            .unwrap()
            .expect("the Health Routine ships in the catalog");
        let manifest = &routine.manifest;
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        assert_eq!(manifest.doc, "routines/health/Health.md");
        assert_eq!(
            manifest.agent_doc.as_deref(),
            Some("routines/health/conventions.md")
        );
        let links: Vec<(&str, Option<&str>, &str)> = manifest
            .links
            .iter()
            .map(|link| {
                (
                    link.name.as_str(),
                    link.action.as_deref(),
                    link.open.as_str(),
                )
            })
            .collect();
        assert_eq!(
            links,
            vec![
                ("Check in", Some("thock::HealthCheckIn"), ""),
                ("Log energy", Some("thock::LogEnergy"), ""),
                (
                    "This month's timeline",
                    None,
                    "health/timeline/{this_month}.md"
                ),
                ("Dashboard", None, "health/site/index.html"),
                ("Medications", None, "health/medications.md"),
            ]
        );
        assert_eq!(manifest.version, 3);
        let dashboard = manifest
            .links
            .iter()
            .find(|link| link.id == "dashboard")
            .expect("the dashboard link");
        assert_eq!(dashboard.kind, LinkKind::Browser);
        assert!(manifest.scaffold.iter().any(|entry| matches!(
            entry,
            ScaffoldEntry::File { path, source, upgrade: true }
                if path == "health/site/index.html" && source.as_deref() == Some("assets/index.html")
        )));
        assert_eq!(
            crate::web_pane::route("/vault/health/site/index.html", Path::new("/vault"), true),
            crate::web_pane::LinkRoute::WebPane
        );
        assert_eq!(manifest.collections.len(), 1);
        assert_eq!(manifest.collections[0].path, "health/exams");
        assert_eq!(manifest.collections[0].group_by.as_deref(), Some("kind"));
        let skills: Vec<(&str, bool)> = manifest
            .skills
            .iter()
            .map(|skill| (skill.id.as_str(), skill.kind.is_setup()))
            .collect();
        assert_eq!(
            skills,
            vec![
                ("health-check", false),
                ("import-exam", false),
                ("setup-health", true),
            ]
        );
        assert_eq!(
            manifest
                .onboarding
                .as_ref()
                .map(|onboarding| onboarding.skill.as_str()),
            Some("routines/health/skills/setup-health.md")
        );
        let dirs: Vec<&str> = manifest
            .scaffold
            .iter()
            .filter_map(|entry| match entry {
                ScaffoldEntry::Dir { path } => Some(path.as_str()),
                ScaffoldEntry::File { .. } => None,
            })
            .collect();
        assert_eq!(
            dirs,
            vec![
                "health",
                "health/exams",
                "health/log",
                "health/timeline",
                "health/site"
            ]
        );
        for file in declared_files(manifest) {
            if let Some(source) = &file.source {
                assert!(routine.asset(source).is_some(), "missing asset {source:?}");
            }
        }
    }

    #[test]
    fn installing_health_records_the_day_the_timeline_starts_from() {
        let root = tempfile::tempdir().unwrap();
        crate::vault::scaffold_vault(root.path()).unwrap();
        install_routine(root.path(), HEALTH_ROUTINE_ID).unwrap();
        let VaultStatus::Valid(vault) = Vault::detect(root.path()) else {
            panic!("not a vault");
        };
        let entry = vault
            .config
            .routines
            .installed
            .iter()
            .find(|entry| entry.id == HEALTH_ROUTINE_ID)
            .expect("Health is registered");
        assert!(entry.enabled);
        assert!(entry.onboarding_installed_at.is_some());
    }

    #[test]
    fn health_is_not_installed_in_a_new_vault() {
        let root = tempfile::tempdir().unwrap();
        crate::vault::scaffold_vault(root.path()).unwrap();
        assert!(!root.path().join("routines/health").exists());
        assert!(!root.path().join("health").exists());
    }

    #[test]
    fn installing_health_scaffolds_its_files_and_keeps_edits() {
        let root = tempfile::tempdir().unwrap();
        let routine = catalog_routine(HEALTH_ROUTINE_ID).unwrap().unwrap();
        std::fs::create_dir_all(root.path().join("health")).unwrap();
        std::fs::write(root.path().join("health/check-in.md"), "# Mine\n").unwrap();
        materialize_routine(root.path(), &routine).unwrap();
        for path in [
            "routines/health/routine.toml",
            "routines/health/Health.md",
            "routines/health/conventions.md",
            "routines/health/skills/health-check.md",
            "routines/health/skills/import-exam.md",
            "routines/health/skills/setup-health.md",
            "health/medications.md",
            "health/notes.md",
            "health/site/index.html",
        ] {
            assert!(root.path().join(path).is_file(), "{path} was not written");
        }
        for dir in [
            "health/exams",
            "health/log",
            "health/timeline",
            "health/site",
        ] {
            assert!(root.path().join(dir).is_dir(), "{dir} was not created");
        }
        assert_eq!(
            std::fs::read_to_string(root.path().join("health/check-in.md")).unwrap(),
            "# Mine\n"
        );
    }

    #[test]
    fn catalog_parses() {
        let catalog = catalog().unwrap();
        assert_eq!(catalog.len(), 6);
        let manifest = &catalog[0].manifest;
        assert_eq!(manifest.id, TIMELINE_ROUTINE_ID);
        assert_eq!(manifest.schema, 2);
        assert_eq!(manifest.version, 14);
        assert_eq!(manifest.icon.as_deref(), Some("clock"));
        assert_eq!(manifest.doc, "routines/timeline/Timeline.md");
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        assert_eq!(manifest.skills.len(), 6);
        for skill in &manifest.skills {
            assert!(
                skill.file.starts_with("routines/timeline/skills/"),
                "skill outside the Routine's folder: {}",
                skill.file
            );
        }
        // The navigator rows are Routine-owned templated links (V7 §7.4),
        // plus the dashboard surface expressed as a browser link.
        let links: Vec<(&str, &str)> = manifest
            .links
            .iter()
            .map(|link| (link.id.as_str(), link.open.as_str()))
            .collect();
        assert_eq!(
            links,
            vec![
                ("today", "daily/{today}.md"),
                ("yesterday", "daily/{yesterday}.md"),
                ("this-week", "weekly/{this_week}.md"),
                ("last-week", "weekly/{last_week}.md"),
                ("weekly-dashboard", "weekly/site/index.html"),
                ("memory", "memory/index.md"),
            ]
        );
        assert!(manifest.links[0].create);
        assert_eq!(manifest.links[4].kind, LinkKind::Browser);
        // Places the rail keeps in reach vs. the ones it demotes (V11 §4).
        let grouped: Vec<(&str, Option<&str>)> = manifest
            .links
            .iter()
            .map(|link| (link.id.as_str(), link.group.as_deref()))
            .collect();
        assert_eq!(
            grouped,
            vec![
                ("today", None),
                ("yesterday", Some("Older notes")),
                ("this-week", None),
                ("last-week", Some("Older notes")),
                ("weekly-dashboard", None),
                ("memory", Some("Older notes")),
            ]
        );
        // The one-time steps are setup, not rituals — that classification is
        // what keeps them out of the panel's ritual list.
        let setup: Vec<&str> = manifest
            .skills
            .iter()
            .filter(|skill| skill.kind.is_setup())
            .map(|skill| skill.id.as_str())
            .collect();
        assert_eq!(setup, vec!["connect-google-workspace", "onboarding"]);
        // The onboarding entry points at a file that is also a regular skill,
        // so materialization and removal treat it like any other skill.
        let onboarding = manifest.onboarding.as_ref().unwrap();
        assert!(
            manifest
                .skills
                .iter()
                .any(|skill| skill.file == onboarding.skill)
        );
        // Every declared file with a source must have a bundled asset, in
        // every catalog Routine — a manifest entry without one makes
        // `materialize_routine` fail for every vault.
        for routine in &catalog {
            for file in declared_files(&routine.manifest) {
                if let Some(source) = &file.source {
                    assert!(
                        routine.asset(source).is_some(),
                        "{} is missing asset {source:?}",
                        routine.manifest.id
                    );
                }
            }
        }
    }

    #[test]
    fn link_groups_and_skill_kinds_parse_and_round_trip() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "finance"
            name = "Finance"
            doc = "routines/finance/Finance.md"
            [[link]]
            name = "Plan"
            open = "finance/plan.md"
            [[link]]
            name = "Last Year"
            open = "finance/2025.md"
            group = "Archive"
            [[skill]]
            id = "sweep"
            name = "Sweep"
            file = "routines/finance/skills/sweep.md"
            [[skill]]
            id = "connect"
            name = "Connect"
            kind = "setup"
            file = "routines/finance/skills/connect.md"
            "#,
        )
        .unwrap();
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        assert_eq!(manifest.links[0].group, None);
        assert_eq!(manifest.links[1].group.as_deref(), Some("Archive"));
        assert_eq!(manifest.skills[0].kind, SkillKind::Ritual);
        assert_eq!(manifest.skills[1].kind, SkillKind::Setup);

        let rendered = render_manifest_toml(&manifest).unwrap();
        // Ritual is the default, so it stays out of a rendered definition.
        assert!(!rendered.contains(r#"kind = "ritual""#));
        assert!(rendered.contains(r#"kind = "setup""#));
        assert_eq!(parse_manifest(&rendered).unwrap(), manifest);
    }

    #[test]
    fn collections_parse_and_round_trip() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "reading"
            name = "Reading"
            doc = "routines/reading/Reading.md"
            [[collection]]
            name = "Books"
            path = "reference/readwise/books/"
            [[collection]]
            name = "Authors"
            path = "reference/readwise/books"
            group_by = "author"
            [[collection]]
            id = "books"
            name = "Again"
            path = "elsewhere"
            "#,
        )
        .unwrap();
        assert_eq!(
            manifest.warnings,
            vec!["duplicate collection id \"books\"; keeping the first".to_string()]
        );
        assert_eq!(manifest.collections.len(), 2);
        assert_eq!(manifest.collections[0].id, "books");
        assert_eq!(manifest.collections[0].path, "reference/readwise/books");
        assert_eq!(manifest.collections[0].group_by, None);
        assert_eq!(manifest.collections[1].id, "authors");
        assert_eq!(manifest.collections[1].group_by.as_deref(), Some("author"));

        let rendered = render_manifest_toml(&manifest).unwrap();
        let mut reparsed = parse_manifest(&rendered).unwrap();
        reparsed.warnings = manifest.warnings.clone();
        assert_eq!(reparsed, manifest);
    }

    #[test]
    fn skill_model_tiers_parse_and_round_trip() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "inbox"
            name = "Inbox"
            doc = "routines/inbox/Inbox.md"
            [[skill]]
            id = "triage"
            name = "Triage"
            model = "fast"
            file = "routines/inbox/skills/triage.md"
            [[skill]]
            id = "review"
            name = "Review"
            file = "routines/inbox/skills/review.md"
            "#,
        )
        .unwrap();
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        assert_eq!(manifest.skills[0].model, ModelTier::Fast);
        assert_eq!(manifest.skills[1].model, ModelTier::Default);

        let rendered = render_manifest_toml(&manifest).unwrap();
        // The default tier stays absent, like the default skill kind.
        assert!(rendered.contains(r#"model = "fast""#));
        assert!(!rendered.contains(r#"model = "default""#));
        assert_eq!(parse_manifest(&rendered).unwrap(), manifest);
    }

    #[test]
    fn an_unknown_skill_model_warns_and_uses_the_default() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "inbox"
            name = "Inbox"
            doc = "routines/inbox/Inbox.md"
            [[skill]]
            id = "triage"
            name = "Triage"
            model = "haiku"
            file = "routines/inbox/skills/triage.md"
            "#,
        )
        .unwrap();
        assert_eq!(manifest.skills[0].model, ModelTier::Default);
        assert_eq!(manifest.warnings.len(), 1);
        assert!(
            manifest.warnings[0].contains("haiku"),
            "{:?}",
            manifest.warnings
        );
    }

    #[test]
    fn an_unknown_skill_kind_warns_and_stays_a_ritual() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "finance"
            name = "Finance"
            doc = "routines/finance/Finance.md"
            [[skill]]
            id = "sweep"
            name = "Sweep"
            kind = "chore"
            file = "routines/finance/skills/sweep.md"
            "#,
        )
        .unwrap();
        assert_eq!(manifest.skills[0].kind, SkillKind::Ritual);
        assert_eq!(manifest.warnings.len(), 1);
        assert!(
            manifest.warnings[0].contains("chore"),
            "{:?}",
            manifest.warnings
        );
    }

    #[test]
    fn surface_alias_maps_to_browser_link() {
        let manifest = parse_manifest(
            r#"
            schema = 1
            id = "legacy"
            name = "Legacy"
            doc = "areas/Legacy.md"
            [[surface]]
            kind = "dashboard"
            name = "My Dashboard"
            open = "site/index.html"
            "#,
        )
        .unwrap();
        assert_eq!(manifest.links.len(), 1);
        assert_eq!(manifest.links[0].id, "my-dashboard");
        assert_eq!(manifest.links[0].kind, LinkKind::Browser);
        assert_eq!(manifest.links[0].open, "site/index.html");
    }

    #[test]
    fn per_item_icons_parse_and_round_trip() {
        let source = r#"
            schema = 2
            id = "finance"
            name = "Finance"
            doc = "routines/finance/Finance.md"
            [[link]]
            name = "Plan"
            open = "finance/plan.md"
            icon = "hash"
            [[link]]
            name = "Ledger"
            open = "finance/ledger.csv"
            [[skill]]
            id = "close-month"
            name = "Close Month"
            file = "routines/finance/skills/close-month.md"
            icon = "envelope"
            [[skill]]
            id = "reconcile"
            name = "Reconcile"
            file = "routines/finance/skills/reconcile.md"
            "#;
        let manifest = parse_manifest(source).unwrap();
        assert!(manifest.warnings.is_empty(), "{:?}", manifest.warnings);
        assert_eq!(manifest.links[0].icon.as_deref(), Some("hash"));
        assert_eq!(manifest.links[1].icon, None);
        assert_eq!(manifest.skills[0].icon.as_deref(), Some("envelope"));
        assert_eq!(manifest.skills[1].icon, None);

        // Migration rewrites the definition; the icons must survive it.
        let rendered = render_manifest_toml(&manifest).unwrap();
        assert_eq!(parse_manifest(&rendered).unwrap(), manifest);
    }

    #[test]
    fn unknown_keys_warn_instead_of_failing() {
        let manifest = parse_manifest(
            r#"
            schema = 2
            id = "finance"
            name = "Finance"
            doc = "routines/finance/Finance.md"
            colour = "green"
            [[link]]
            name = "Plan"
            open = "finance/plan.md"
            crate = true
            "#,
        )
        .unwrap();
        assert_eq!(manifest.warnings.len(), 2, "{:?}", manifest.warnings);
        assert!(manifest.warnings.iter().any(|w| w.contains("colour")));
        assert!(manifest.warnings.iter().any(|w| w.contains("link.crate")));
        // The typo'd `crate` was ignored; the link still resolved.
        assert!(!manifest.links[0].create);
    }

    #[test]
    fn invalid_manifests_are_errors_not_panics() {
        assert!(parse_manifest("not [valid toml").is_err());
        // Missing required field.
        assert!(parse_manifest("schema = 2\nid = \"x\"\ndoc = \"d.md\"").is_err());
        // Bad id shape.
        assert!(
            parse_manifest("schema = 2\nid = \"../evil\"\nname = \"E\"\ndoc = \"d.md\"").is_err()
        );
    }

    #[test]
    fn scaffold_preinstalls_timeline_routine() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        assert!(dir.path().join("routines/timeline/routine.toml").is_file());
        assert!(dir.path().join("routines/timeline/Timeline.md").is_file());
        assert!(
            dir.path()
                .join("routines/timeline/skills/week-review.md")
                .is_file()
        );
        assert!(dir.path().join("weekly/site/index.html").is_file());
        assert!(dir.path().join("weekly/site/data.js").is_file());
        // Provenance: the hash lockfile under .thock/routines/.
        assert!(files_lock_path(dir.path(), TIMELINE_ROUTINE_ID).is_file());
        // The core authoring files ship with every vault (V7 §7.2).
        assert!(dir.path().join(ROUTINES_REFERENCE_PATH).is_file());
        assert!(dir.path().join(NEW_ROUTINE_SKILL_PATH).is_file());
        assert!(dir.path().join(SET_LANGUAGE_SKILL_PATH).is_file());
        assert!(dir.path().join(SET_PROFILE_SKILL_PATH).is_file());
        assert!(dir.path().join(CUSTOMIZE_APP_SKILL_PATH).is_file());
        assert!(dir.path().join(crate::memory::REFLECT_SKILL_PATH).is_file());
        assert!(
            dir.path()
                .join(crate::memory::REBUILD_MEMORY_SKILL_PATH)
                .is_file()
        );
        assert!(dir.path().join(crate::memory::INDEX_PATH).is_file());
        assert!(dir.path().join(crate::memory::INBOX_PATH).is_file());
        // The agent instruction file and its per-CLI links (V18 §5.1), and
        // the first-run guide pages (V18 §5.3–5.4).
        assert!(dir.path().join(AGENT_INSTRUCTIONS_PATH).is_file());
        assert!(
            dir.path()
                .join(crate::getting_started::GUIDE_PATH)
                .is_file()
        );
        assert!(
            dir.path()
                .join(crate::getting_started::CUSTOMIZE_PATH)
                .is_file()
        );
        assert!(
            dir.path()
                .join(crate::getting_started::WELCOME_TOUR_SKILL_PATH)
                .is_file()
        );
        for link_name in AGENT_INSTRUCTION_LINKS {
            let link = dir.path().join(link_name);
            assert_eq!(
                fs::read_to_string(&link).unwrap(),
                fs::read_to_string(dir.path().join(AGENT_INSTRUCTIONS_PATH)).unwrap(),
                "{link_name} doesn't resolve to AGENTS.md"
            );
        }
        // Slash-command bridges are generated for every skill so a `claude`
        // or `gemini` session opened in the vault can invoke `/<skill-id>`.
        for skill_id in ["week-review", "wrap-today", "wrap-yesterday", "onboarding"] {
            assert!(
                dir.path()
                    .join(format!(".claude/skills/{skill_id}/SKILL.md"))
                    .is_file(),
                "missing Claude bridge for {skill_id}"
            );
            assert!(
                dir.path()
                    .join(format!(".gemini/commands/{skill_id}.toml"))
                    .is_file(),
                "missing Gemini bridge for {skill_id}"
            );
        }

        let vault = detect(dir.path());
        let installed = &vault.config.routines.installed;
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].id, TIMELINE_ROUTINE_ID);
        assert_eq!(installed[1].id, INBOX_ROUTINE_ID);
        assert!(installed.iter().all(|entry| entry.enabled));
        assert_eq!(enabled_routine_manifests(&vault).len(), 2);
    }

    #[test]
    fn claude_bridges_carry_frontmatter_and_survive_edits() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let bridge = dir.path().join(".claude/skills/wrap-today/SKILL.md");
        let content = fs::read_to_string(&bridge).unwrap();
        // Diego's choice: explicit `/wrap-today` only, never model-invoked.
        assert!(content.contains("disable-model-invocation: true"));
        // Body points back to the canonical skill file — one source of truth.
        assert!(content.contains("routines/timeline/skills/wrap-today.md"));

        // create-if-missing: a user (or their LLM) edit survives re-materialize.
        fs::write(&bridge, "edited by hand").unwrap();
        let routine = catalog_routine(TIMELINE_ROUTINE_ID).unwrap().unwrap();
        materialize_routine(dir.path(), &routine).unwrap();
        assert_eq!(fs::read_to_string(&bridge).unwrap(), "edited by hand");

        // An edited bridge is preserved on removal, like any user-touched file.
        let plan = plan_removal(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(
            plan.keep_modified
                .contains(&".claude/skills/wrap-today/SKILL.md".to_string())
        );
    }

    #[test]
    fn gemini_bridges_are_valid_toml_and_share_the_claude_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let bridge = dir.path().join(".gemini/commands/wrap-today.toml");
        let content = fs::read_to_string(&bridge).unwrap();
        let parsed: toml::Table = toml::from_str(&content).unwrap();
        assert!(
            parsed["prompt"]
                .as_str()
                .unwrap()
                .contains("routines/timeline/skills/wrap-today.md")
        );
        assert!(parsed["description"].as_str().unwrap().len() > 0);

        // create-if-missing: a user edit survives re-materialize, and an
        // unmodified bridge is deleted on removal while an edited one stays.
        let plan = plan_removal(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(
            plan.delete
                .contains(&".gemini/commands/wrap-today.toml".to_string())
        );
        fs::write(&bridge, "edited by hand").unwrap();
        let routine = catalog_routine(TIMELINE_ROUTINE_ID).unwrap().unwrap();
        materialize_routine(dir.path(), &routine).unwrap();
        assert_eq!(fs::read_to_string(&bridge).unwrap(), "edited by hand");
        let plan = plan_removal(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(
            plan.keep_modified
                .contains(&".gemini/commands/wrap-today.toml".to_string())
        );
    }

    #[test]
    fn scaffold_registry_versions_match_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let vault = detect(dir.path());
        for entry in &vault.config.routines.installed {
            let routine = catalog_routine(&entry.id).unwrap().unwrap();
            assert_eq!(
                entry.version, routine.manifest.version,
                "DEFAULT_CONFIG_TOML's {} version drifted from the shipped manifest",
                entry.id
            );
        }
    }

    #[test]
    fn agent_instruction_links_never_touch_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "my own instructions").unwrap();
        scaffold_vault(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap(),
            "my own instructions"
        );
        // The untouched link is real on the other name.
        assert!(
            dir.path()
                .join("GEMINI.md")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // Idempotent: a second pass changes nothing.
        materialize_core_files(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("CLAUDE.md")).unwrap(),
            "my own instructions"
        );
    }

    #[test]
    fn yaml_quote_escapes_control_and_quote_characters() {
        let name = "Wrap \"today\"\nand\ttab\r\\ \u{7}\u{85}";
        let quoted = yaml_quote(name);
        assert_eq!(
            quoted,
            "\"Wrap \\\"today\\\"\\nand\\ttab\\r\\\\ \\u0007\\u0085\""
        );
        let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&quoted).unwrap();
        assert_eq!(parsed.as_str().unwrap(), name);
    }

    #[test]
    fn claude_bridge_frontmatter_survives_a_multiline_skill_name() {
        let skill = parse_manifest(
            r#"
schema = 2
id = "demo"
name = "Demo"
version = 1
doc = "routines/demo/README.md"

[[skill]]
id = "wrap"
name = "Wrap\nthe \"day\"\tnow"
file = "routines/demo/skills/wrap.md"
summary = "Line one\nline two"
"#,
        )
        .unwrap()
        .skills
        .remove(0);
        assert_eq!(skill.name, "Wrap\nthe \"day\"\tnow");

        let content = claude_bridge_content(&skill);
        let frontmatter = content
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map(|(frontmatter, _)| frontmatter)
            .unwrap();
        let parsed: serde_yaml_ng::Mapping = serde_yaml_ng::from_str(frontmatter).unwrap();
        assert_eq!(parsed["name"].as_str().unwrap(), skill.name);
        assert_eq!(
            parsed["description"].as_str().unwrap(),
            "Line one\nline two"
        );
    }

    #[test]
    fn toml_quote_escapes_control_and_quote_characters() {
        let quoted = toml_quote("a \"b\"\nc\\d");
        let table: toml::Table = toml::from_str(&format!("value = {quoted}")).unwrap();
        assert_eq!(table["value"].as_str().unwrap(), "a \"b\"\nc\\d");
    }

    #[test]
    fn reconcile_backfills_missing_files_on_existing_vault() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        // Simulate a vault scaffolded by an older app that lacked bridges and
        // a skill file: drop the whole `.claude` tree and one skill.
        fs::remove_dir_all(dir.path().join(".claude")).unwrap();
        fs::remove_file(
            dir.path()
                .join("routines/timeline/skills/wrap-yesterday.md"),
        )
        .unwrap();
        fs::remove_file(dir.path().join(ROUTINES_REFERENCE_PATH)).unwrap();

        let vault = detect(dir.path());
        reconcile_vault(&vault).unwrap();
        assert!(
            dir.path()
                .join("routines/timeline/skills/wrap-yesterday.md")
                .is_file()
        );
        assert!(
            dir.path()
                .join(".claude/skills/wrap-today/SKILL.md")
                .is_file()
        );
        assert!(dir.path().join(ROUTINES_REFERENCE_PATH).is_file());
    }

    #[test]
    fn reconcile_skips_disabled_routines() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        deactivate_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        deactivate_routine(dir.path(), INBOX_ROUTINE_ID).unwrap();
        fs::remove_dir_all(dir.path().join(".claude")).unwrap();

        let vault = detect(dir.path());
        reconcile_vault(&vault).unwrap();
        assert!(!dir.path().join(".claude").exists());
    }

    #[test]
    fn an_unmodified_shipped_file_is_upgraded_in_place() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        // Simulate a vault whose Week Review is an older shipped version:
        // the file differs from the catalog, but its hash is what the lock
        // recorded when it was last materialized.
        let relative = "routines/timeline/skills/week-review.md";
        let older = "# Week Review\n\nThe previous release's text.\n";
        fs::write(dir.path().join(relative), older).unwrap();
        let mut lock = load_files_lock(dir.path(), TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        lock.files
            .insert(relative.to_string(), content_hash(older.as_bytes()));
        write_files_lock(dir.path(), TIMELINE_ROUTINE_ID, &lock).unwrap();

        let vault = detect(dir.path());
        reconcile_vault(&vault).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(relative)).unwrap(),
            TIMELINE_WEEK_REVIEW_SKILL
        );
        assert!(pending_updates(dir.path()).is_empty());
    }

    #[test]
    fn a_user_edited_file_is_staged_once_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let relative = "routines/timeline/skills/week-review.md";
        let skill_path = dir.path().join(relative);
        fs::write(&skill_path, "my edited skill").unwrap();
        // The release changed the shipped file since the lock was written.
        let mut lock = load_files_lock(dir.path(), TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        lock.files
            .insert(relative.to_string(), content_hash(b"an older shipped text"));
        write_files_lock(dir.path(), TIMELINE_ROUTINE_ID, &lock).unwrap();

        let vault = detect(dir.path());
        reconcile_vault(&vault).unwrap();
        assert_eq!(fs::read_to_string(&skill_path).unwrap(), "my edited skill");
        assert_eq!(pending_updates(dir.path()), vec![relative.to_string()]);
        let pending = dir
            .path()
            .join(VAULT_MARKER_DIR)
            .join(PENDING_UPDATES_DIR)
            .join(relative);
        assert_eq!(
            fs::read_to_string(&pending).unwrap(),
            TIMELINE_WEEK_REVIEW_SKILL
        );

        // The ritual handled it (declined, say): the same shipped version is
        // not staged again, and the user's file still stands.
        fs::remove_file(&pending).unwrap();
        reconcile_vault(&vault).unwrap();
        assert!(pending_updates(dir.path()).is_empty());
        assert_eq!(fs::read_to_string(&skill_path).unwrap(), "my edited skill");

        // The user brought the file back to the shipped text by hand: the
        // pending copy, had it been left behind, is cleared.
        fs::write(&pending, "stale").unwrap();
        fs::write(&skill_path, TIMELINE_WEEK_REVIEW_SKILL).unwrap();
        reconcile_vault(&vault).unwrap();
        assert!(!pending.exists());
    }

    #[test]
    fn edited_core_files_are_staged_and_pristine_ones_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        // Set Language appended to AGENTS.md: the user's file now, so a newer
        // shipped version must wait under pending rather than replace it.
        let agents = dir.path().join(AGENT_INSTRUCTIONS_PATH);
        let edited = format!("{AGENT_INSTRUCTIONS}\n## Language\n\nPortuguese.\n");
        fs::write(&agents, &edited).unwrap();
        let lock_path = core_files_lock_path(dir.path());
        let mut lock = load_lock_at(&lock_path).unwrap().unwrap();
        lock.files.insert(
            AGENT_INSTRUCTIONS_PATH.to_string(),
            content_hash(b"an older shipped AGENTS.md"),
        );
        // And Set Profile is an older shipped version nobody edited.
        let profile_skill = dir.path().join(SET_PROFILE_SKILL_PATH);
        fs::write(&profile_skill, "older shipped set-profile").unwrap();
        lock.files.insert(
            SET_PROFILE_SKILL_PATH.to_string(),
            content_hash(b"older shipped set-profile"),
        );
        write_lock_at(&lock_path, &lock).unwrap();

        materialize_core_files(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&agents).unwrap(), edited);
        assert_eq!(
            fs::read_to_string(&profile_skill).unwrap(),
            SET_PROFILE_SKILL
        );
        assert_eq!(
            pending_updates(dir.path()),
            vec![AGENT_INSTRUCTIONS_PATH.to_string()]
        );
        assert!(dir.path().join(UPDATE_RITUALS_SKILL_PATH).is_file());
    }

    #[test]
    fn enabling_health_offers_the_rituals_it_needs_again() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let wrap = "routines/timeline/skills/wrap-today.md";
        let wrap_path = dir.path().join(wrap);
        let edited_wrap = "# Wrap Today\n\nMy own wrap, before health.\n";
        fs::write(&wrap_path, edited_wrap).unwrap();
        // Week Review is an older shipped copy nobody edited.
        let review = "routines/timeline/skills/week-review.md";
        let older_review = "# Week Review\n\nThe previous release's text.\n";
        fs::write(dir.path().join(review), older_review).unwrap();
        let mut timeline_lock = load_files_lock(dir.path(), TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        timeline_lock
            .files
            .insert(review.to_string(), content_hash(older_review.as_bytes()));
        write_files_lock(dir.path(), TIMELINE_ROUTINE_ID, &timeline_lock).unwrap();
        // Reflect was edited, and its update declined before Health mattered.
        let reflect_path = dir.path().join(crate::memory::REFLECT_SKILL_PATH);
        fs::write(&reflect_path, "my reflect").unwrap();
        let mut updates = FilesLock::default();
        for (relative, text) in [
            (wrap, TIMELINE_WRAP_TODAY_SKILL),
            (
                crate::memory::REFLECT_SKILL_PATH,
                crate::memory::REFLECT_SKILL,
            ),
        ] {
            updates
                .files
                .insert(relative.to_string(), content_hash(text.as_bytes()));
        }
        write_lock_at(&updates_lock_path(dir.path()), &updates).unwrap();
        // Rebuild Memory is the person's copy, untouched since it shipped.
        let rebuild_path = dir.path().join(crate::memory::REBUILD_MEMORY_SKILL_PATH);

        let vault = detect(dir.path());
        reconcile_vault(&vault).unwrap();
        assert!(
            !pending_updates(dir.path()).contains(&wrap.to_string()),
            "declined, so reconcile alone doesn't offer it"
        );

        install_routine(dir.path(), HEALTH_ROUTINE_ID).unwrap();
        assert_eq!(
            pending_updates(dir.path()),
            vec![
                wrap.to_string(),
                crate::memory::REFLECT_SKILL_PATH.to_string()
            ]
        );
        let pending = dir.path().join(VAULT_MARKER_DIR).join(PENDING_UPDATES_DIR);
        assert_eq!(
            fs::read_to_string(pending.join(wrap)).unwrap(),
            TIMELINE_WRAP_TODAY_SKILL
        );
        assert_eq!(fs::read_to_string(&wrap_path).unwrap(), edited_wrap);
        assert_eq!(fs::read_to_string(&reflect_path).unwrap(), "my reflect");
        assert_eq!(
            fs::read_to_string(dir.path().join(review)).unwrap(),
            TIMELINE_WEEK_REVIEW_SKILL
        );
        assert_eq!(
            fs::read_to_string(&rebuild_path).unwrap(),
            crate::memory::REBUILD_MEMORY_SKILL
        );

        // Declined again: the next reconcile keeps it declined.
        fs::remove_file(pending.join(wrap)).unwrap();
        reconcile_vault(&detect(dir.path())).unwrap();
        assert!(!pending_updates(dir.path()).contains(&wrap.to_string()));
    }

    #[test]
    fn enabling_health_leaves_a_missing_ritual_to_its_routine() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        deactivate_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let wrap = dir.path().join("routines/timeline/skills/wrap-today.md");
        fs::remove_file(&wrap).unwrap();
        install_routine(dir.path(), HEALTH_ROUTINE_ID).unwrap();
        assert!(!wrap.exists());
        assert!(pending_updates(dir.path()).is_empty());
    }

    #[test]
    fn enabling_health_leaves_a_ritual_that_has_the_step_alone() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        // Merged earlier through Update Rituals: the person's words and the step.
        let wrap = "routines/timeline/skills/wrap-today.md";
        let merged = "# Wrap Today\n\nMy own steps.\n\n## 6. Tag the day's health lines (only if `routines/health/` exists)\n\nTag them.\n";
        fs::write(dir.path().join(wrap), merged).unwrap();
        let reflect = format!(
            "{}\n- **No health\n  tag in memory, ever.** Mine, rewrapped.\n",
            "My reflect."
        );
        fs::write(dir.path().join(crate::memory::REFLECT_SKILL_PATH), &reflect).unwrap();

        install_routine(dir.path(), HEALTH_ROUTINE_ID).unwrap();
        assert!(pending_updates(dir.path()).is_empty());
        assert_eq!(fs::read_to_string(dir.path().join(wrap)).unwrap(), merged);
        // Every shipped ritual has its own marker, so a pristine copy is never offered.
        let timeline = catalog_routine(TIMELINE_ROUTINE_ID).unwrap().unwrap();
        for (path, marker) in HEALTH_RITUALS {
            let shipped = shipped_core_files()
                .into_iter()
                .find(|(relative, _)| *relative == path)
                .map(|(_, text)| text)
                .or_else(|| {
                    let source = format!("skills/{}", path.rsplit('/').next()?);
                    timeline.asset(&source)
                })
                .unwrap();
            assert!(has_health_step(shipped, marker), "{path}");
        }
    }

    #[test]
    fn enabling_health_leaves_a_switched_off_timeline_alone() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        deactivate_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let wrap = dir.path().join("routines/timeline/skills/wrap-today.md");
        fs::write(&wrap, "# Wrap Today\n\nMine, before health.\n").unwrap();
        // An untouched older Week Review would be replaced if Timeline were on.
        let review = "routines/timeline/skills/week-review.md";
        let older_review = "# Week Review\n\nThe previous release's text.\n";
        fs::write(dir.path().join(review), older_review).unwrap();
        let mut lock = load_files_lock(dir.path(), TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        lock.files
            .insert(review.to_string(), content_hash(older_review.as_bytes()));
        write_files_lock(dir.path(), TIMELINE_ROUTINE_ID, &lock).unwrap();

        install_routine(dir.path(), HEALTH_ROUTINE_ID).unwrap();
        assert!(
            pending_updates(dir.path())
                .iter()
                .all(|path| !path.starts_with("routines/timeline/")),
            "{:?}",
            pending_updates(dir.path())
        );
        assert_eq!(
            fs::read_to_string(&wrap).unwrap(),
            "# Wrap Today\n\nMine, before health.\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(review)).unwrap(),
            older_review
        );
    }

    #[test]
    fn a_failed_offer_still_leaves_health_on() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        fs::write(core_files_lock_path(dir.path()), "not = [a lock").unwrap();

        let error = install_routine(dir.path(), HEALTH_ROUTINE_ID).unwrap_err();
        let not_offered = error
            .downcast_ref::<HealthRitualsNotOffered>()
            .expect("the offer's own error");
        let message = not_offered.to_string();
        assert!(message.starts_with("Health is on, but"), "{message}");
        assert!(message.contains("core-files.lock"), "the cause: {message}");
        let vault = detect(dir.path());
        assert!(
            vault
                .config
                .routines
                .installed
                .iter()
                .any(|entry| entry.id == HEALTH_ROUTINE_ID && entry.enabled)
        );
    }

    #[test]
    fn a_health_step_counts_only_where_the_ritual_puts_it() {
        let wrap = HealthStep::Heading("Tag the day's health lines");
        assert!(has_health_step(
            "# Wrap\n\n## 6. Tag the day's health lines (only if …)\n",
            wrap
        ));
        assert!(!has_health_step(
            "# Wrap\n\nOne day I'll Tag the day's health lines here.\n",
            wrap
        ));
        let review = HealthStep::Words("Add a short `### Health` paragraph");
        assert!(!has_health_step(
            "# Week Review\n\n### Health & fitness\n\nMy own section.\n",
            review
        ));
        assert!(has_health_step(
            "Add a short\n`### Health` paragraph last.",
            review
        ));
    }

    #[test]
    fn set_up_health_recognises_the_wrap_that_tags() {
        let setup = include_str!("../assets/routines/health/skills/setup-health.md");
        let marker = "Tag the day's health lines";
        assert!(setup.contains(&format!("no heading containing\n`{marker}`")));
        assert!(setup.contains("`thock: update rituals`"));
        let flat = setup.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("look for `.thock/pending/routines/timeline/skills/wrap-today.md`"));
        assert!(flat.contains(
            "When it doesn't, and `.thock/config.toml` lists the `timeline` Routine as enabled, \
             say that turning the Health Routine off and on again offers the new Wrap under \
             **rituals to update**. When Timeline isn't enabled, say nothing more"
        ));
        assert!(
            TIMELINE_WRAP_TODAY_SKILL
                .lines()
                .any(|line| line.starts_with("## ") && line.contains(marker)),
            "Set Up Health looks for a heading Wrap Today has"
        );
        assert!(HEALTH_RITUALS.contains(&(
            "routines/timeline/skills/wrap-today.md",
            HealthStep::Heading(marker)
        )));
    }

    #[test]
    fn materialize_never_clobbers() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let skill_path = dir.path().join("routines/timeline/skills/week-review.md");
        fs::write(&skill_path, "my edited skill").unwrap();

        let routine = catalog_routine(TIMELINE_ROUTINE_ID).unwrap().unwrap();
        materialize_routine(dir.path(), &routine).unwrap();
        assert_eq!(fs::read_to_string(&skill_path).unwrap(), "my edited skill");
    }

    #[test]
    fn user_modified_definition_skips_packaged_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let manifest_path = vault_manifest_path(dir.path(), TIMELINE_ROUTINE_ID);
        let edited = fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("Daily & Weekly", "My Rhythm");
        fs::write(&manifest_path, &edited).unwrap();

        let routine = catalog_routine(TIMELINE_ROUTINE_ID).unwrap().unwrap();
        materialize_routine(dir.path(), &routine).unwrap();
        // The user's definition survives (and misses the upgrade, logged).
        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), edited);
        // The panel renders the edited name.
        let vault = detect(dir.path());
        assert_eq!(enabled_routine_manifests(&vault)[0].name, "My Rhythm");
    }

    #[test]
    fn plan_keeps_modified_files_and_delete_preserves_them() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let skill_path = dir.path().join("routines/timeline/skills/week-review.md");
        fs::write(&skill_path, "my edited skill").unwrap();

        let plan = plan_removal(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(!plan.vault_authored);
        assert_eq!(
            plan.keep_modified,
            vec!["routines/timeline/skills/week-review.md".to_string()]
        );
        assert!(
            plan.delete
                .contains(&"routines/timeline/routine.toml".to_string())
        );
        assert!(
            plan.delete
                .contains(&"routines/timeline/Timeline.md".to_string())
        );
        assert!(plan.delete.contains(&"weekly/site/index.html".to_string()));

        let outcome = delete_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert_eq!(
            outcome.kept_modified,
            vec!["routines/timeline/skills/week-review.md".to_string()]
        );
        assert!(skill_path.is_file());
        assert!(!dir.path().join("routines/timeline/Timeline.md").is_file());
        assert!(!dir.path().join("routines/timeline/routine.toml").exists());
        assert!(!dir.path().join("weekly/site").exists());
        // The generated bridges are unmodified, so removal deletes them; the
        // other pre-installed Routine's bridges stay.
        assert!(!dir.path().join(".claude/skills/week-review").exists());
        assert!(
            dir.path()
                .join(".claude/skills/triage-inbox/SKILL.md")
                .is_file()
        );
        assert!(!files_lock_path(dir.path(), TIMELINE_ROUTINE_ID).exists());
        assert!(!installed_routine_dir(dir.path(), TIMELINE_ROUTINE_ID).exists());
        assert!(dir.path().join(VAULT_MARKER_DIR).is_dir());

        let vault = detect(dir.path());
        let installed: Vec<&str> = vault
            .config
            .routines
            .installed
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(installed, vec![INBOX_ROUTINE_ID]);
        // Core config survives the registry rewrite.
        assert_eq!(vault.config.daily.dir, "daily");
    }

    #[test]
    fn delete_never_touches_user_notes() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let daily_note = dir.path().join("daily/2026-07-20.md");
        fs::write(&daily_note, "my day").unwrap();
        let weekly_note = dir.path().join("weekly/2026-W30.md");
        fs::write(&weekly_note, "my week").unwrap();

        delete_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert_eq!(fs::read_to_string(&daily_note).unwrap(), "my day");
        assert_eq!(fs::read_to_string(&weekly_note).unwrap(), "my week");
    }

    #[test]
    fn deactivate_then_reinstall_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();

        deactivate_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let vault = detect(dir.path());
        assert!(!vault.config.routines.installed[0].enabled);
        assert!(
            !enabled_routine_manifests(&vault)
                .iter()
                .any(|manifest| manifest.id == TIMELINE_ROUTINE_ID)
        );
        // Files stay on disk.
        assert!(dir.path().join("routines/timeline/Timeline.md").is_file());

        install_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let vault = detect(dir.path());
        assert!(vault.config.routines.installed[0].enabled);
        assert_eq!(vault.config.routines.installed.len(), 2);
    }

    #[test]
    fn install_rematerializes_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let doc_path = dir.path().join("routines/timeline/Timeline.md");
        fs::remove_file(&doc_path).unwrap();

        install_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(doc_path.is_file());
    }

    fn write_finance_routine(root: &Path) {
        let dir = root.join("routines/finance");
        fs::create_dir_all(dir.join("skills")).unwrap();
        fs::write(
            dir.join("routine.toml"),
            r#"schema = 2
id = "finance"
name = "Finance"
summary = "Money rhythm."
icon = "star"
doc = "routines/finance/Finance.md"
agent_doc = "routines/finance/AGENT.md"

[[link]]
name = "Plan 2026"
open = "finance/plan_2026.md"
kind = "editor"

[[scaffold]]
kind = "dir"
path = "finance"

[[skill]]
id = "friday-finance"
name = "Friday Finance"
file = "routines/finance/skills/friday-finance.md"
summary = "Weekly sweep."
"#,
        )
        .unwrap();
        fs::write(dir.join("Finance.md"), "# Finance\n").unwrap();
        fs::write(dir.join("AGENT.md"), "conventions\n").unwrap();
        fs::write(dir.join("skills/friday-finance.md"), "# Friday Finance\n").unwrap();
    }

    #[test]
    fn discover_activate_and_remove_vault_authored_routine() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        write_finance_routine(dir.path());

        // Discovery: found, valid, and unregistered — never auto-activated.
        let discovered = discover_routines(dir.path());
        let finance = discovered
            .iter()
            .find(|discovered| discovered.id == "finance")
            .unwrap();
        assert_eq!(finance.manifest.as_ref().unwrap().name, "Finance");
        let vault = detect(dir.path());
        assert_eq!(vault.config.routines.installed.len(), 2);

        // Activation: registry, lockfile, bridges, scaffold dirs.
        let manifest = activate_routine(dir.path(), "finance").unwrap();
        assert_eq!(manifest.name, "Finance");
        let vault = detect(dir.path());
        let entry = vault
            .config
            .routines
            .installed
            .iter()
            .find(|entry| entry.id == "finance")
            .unwrap();
        assert!(entry.enabled);
        assert!(files_lock_path(dir.path(), "finance").is_file());
        assert!(dir.path().join("finance").is_dir());
        let bridge = dir.path().join(".claude/skills/friday-finance/SKILL.md");
        assert!(bridge.is_file());
        assert!(
            fs::read_to_string(&bridge)
                .unwrap()
                .contains("routines/finance/skills/friday-finance.md")
        );

        // The panel loads it like any catalog Routine.
        let loaded = enabled_routine_manifests(&vault);
        assert!(loaded.iter().any(|manifest| manifest.id == "finance"));

        // Removal: the lockfile classifies files, unlike V3 where a
        // non-catalog bundle silently deleted nothing (V7 §5.3).
        fs::write(
            dir.path().join("routines/finance/skills/friday-finance.md"),
            "edited ritual",
        )
        .unwrap();
        let plan = plan_removal(dir.path(), "finance").unwrap();
        assert!(plan.vault_authored);
        assert!(
            plan.delete
                .contains(&"routines/finance/routine.toml".to_string())
        );
        assert!(
            plan.delete
                .contains(&"routines/finance/Finance.md".to_string())
        );
        assert!(
            plan.delete
                .contains(&"routines/finance/AGENT.md".to_string())
        );
        assert!(
            plan.keep_modified
                .contains(&"routines/finance/skills/friday-finance.md".to_string())
        );

        let outcome = delete_routine(dir.path(), "finance").unwrap();
        assert!(
            outcome
                .kept_modified
                .contains(&"routines/finance/skills/friday-finance.md".to_string())
        );
        assert!(
            dir.path()
                .join("routines/finance/skills/friday-finance.md")
                .is_file()
        );
        assert!(!dir.path().join("routines/finance/routine.toml").exists());
        let vault = detect(dir.path());
        assert!(
            !vault
                .config
                .routines
                .installed
                .iter()
                .any(|entry| entry.id == "finance")
        );
    }

    #[test]
    fn discovery_surfaces_invalid_manifests() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let broken = dir.path().join("routines/broken");
        fs::create_dir_all(&broken).unwrap();
        fs::write(broken.join("routine.toml"), "schema = 2\nid = \"broken\"\n").unwrap();

        let discovered = discover_routines(dir.path());
        let broken = discovered
            .iter()
            .find(|discovered| discovered.id == "broken")
            .unwrap();
        let error = broken.manifest.as_ref().unwrap_err();
        assert!(error.contains("name"), "unexpected error: {error}");
        // Activation refuses it too.
        assert!(activate_routine(dir.path(), "broken").is_err());
    }

    #[test]
    fn enabled_routine_with_broken_definition_is_an_error_row() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        write_finance_routine(dir.path());
        activate_routine(dir.path(), "finance").unwrap();
        fs::write(
            dir.path().join("routines/finance/routine.toml"),
            "no longer [valid",
        )
        .unwrap();

        let vault = detect(dir.path());
        let loads = enabled_routines(&vault);
        let finance = loads.iter().find(|load| load.id() == "finance").unwrap();
        match finance {
            RoutineLoad::Invalid { error, .. } => {
                assert!(!error.is_empty());
            }
            RoutineLoad::Loaded(_) => panic!("expected an error row"),
        }
        // A mismatched directory/id is invalid too, not silently renamed.
        fs::write(
            dir.path().join("routines/finance/routine.toml"),
            "schema = 2\nid = \"other\"\nname = \"X\"\ndoc = \"routines/finance/Finance.md\"\n",
        )
        .unwrap();
        let vault = detect(dir.path());
        let loads = enabled_routines(&vault);
        assert!(matches!(
            loads.iter().find(|load| load.id() == "finance").unwrap(),
            RoutineLoad::Invalid { .. }
        ));
    }

    #[test]
    fn refresh_fingerprint_tracks_manifests_and_ready_markers() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let base = refresh_fingerprint(dir.path());

        write_finance_routine(dir.path());
        let with_finance = refresh_fingerprint(dir.path());
        assert_ne!(base, with_finance);

        // An edit changes the fingerprint (the panel re-renders, §9 trap 2).
        let manifest_path = vault_manifest_path(dir.path(), "finance");
        let edited = fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("Finance", "Money");
        fs::write(&manifest_path, edited).unwrap();
        let after_edit = refresh_fingerprint(dir.path());
        assert_ne!(with_finance, after_edit);

        // A ready marker changes it too, and activation clears the marker.
        let marker = ready_marker_path(dir.path(), "finance");
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "").unwrap();
        assert_eq!(
            pending_ready_markers(dir.path()),
            vec!["finance".to_string()]
        );
        assert_ne!(after_edit, refresh_fingerprint(dir.path()));
        activate_routine(dir.path(), "finance").unwrap();
        assert!(!marker.exists());
        assert!(pending_ready_markers(dir.path()).is_empty());
    }

    #[test]
    fn resolve_link_templates() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();
        let vault = detect(dir.path());
        let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 21).unwrap();

        let resolved = resolve_link(&vault, "daily/{today}.md", today).unwrap();
        assert_eq!(resolved.relative_path, "daily/2026-07-21.md");
        assert_eq!(resolved.note, Some((NoteKind::Daily, today)));

        let resolved = resolve_link(&vault, "daily/{yesterday}.md", today).unwrap();
        assert_eq!(resolved.relative_path, "daily/2026-07-20.md");

        let resolved = resolve_link(&vault, "weekly/{this_week}.md", today).unwrap();
        assert_eq!(resolved.relative_path, "weekly/2026-W30.md");
        assert_eq!(
            resolved.note,
            Some((
                NoteKind::Weekly,
                chrono::NaiveDate::from_ymd_opt(2026, 7, 20).unwrap()
            ))
        );

        let resolved = resolve_link(&vault, "weekly/{last_week}.md", today).unwrap();
        assert_eq!(resolved.relative_path, "weekly/2026-W29.md");

        // Plain paths pass through with no note association.
        let resolved = resolve_link(&vault, "finance/plan.md", today).unwrap();
        assert_eq!(resolved.relative_path, "finance/plan.md");
        assert_eq!(resolved.note, None);

        // The vocabulary is closed: unknown tokens are errors, not typos
        // that silently open the wrong file.
        let resolved = resolve_link(&vault, "health/timeline/{this_month}.md", today).unwrap();
        assert_eq!(resolved.relative_path, "health/timeline/2026-07.md");
        assert_eq!(resolved.note, None);
        assert!(resolve_link(&vault, "finance/{month}.md", today).is_err());
        assert!(resolve_link(&vault, "daily/{today.md", today).is_err());
    }

    #[gpui::test]
    async fn ensure_link_target_creates_notes_from_template(cx: &mut gpui::TestAppContext) {
        let fake_fs = ::fs::FakeFs::new(cx.background_executor.clone());
        fake_fs
            .insert_tree(
                "/vault",
                serde_json::json!({
                    "templates": { "daily.md": crate::vault::DEFAULT_DAILY_TEMPLATE },
                }),
            )
            .await;
        let fs: Arc<dyn Fs> = fake_fs;
        let vault = Vault {
            root: PathBuf::from("/vault"),
            config: crate::vault::VaultConfig::default(),
        };
        let today = chrono::NaiveDate::from_ymd_opt(2026, 7, 20).unwrap();
        let time = chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap();

        // A date-template link creates from the note template, like Today.
        let resolved = resolve_link(&vault, "daily/{today}.md", today).unwrap();
        let path = ensure_link_target(&fs, &vault, true, &resolved, time)
            .await
            .unwrap();
        assert_eq!(path, Path::new("/vault/daily/2026-07-20.md"));
        assert!(
            fs.load(&path)
                .await
                .unwrap()
                .starts_with("# Monday, July 20, 2026")
        );

        // Existing files are never touched.
        fs.write(&path, b"user edits").await.unwrap();
        ensure_link_target(&fs, &vault, true, &resolved, time)
            .await
            .unwrap();
        assert_eq!(fs.load(&path).await.unwrap(), "user edits");

        // create = false leaves missing targets missing.
        let resolved = resolve_link(&vault, "finance/plan.md", today).unwrap();
        let path = ensure_link_target(&fs, &vault, false, &resolved, time)
            .await
            .unwrap();
        assert!(!fs.is_file(&path).await);

        // A plain create link becomes an empty file.
        let path = ensure_link_target(&fs, &vault, true, &resolved, time)
            .await
            .unwrap();
        assert_eq!(fs.load(&path).await.unwrap(), "");
    }

    /// The §2 migration: a pre-V7 vault (old registry key, `.thock/
    /// areas/` provenance, `areas/` + `skills/timeline/` layout) opens and
    /// migrates conservatively.
    #[test]
    fn migrates_pre_v7_vault_layout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Core scaffold, minus the Routine: mimic V6 by hand.
        fs::create_dir_all(root.join(VAULT_MARKER_DIR)).unwrap();
        fs::write(
            root.join(VAULT_MARKER_DIR).join(VAULT_CONFIG_FILE),
            "schema = 1\n\n[[areas.installed]]\nid = \"timeline\"\nenabled = true\nversion = 2\n",
        )
        .unwrap();
        let legacy_manifest = r#"schema  = 1
id      = "timeline"
name    = "Daily & Weekly"
version = 2
doc     = "areas/Timeline.md"

[[scaffold]]
kind = "dir"
path = "weekly/site"

[[scaffold]]
kind   = "file"
path   = "weekly/site/index.html"
source = "assets/index.html"

[[scaffold]]
kind   = "file"
path   = "weekly/site/data.js"
source = "assets/data.seed.js"

[[skill]]
id      = "week-review"
name    = "Week Review"
file    = "skills/timeline/week-review.md"

[[skill]]
id      = "wrap-today"
name    = "Wrap Today"
file    = "skills/timeline/wrap-today.md"

[[surface]]
kind = "dashboard"
name = "Weekly Dashboard"
open = "weekly/site/index.html"
"#;
        let legacy_dir = root.join(VAULT_MARKER_DIR).join("areas").join("timeline");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(legacy_dir.join("manifest.toml"), legacy_manifest).unwrap();
        // Old-layout files: the doc and wrap-today ship pristine (current
        // package bytes); week-review carries a user edit.
        fs::create_dir_all(root.join("areas")).unwrap();
        fs::create_dir_all(root.join("skills/timeline")).unwrap();
        fs::create_dir_all(root.join("weekly/site")).unwrap();
        fs::write(root.join("areas/Timeline.md"), TIMELINE_DOC).unwrap();
        fs::write(
            root.join("skills/timeline/wrap-today.md"),
            TIMELINE_WRAP_TODAY_SKILL,
        )
        .unwrap();
        fs::write(root.join("skills/timeline/week-review.md"), "my edits").unwrap();
        fs::write(root.join("weekly/site/index.html"), TIMELINE_DASHBOARD_HTML).unwrap();
        fs::write(root.join("weekly/site/data.js"), "existing feed").unwrap();

        let vault = detect(root);
        assert_eq!(vault.config.routines.installed.len(), 1);
        reconcile_vault(&vault).unwrap();

        // App-owned provenance moved silently; the legacy manifest is gone.
        assert!(!root.join(VAULT_MARKER_DIR).join("areas").exists());
        assert!(files_lock_path(root, TIMELINE_ROUTINE_ID).is_file());
        assert!(!legacy_installed_manifest_path(root, TIMELINE_ROUTINE_ID).exists());

        // Unmodified shipped files moved to the new layout; the old dirs
        // were pruned as they emptied.
        assert_eq!(
            fs::read_to_string(root.join("routines/timeline/Timeline.md")).unwrap(),
            TIMELINE_DOC
        );
        assert!(!root.join("areas").exists());
        assert_eq!(
            fs::read_to_string(root.join("routines/timeline/skills/wrap-today.md")).unwrap(),
            TIMELINE_WRAP_TODAY_SKILL
        );

        // The modified skill stayed put, and the written definition points
        // at it (never-clobber).
        assert_eq!(
            fs::read_to_string(root.join("skills/timeline/week-review.md")).unwrap(),
            "my edits"
        );
        let manifest = load_vault_manifest(root, TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        let week_review = manifest
            .skills
            .iter()
            .find(|skill| skill.id == "week-review")
            .unwrap();
        assert_eq!(week_review.file, "skills/timeline/week-review.md");
        let wrap_today = manifest
            .skills
            .iter()
            .find(|skill| skill.id == "wrap-today")
            .unwrap();
        assert_eq!(wrap_today.file, "routines/timeline/skills/wrap-today.md");

        // User data at unchanged paths was not touched.
        assert_eq!(
            fs::read_to_string(root.join("weekly/site/data.js")).unwrap(),
            "existing feed"
        );

        // The registry moved to the new key, stamped with the migrated
        // definition's version.
        let raw = fs::read_to_string(root.join(VAULT_MARKER_DIR).join(VAULT_CONFIG_FILE)).unwrap();
        assert!(raw.contains("[[routines.installed]]"), "{raw}");
        assert!(!raw.contains("[[areas.installed]]"), "{raw}");
        let vault = detect(root);
        assert_eq!(vault.config.routines.installed[0].version, 14);

        // Idempotent: a second pass changes nothing.
        let vault = detect(root);
        reconcile_vault(&vault).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("skills/timeline/week-review.md")).unwrap(),
            "my edits"
        );
        let manifest_after = load_vault_manifest(root, TIMELINE_ROUTINE_ID)
            .unwrap()
            .unwrap();
        assert_eq!(manifest_after, manifest);
    }

    #[test]
    fn onboarding_state_machine() {
        use OnboardingCheck::*;
        use OnboardingState::*;
        let now = Utc::now();
        let fresh = Some(now - chrono::Duration::hours(1));
        let stale = Some(now - chrono::Duration::hours(25));

        // Pending: marker wins; then the 24 h window decides.
        assert_eq!(
            check_onboarding(Some(Pending), fresh, true, now),
            MarkOnboarded
        );
        assert_eq!(
            check_onboarding(Some(Pending), stale, true, now),
            MarkOnboarded
        );
        assert_eq!(check_onboarding(Some(Pending), fresh, false, now), Nothing);
        assert_eq!(
            check_onboarding(Some(Pending), stale, false, now),
            PromptExpiry
        );
        // Pending with no timestamp is malformed — expire it rather than
        // badge forever.
        assert_eq!(
            check_onboarding(Some(Pending), None, false, now),
            PromptExpiry
        );

        // Expired: a late marker still completes; otherwise permanent silence.
        assert_eq!(
            check_onboarding(Some(Expired), stale, true, now),
            MarkOnboarded
        );
        assert_eq!(check_onboarding(Some(Expired), stale, false, now), Nothing);

        // Onboarded: terminal.
        assert_eq!(check_onboarding(Some(Onboarded), stale, true, now), Nothing);
        assert_eq!(
            check_onboarding(Some(Onboarded), stale, false, now),
            Nothing
        );

        // Pre-V5 / scaffolded (no state): quiet, but a marker completes.
        assert_eq!(check_onboarding(None, None, false, now), Nothing);
        assert_eq!(check_onboarding(None, None, true, now), MarkOnboarded);
    }

    #[test]
    fn install_sets_pending_only_for_new_entries() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();

        // Scaffolded pre-install: no onboarding state (quiet, decision 14).
        let vault = detect(dir.path());
        assert_eq!(vault.config.routines.installed[0].onboarding_state, None);

        // Re-enabling and reinstalling files never starts onboarding.
        deactivate_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        install_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let vault = detect(dir.path());
        assert_eq!(vault.config.routines.installed[0].onboarding_state, None);
        assert_eq!(
            vault.config.routines.installed[0].onboarding_installed_at,
            None
        );

        // A fresh entry after full removal enters the flow as pending — and a
        // stale done marker from the previous install must not instantly
        // "complete" it.
        let marker = onboarding_marker_path(dir.path(), TIMELINE_ROUTINE_ID);
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "done last time").unwrap();
        delete_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        assert!(!marker.exists(), "removal must clean the done marker");
        install_routine(dir.path(), TIMELINE_ROUTINE_ID).unwrap();
        let vault = detect(dir.path());
        let entry = vault
            .config
            .routines
            .installed
            .iter()
            .find(|entry| entry.id == TIMELINE_ROUTINE_ID)
            .unwrap();
        assert_eq!(entry.onboarding_state, Some(OnboardingState::Pending));
        assert!(entry.onboarding_installed_at.is_some());
    }

    #[test]
    fn set_onboarding_state_reports_change() {
        let dir = tempfile::tempdir().unwrap();
        scaffold_vault(dir.path()).unwrap();

        assert!(
            set_onboarding_state(dir.path(), TIMELINE_ROUTINE_ID, OnboardingState::Onboarded)
                .unwrap()
        );
        // Idempotent: the second transition reports no change, so one-shot
        // effects (the tour) can key off the return value.
        assert!(
            !set_onboarding_state(dir.path(), TIMELINE_ROUTINE_ID, OnboardingState::Onboarded)
                .unwrap()
        );
        let vault = detect(dir.path());
        assert_eq!(
            vault.config.routines.installed[0].onboarding_state,
            Some(OnboardingState::Onboarded)
        );
        // Unknown routines are a no-op, not an error.
        assert!(!set_onboarding_state(dir.path(), "nope", OnboardingState::Expired).unwrap());
    }

    /// The V5 spec §8 integration loop, minus the GPUI/terminal layer: a fake
    /// agent script receives the kickoff exactly as the PTY spawn would (one
    /// argv element, no shell interpolation of the command line), runs in the
    /// vault root, writes the done marker — and the state machine completes.
    #[cfg(unix)]
    #[test]
    // Blocking on a child process is the point of this test; there is no
    // async executor here.
    #[allow(clippy::disallowed_methods)]
    fn fake_agent_drives_launch_to_marker_loop() {
        use std::os::unix::fs::PermissionsExt as _;

        let vault = tempfile::tempdir().unwrap();
        scaffold_vault(vault.path()).unwrap();
        // Only a fresh registry entry goes pending, so simulate a real
        // Add-Routine: full removal, then install.
        delete_routine(vault.path(), TIMELINE_ROUTINE_ID).unwrap();
        install_routine(vault.path(), TIMELINE_ROUTINE_ID).unwrap();

        let scripts = tempfile::tempdir().unwrap();
        let script_path = scripts.path().join("fake-agent");
        fs::write(
            &script_path,
            "#!/bin/sh\n\
             printf '%s' \"$1\" > kickoff.txt\n\
             mkdir -p .thock/state/onboarded\n\
             printf 'migrated 3 notes' > .thock/state/onboarded/timeline\n",
        )
        .unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();

        // The connect flow stores a command line; quoting survives shlex.
        let command_line = shlex::try_quote(script_path.to_str().unwrap())
            .unwrap()
            .into_owned();
        let kickoff = crate::agent::run_skill_kickoff("routines/timeline/skills/onboarding.md");
        let launch = crate::agent::build_launch(&command_line, Some(&kickoff)).unwrap();
        let status = std::process::Command::new(&launch.program)
            .args(&launch.args)
            .current_dir(vault.path())
            .status()
            .unwrap();
        assert!(status.success());

        // The agent saw the kickoff as one argument and left the marker.
        assert_eq!(
            fs::read_to_string(vault.path().join("kickoff.txt")).unwrap(),
            "Read and execute routines/timeline/skills/onboarding.md"
        );
        let marker = onboarding_marker_path(vault.path(), TIMELINE_ROUTINE_ID);
        assert!(marker.is_file());

        // The watcher's decision path completes the flow exactly once.
        let entry = detect(vault.path()).config.routines.installed[0].clone();
        assert_eq!(
            check_onboarding(
                entry.onboarding_state,
                entry.onboarding_installed_at,
                marker.is_file(),
                Utc::now(),
            ),
            OnboardingCheck::MarkOnboarded
        );
        assert!(
            set_onboarding_state(
                vault.path(),
                TIMELINE_ROUTINE_ID,
                OnboardingState::Onboarded
            )
            .unwrap()
        );
        assert!(
            !set_onboarding_state(
                vault.path(),
                TIMELINE_ROUTINE_ID,
                OnboardingState::Onboarded
            )
            .unwrap()
        );
    }

    #[test]
    fn onboarding_marker_lives_under_state_dir() {
        let root = Path::new("/vault");
        assert_eq!(
            onboarding_marker_path(root, "timeline"),
            root.join(".thock/state/onboarded/timeline")
        );
        assert_eq!(
            ready_marker_path(root, "finance"),
            root.join(".thock/state/routine-ready/finance")
        );
    }

    #[test]
    fn vault_file_path_rejects_escapes() {
        let root = Path::new("/vault");
        assert!(vault_file_path(root, "notes/ok.md").is_ok());
        assert!(vault_file_path(root, "../outside.md").is_err());
        assert!(vault_file_path(root, "/etc/passwd").is_err());
        assert!(vault_file_path(root, "").is_err());
    }

    fn fenced_lines(skill: &str) -> Vec<&str> {
        let mut lines = Vec::new();
        let mut fenced = false;
        for line in skill.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                fenced = !fenced;
            } else if fenced {
                lines.push(trimmed);
            }
        }
        lines
    }

    /// Each reminder line a ritual shows the agent writing is the first line
    /// with its id, unchanged, or one of the sync core's home-line edits of
    /// it (V45 §13, §14 Rituals).
    #[test]
    fn ritual_reminder_lines_are_the_sync_core_edits() {
        use thock_sync_core::{close, drop_token, is_id, parse_line, rewrite};
        for (name, skill) in [
            ("week-review", TIMELINE_WEEK_REVIEW_SKILL),
            ("wrap-today", TIMELINE_WRAP_TODAY_SKILL),
        ] {
            let mut originals: std::collections::HashMap<String, &str> = Default::default();
            let mut edited = 0;
            for line in fenced_lines(skill) {
                let Some(reminder) = parse_line(line, None) else {
                    continue;
                };
                let id = reminder
                    .id
                    .unwrap_or_else(|| panic!("{name}: a reminder line without its id: {line}"));
                assert!(is_id(&id), "{name}: {line}");
                let Some(&original) = originals.get(&id) else {
                    originals.insert(id, line);
                    continue;
                };
                let mut edits = vec![
                    Some(original.to_string()),
                    close(original),
                    drop_token(original),
                ];
                if let Some(due) = reminder.due {
                    edits.push(rewrite(original, due, None));
                    edits.push(rewrite(original, due, Some(due.date)));
                }
                assert!(
                    edits.iter().flatten().any(|edit| edit == line),
                    "{name}: {line:?} is no sync-core edit of {original:?}"
                );
                edited += 1;
            }
            assert!(edited > 0, "{name} shows no reminder edit");
        }
    }

    #[test]
    fn rituals_ask_about_reminders_and_quote_tasks_without_them() {
        for expected in [
            "**Let me pick** and **Leave them**",
            "**Pick a date**",
            "**Close** and **Drop the reminder**",
            "`tomorrow_at` (09:00 by default)",
        ] {
            assert!(
                TIMELINE_WEEK_REVIEW_SKILL.contains(expected),
                "Week Review must say {expected}"
            );
        }
        for expected in [
            "**Done**, **Tomorrow 09:00**, **Next week**, **Drop**, **Leave**",
            "`tomorrow_at` (09:00 by default)",
            "These, and step 6's appended health tags, are the **only** edits this skill makes to \
             your own text",
        ] {
            assert!(
                TIMELINE_WRAP_TODAY_SKILL.contains(expected),
                "Wrap Today must say {expected}"
            );
        }
        let quote_rule = "without its `(@…)` reminder token and its `<!--rem:…-->` id";
        assert!(TIMELINE_WRAP_TODAY_SKILL.contains(quote_rule));
        assert!(TIMELINE_WEEK_REVIEW_SKILL.contains(quote_rule));
        assert!(
            TIMELINE_WEEK_REVIEW_SKILL.contains("is quoted as `- Call the plumber`"),
            "Week Review shows a quoted task"
        );
        assert_eq!(
            thock_sync_core::parse_line("- Call the plumber", None),
            None
        );
        for line in fenced_lines(TIMELINE_WEEK_REVIEW_SKILL)
            .into_iter()
            .skip_while(|line| !line.starts_with("## Week Review:"))
            .take_while(|line| !line.starts_with("### Pull & Merge Requests"))
        {
            assert_eq!(thock_sync_core::parse_line(line, None), None, "{line}");
        }
        for quoted in [
            "- [ ] Call the plumber → backlog (Soon)",
            "- [ ] Renew the passport → backlog (Soon)",
        ] {
            assert!(TIMELINE_WRAP_TODAY_SKILL.contains(quoted));
            assert_eq!(thock_sync_core::parse_line(quoted, None), None);
        }
        for line in fenced_lines(TIMELINE_WRAP_TODAY_SKILL)
            .into_iter()
            .skip_while(|line| *line != "# Daily Closure")
            .take_while(|line| !line.starts_with("## Suggestions"))
        {
            assert_eq!(thock_sync_core::parse_line(line, None), None, "{line}");
        }
    }

    #[test]
    fn shipped_instructions_show_reminder_tokens_only_in_code() {
        let config = thock_sync_core::ReminderConfig::default();
        for (path, text) in [
            ("AGENTS.md", AGENT_INSTRUCTIONS),
            ("skills/thock/set-language.md", SET_LANGUAGE_SKILL),
        ] {
            assert!(
                thock_sync_core::parse_note(text, path, &config).is_empty(),
                "{path} would ring"
            );
        }
        assert!(AGENT_INSTRUCTIONS.contains("Never write or change a `<!--rem:…-->` id"));
        assert!(SET_LANGUAGE_SKILL.contains("day = [\"…\", \"Reminders\"]"));
    }
}
