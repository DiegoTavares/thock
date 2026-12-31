# Thock — Product Vision (v0.1)

> **Working tagline:** _Your private second brain, powered by the LLM you already trust._
> _(alternatives to workshop below)_

**Status:** Discussion draft — for the founding design + engineering team.
**Author:** Diego · **Date:** 2026-07-20

**Decisions so far:**
- **Naming (2026-08-07):** the installable life-domain bundle is a **Routine** (formerly "Area" — always a placeholder). A Routine packages a *practiced rhythm* — rituals, their files, their views — and since V7 it is defined by a vault-visible `routines/<id>/routine.toml` the user or their agent can author. Specs V3–V6 keep "Area" as historical record; read *Routine* wherever they say *Area*. See `specs/v7-dynamic-routines.md`.
- **Fork strategy:** _fork required — scope now known._ A custom left-nav pane (Timeline) is a V1 must-have, and Zed's extension API **cannot render any custom panel/dock/UI** (confirmed against the extension API source, docs, and maintainer statements — see §7.1). Panels are core Rust/GPUI. So Thock is a **fork whose custom surface is a small set of new GPUI panels + an invisible-git service**, with the AI rituals riding the *existing* extension + MCP rails (those need no fork). "Prototype first" still holds — but the prototype is a minimal fork, not an extension.
- **v1 audience:** _technical-first_ — ship rough and powerful for engineers who already live in editors; onboarding polish comes later. (§10 Q4)
- **Repo layout:** _single repo — the fork is the product._ Development happens directly on the Zed fork (`github.com/DiegoTavares/thock`, cloned to `~/dev/thock`), **not** a submodule. All non-Zed content (this doc, design docs, Routine packages) lives isolated under `/thock/` so the fork's delta against upstream stays legible and is trivially extractable later (`git filter-repo`). `upstream` remote → `zed-industries/zed` for ongoing rebases. The personal vault (`~/dev/bread-paper`) stays **out** of this repo — private data, separate concern.

---

## 1. The one-sentence pitch

Thock is a desktop app — a private fork of the [Zed](https://zed.dev) editor — that turns a folder of plain Markdown files into a **guided, LLM-augmented second brain**. It ships with pre-built "Routines" (finance, weekly reviews, journaling, team notes) that each come with their own files, layout, and AI rituals, so a person gets the power of a hand-tuned Obsidian-plus-Claude-Code setup **without having to build it themselves.**

## 2. Why this, why now

Today the author runs a system that most people would love to have but almost nobody can assemble:

- A plain-text vault (Obsidian's format) edited in a fast, real code editor (Zed).
- A set of **LLM rituals** — "Friday finance," "week review," "daily closure," "journaling topic" — that read live data (Monarch, GitHub, GitLab), synthesize it, and **append** their findings to human-written notes.
- **Living source-of-truth files** (e.g. `finance_plan_2026.md`) the AI must read before it advises and must update when reality changes, so guidance never drifts.
- A **static HTML dashboard** the LLM feeds with structured data, which then computes its own warnings (time-sinks, lingering projects, carried-over goals).

The problem: this stack is held together by conventions in a `CLAUDE.md`, four slash-command files, two MCP servers, and a folder-naming discipline that only their author fully understands. It is powerful and completely non-transferable. Obsidian is open but generic; Zed is fast but is a code editor with no notion of "your life"; Claude Code is capable but unopinionated. **Nobody ships the opinion.**

Thock is that opinion, productized: the folder structure, the rituals, the layouts, and the AI guardrails become **first-class, visible, editable features** instead of tribal knowledge.

## 3. Who it's for

- **Primary (v1):** technically comfortable people who already keep notes in plain text and want AI woven into their life-admin — but don't want to hand-build the plumbing. "Power journalers," indie hackers, engineers, PKM enthusiasts.
- **Aspirational (later):** anyone who wants a private, local-first "life OS" and is willing to bring their own LLM key. Non-technical users reached through onboarding that hides the machinery.

**Non-goal:** competing with Obsidian as a general note-taking platform, or with Notion as a team wiki. Thock is opinionated and personal by design.

## 4. Principles (the soul of the product)

These are the invariants. Design and engineering decisions should be checkable against them.

1. **Your files, forever, in the open.** Everything is plain Markdown (or whatever format the user prefers) in a normal folder on disk. No proprietary database, no lock-in. If Thock vanished tomorrow, the vault still opens in any editor.
2. **Augmentation, not replacement.** The AI *appends* its synthesis alongside your raw words — it never silently rewrites what you wrote. Your capture and the machine's reflection coexist in the same file (`# LLM Review`, `# AI Week Review`, `# Friday Finance`).
3. **Bring your own brain, or borrow ours; never locked in.** _(Amended 2026-09-11; originally "Thock is not a subscription reseller of intelligence.")_ The free path is unchanged forever: the user chooses and pays for their own LLM (Claude, local model, etc.) via their own key or a console integration, first-class, no degradation. What changed: an optional **Thock Plus** subscription adds a hosted Thock Agent (and, over time, every feature that costs Thock money to serve, sync storage next) for people who will never install a CLI or manage an API key. Same vault, same skills, same files; cancel and the BYO path is exactly what it was. Your agent, or ours, never a lock-in. Spec: `specs/v25-thock-plus-hosted-agent.md`.
4. **Human-in-the-loop where it can't be undone.** _(Amended 2026-09-11; originally "for anything that matters", with confirmation gates planned on every agent write. Living with the rituals taught us per-change approval prompts are friction, not trust.)_ Inside the vault the agent acts freely: writes are scoped to the vault, the user's own words are never changed unless they ask (append, don't rewrite), and invisible versioning checkpoints every session, so any change is one restore away from undone. The human stays in the loop for what leaves the vault or can't be taken back: it will tell you exactly how much to pay down your line of credit; it will not (and cannot) move the money.
5. **Living plans over frozen advice.** Canonical files are the source of truth. The AI reads them before advising and edits them when reality shifts, so the plan never drifts from the person.
6. **Modular life.** Nobody wants every module. Routines are opt-in. A user can run only daily notes, or add finance, journaling, team notes — each independently.
7. **Invisible versioning.** Git runs underneath for full history and safety, but the user never types a git command or sees a git pane. Time-travel, not source control.
8. **Everything is editable.** Skills, layouts, prompts, and templates are files the user (and their LLM) can open and change. Power users can rewrite the rituals; the app just ships great defaults.

## 5. The product experience

Thock looks like a focused, three-pane writing environment. Zed's speed and editing quality are the foundation; the chrome around it is re-conceived for life-management rather than code.

### 5.1 Left rail A — **Timeline** (the "now" navigator)
A small, always-present list of the files you almost always want: **Today**, **Yesterday**, **This Week**, **Last Week**. One click (or keystroke) opens the right note. It resolves the app's naming conventions for the user (daily = `YYYY-MM-DD.md`, weekly = ISO week `YYYY-Www.md`, e.g. `2026-W30.md`) so they never think about filenames. Today's note exists before anyone asks for it: Thock creates it from the daily template when the vault opens and when the day rolls over, and tidies away a past day left exactly as the template (V51) — replacing the current "open Obsidian just to trigger a plugin" workaround. _(Since V7 these rows are the Timeline Routine's own templated quick links — the panel is purely sections-per-Routine — while note creation and the `thock: open …` actions stay core.)_

### 5.2 Left rail B — **Routines** (the modular navigator)
A switchable list of the life-domains the user has enabled: _Daily & Weekly_, _Finance_, _Journaling_, _Team_, etc. Each Routine is a bundle of folders, templates, quick links, a right-pane context view, and skills — defined by a vault-visible `routines/<id>/routine.toml` (V7), so the app-shipped catalog is just one way a Routine gets there: the user's own agent can author one directly in the vault. Users add or remove Routines from a gallery. Beneath the Routines view, the full file tree remains available for people who want to roam freely.

### 5.3 Right rail — **Context** (page-aware companion)
The right pane changes with the open document:

- On a **daily note** → a time-block view of the day (a day-planner rail).
- On a **weekly note** → the week's calendar with meetings and important markers.
- On a **finance** file → the current dashboard: accounts, budgets, the computed sweep and LoC residual.
- On any file → the relevant **skills** for that context, one click away.

This is where Thock stops feeling like a text editor and starts feeling like an instrument tuned to the thing you're doing.

### 5.4 **Skills view** — the rituals, made visible and editable
Every Routine exposes its skills as first-class, inspectable objects, not hidden slash-commands. Example skills, drawn directly from the author's working setup:

| Skill | What it does |
|---|---|
| **Friday Finance** | Pulls live Monarch data, computes the credit-card sweep and line-of-credit residual, presents an ordered action list, waits for the user to actually move the money, then logs what happened into the day's note. |
| **Week Review** | Reads the week's daily notes, aggregates GitHub PRs + GitLab MRs, groups work by project, picks highlights, appends an AI review to the weekly file **and** feeds the dashboard. |
| **Daily Closure** | Reads checked/unchecked tasks, pulls the day's commits, scans recent days for multi-day context, and appends a review with suggestions. |
| **Journaling Topic** | Analyzes weeks of notes to detect avoidance/momentum and surfaces a neglected topic to write about. Read-only — the human owns the reflection. |

Each skill is openable, has a plain-language description, a prompt/logic body the user or their LLM can edit, and clear declarations of **what it reads** (data sources) and **what it writes** (which files, append vs. edit). Trust comes from that transparency.

### 5.5 **Onboarding** — teaching what's possible
A first-run flow that (a) points Thock at a new or existing folder, (b) connects an LLM, (c) lets the user pick their starting Routines from a gallery, and (d) walks them through their first ritual (e.g. create today's note, run a daily closure). The goal is that within ten minutes a new user has done one real, valuable thing — not stared at a blank editor.

### 5.6 **Backlog** — the holding pen
_(added 2026-07-24 — not part of the original plan)_ A bottom-dock checklist over a plain `backlog.md` with three sections: **Soon**, **Someday**, and a dated **Completed** history. The daily/weekly wrap rituals offer to move unfinished tasks there (always confirming — all, none, or some), so lingering work stops dying in yesterday's note. Checking an item off in the panel records it as done in today's note and files it under Completed with the date. Spec: `specs/v6-backlog.md`.

### 5.7 **Inbox** — the front door
_(added 2026-08-23)_ Everything Thock knows arrives through a keyboard at a desk; away from it, a thought
either survives until you sit down or it doesn't. The **Inbox** Routine gives the vault a front door: an
`inbox/` folder anything can write a note into — a link shared into Google Tasks from a phone, an email
labeled `thock/inbox`, a drag from Finder, a file written by hand — and a **Triage Inbox** ritual that
proposes a destination for each item (a Soon or Someday task, an append to today's note, a note filed into
a folder, or "leave it") and files only what the user confirms, logging every move to an append-only triage
log. Capture is dumb, instant and thumb-sized; triage is deliberate, assisted, and at the desk — nothing
decides anything on the phone. A watched drop directory outside the vault (iCloud Drive / Syncthing) is the
deferred third transport. Spec: `specs/v13-inbox-routine.md`. _(2026-10-10)_ The ritual is the slow path;
the **Inbox view** (`specs/v41-inbox-desk-view.md`) is the fast one: the queue in the centre pane with the
item open beside it, one key per decision, and for Plus vaults a suggested destination that `space` takes.

## 6. Relationship to Zed — kept / removed / added

**Kept**
- The editor core: speed, multi-format editing, full file-tree access, Markdown as the default.
- Zed's AI integration path that talks to external models via console/agent, so users bring their own LLM.

**Removed / disabled (initially)**
- The subscription-gated AI/billing model: Thock users bring their own key. _(2026-09-11: partially walked back on Thock's own terms, the optional Thock Plus hosted agent of §4.3, while BYO stays the free default.)_
- The Git pane and manual git surface — versioning becomes invisible (see §7).
- Editor chrome and affordances that assume "you are writing software," where they conflict with the life-OS framing.

**Added**
- The **Routines** left rail (V7: one section per enabled Routine — quick links like Today / Yesterday / This Week / Last Week, then skills) + gallery / enable-disable.
- The page-aware **Context** right rail (time blocks, week calendar, finance dashboard).
- The **Skills view** (inspect + edit rituals; declared read/write scopes).
- The **Backlog** bottom panel — Soon / Someday / Completed over `backlog.md`, fed by the wrap rituals.
- **Onboarding** flow.
- **Invisible git** automation.
- A **Routine package format** — the `routine.toml` bundle (folders + templates + quick links + skills + docs) that makes a domain installable, whether shipped in the catalog or authored in the vault by the user's agent.

## 7. Technical shape (for the engineers)

_High-level and provisional — meant to frame feasibility, not prescribe implementation._

### 7.1 Settled constraint: the panes require a fork (Zed extensions can't render UI)

Confirmed 2026-07-20 against primary sources (Zed's `crates/extension_api` trait, `docs/src/extensions`, and maintainer statements): **the Zed extension API is entirely non-visual.** Extensions can contribute language servers, themes, slash commands, and MCP/context servers — but there is **no** method to render a custom panel, dock, view, or webview, in stable or nightly. All panels (project tree, outline, terminal, agent, git) are compiled Rust/GPUI inside the core, registered via a `Panel` trait not exposed to extensions; WASM extensions are sandboxed with no handle to the window.

Consequence for Thock — a clean split:

- **Requires touching core (fork):** the Timeline/Routines pane, the page-aware Context pane — each is a new GPUI `Panel` registered in the workspace dock. Plus the invisible-git background service.
- **Does _not_ require a fork:** the AI rituals. Daily Closure, Week Review, Friday Finance, and the Monarch/GitHub/GitLab connectors fit the existing **extension + MCP** model and can load into our fork as ordinary Zed extensions.

Design implication: keep the fork's custom surface **small and panel-shaped**, and push as much logic as possible into extensions/MCP so we stay mergeable with upstream. The relevant upstream hope — RFC #53403 "Visual Extension API" (Apr 2026) — is maintainer-gated and explicitly deprioritized, so it must not be counted on.

_Source pointers:_ `zed-industries/zed` `crates/extension_api/src/extension_api.rs`; `docs/src/extensions/developing-extensions.md`; Discussion #53403; Issues #17325, #18877, #21208.

### 7.2 Building blocks

- **Base:** private fork of Zed (Rust + GPUI). We inherit a fast, native, cross-platform editor. Risk: staying mergeable with upstream vs. diverging — mitigated by §7.1's small-fork/large-extension split.
- **Vault = folder on disk.** No new storage engine. Conventions (naming, PARA-style folders) are encoded in the app so the user doesn't maintain them by hand.
- **Routines as packages.** A Routine is a declarative bundle: folder scaffolding + templates + quick links + a set of skills + docs, defined by a vault-visible `routines/<id>/routine.toml` (V7). Installing (or activating a vault-authored) Routine writes its scaffolding into the vault, records hash-lockfile provenance, and registers its links/skills. This is the key extensibility primitive — and since V7 the user's own agent can author new Routines directly in the vault, no rebuild required.
- **Skills = portable, declarable rituals.** Today they're Claude Code slash-commands with implicit behavior. In Thock a skill declares its **inputs** (files, MCP data sources), its **actions**, and its **outputs** (which files, append vs. edit) so the UI can show scope and the app can sandbox writes. The runtime executes them through the user's chosen LLM.
- **Data connectors via MCP.** Monarch, GitHub/GitLab, calendar, etc. arrive as MCP servers (the author already runs Obsidian + Monarch MCP). Thock should make connecting an MCP source a first-class, guided step rather than hand-edited JSON.
- **Invisible versioning.** A background service commits meaningful checkpoints (autosave/idle/pre-AI-write) to a hidden git repo, exposes a human "history / restore this version" UI, and surfaces conflict recovery — all without the word "git" ever appearing.
- **Dashboards as an output type.** The `structured data (data.js) → static HTML that computes its own analytics` pattern is a repeatable Routine capability: skills emit machine-readable feeds; a bundled viewer derives insight. Worth generalizing into the Routine format.

## 8. Why it's valuable

- **It sells an opinion, not a blank canvas.** The hard part of PKM isn't the tool — it's designing the system. Thock ships proven systems. That's the differentiated value Obsidian/Notion/Zed structurally can't offer.
- **Local-first + BYO-LLM is a real position.** Privacy-conscious, lock-in-averse users are underserved by cloud note apps. "Your files, your model, your machine" is a clear, honest promise.
- **The rituals compound.** Value grows the longer you use it — weeks of notes make the week-review and journaling skills smarter. That's retention that doesn't depend on a walled garden.
- **A genuine wedge exists:** people already cobbling Obsidian + Claude Code together (a visibly growing crowd) are proof the demand is real and currently unmet by a polished product.

## 9. Feasibility — the honest read

**Encouraging**
- The concept is already **de-risked by a working prototype**: the author's own vault _is_ Thock minus the packaged UX. We're productizing a proven workflow, not inventing an unproven one.
- Zed gives us a world-class editor for free. The genuinely new surface area is chrome + orchestration, not a text engine.
- Markdown-on-disk means low storage/architecture risk and instant interop.

**Hard parts to respect**
- **Forking Zed is a serious commitment.** Rust + GPUI is a real codebase; keeping a private fork current with upstream is ongoing tax. We should decide early: deep fork vs. thin layer (extension/overlay) vs. building panes as Zed extensions where possible. This is the single biggest architectural fork-in-the-road.
- **Invisible git is deceptively subtle.** Autosave churn, merge conflicts, large binaries (the vault already holds multi-MB images), and "restore" UX are all edge-case minefields. Getting "never lose data, never show git" right is a project of its own.
- **Skills need a real trust + safety model.** The moment an AI can write to a user's files and read financial data, the guardrails stop being nice-to-haves. _(Revised 2026-09-11: the model is **scope + undo**, not gates: writes confined to the vault (OS-enforced on the hosted agent), append-don't-rewrite, a checkpoint before every session so anything is restorable. Per-change confirmation prompts were the original plan and were dropped after real use showed them to be friction.)_
- **BYO-LLM UX is fiddly.** Keys, model choice, local vs. cloud, cost visibility, and graceful failure need thought so non-experts aren't stranded.
- **Onboarding a non-technical user into a fork of a code editor** is a real design challenge — the gap between "engineer's dream" and "my mom could use it" is wide, and v1 should pick a lane honestly.

**Provisional recommendation:** Build the **thinnest thing that proves the core loop** first — Timeline rail + one Routine (Daily/Weekly) + one working skill (Daily Closure) + invisible git — on top of Zed, before committing to the full Routines/Skills package framework. Treat it as a personal tool that earns its way to being a product.

## 10. Open questions for the team

1. **Fork depth:** deep Zed fork, thin overlay, or extension-based? What keeps us mergeable with upstream long enough to matter?
2. **Routine package format:** what's the minimum declarative spec for a bundle (folders + views + skills + connectors)? _(Largely answered by V3/V7: `routine.toml` schema 2; connectors and view specs still open.)_
3. **Skill contract:** how do we declare/enforce a skill's read/write scope so users can trust it and the app can sandbox it?
4. **Audience for v1:** technical-first (ship rough, powerful) or approachable-first (invest in onboarding early)? These pull the design in different directions.
5. **Invisible git:** what exactly triggers a checkpoint, and what does "restore" look like to someone who's never heard of a commit?
6. **Distribution & model:** open-source core? paid Routines? one-time vs. subscription (for the app; intelligence optional, never required)? _(Partially answered 2026-09-11: a **Thock Plus** subscription gates the features that cost money to serve: hosted agent first, sync storage later; BYO intelligence stays free. Spec `specs/v25-thock-plus-hosted-agent.md`.)_
7. **The name & tagline:** does "Thock" land, and how do we say the value in one line? (see below)

## 11. Tagline candidates (to workshop)

- _Your private second brain, powered by the LLM you already trust._
- _The opinionated second brain. Your files, your model, your machine._
- _Plain text in. Clarity out. Your life, with an AI that actually knows it._
- _A second brain that ships with a system — not a blank page._
- _Local-first life OS. Bring your own brain._

## 12. Feature roadmap (living)

> This section is the running build log. It is **updated over the course of the project** as features move `planned → in progress → shipped`. Status reflects code on the `main` fork, not intent.

### Milestone 0 — Fork foundation
- [x] **Fork Zed, isolate Thock delta** — `/thock/` docs + `crates/thock/`, `upstream` remote for rebases. _(shipped)_
- [x] **Vault model** — folder + `.thock` marker + config, naming conventions encoded. _(shipped)_
- [x] **Timeline panel** — Today / Yesterday / This Week / Last Week GPUI dock panel. _(shipped)_
- [x] **Daily & weekly note creation** — resolve `YYYY-MM-DD.md` / ISO week `YYYY-Www.md`, create-if-missing. _(shipped)_
- [x] **Invisible git, checkpoint service:** background snapshots to the hidden `.thock/history` git-dir (`crates/thock/src/history.rs`). _(shipped)_

### Milestone 1 — The core loop (thinnest thing that proves it)
- [x] **Daily & Weekly Routine** — first packaged Routine, shipped as the installable **Timeline** bundle (scaffolded folders + weekly dashboard + Week Review skill; the daily note's page-aware context view shipped later as the Milestone 3 Day Planner rail). _(shipped)_
- [x] **Daily Closure skill** — shipped as the Timeline Routine's **Wrap Today / Wrap Yesterday** skills: read the day's tasks, pull its commits (`gh` / `glab` / local git), scan the prior few daily notes for multi-day context, and append a `# Daily Closure` review to the day's note — append-only, never rewriting what the user wrote. _(shipped)_
- [ ] **Invisible git — restore UI** — human "history / restore this version" surface; no git vocabulary. _(planned)_
- [x] **Checkpoint triggers:** on open, idle, heartbeat, before every agent session (both the BYO and the hosted panel call it), and on close. _(shipped)_
- [x] **BYO-LLM connection** — ride Zed's existing agent/console rails; user brings their own key.
- [x] **Backlog pane & capture** — `backlog.md` (Soon / Someday / dated Completed) + a bottom-dock editable checklist panel: inline task editing, Soon ↔ Someday moves, reveal-in-file; mark-done appends to today's note (create-if-missing) then files the task under Completed with the date. The Timeline Routine's wrap skills (v2) offer unfinished tasks for the backlog — all / none / some, user-confirmed, deduplicated. Fully keyboard-operable: arrows and vim motions across the three columns, with `i` / `o` / `space` / `<` `>` / `y y` / `g space` for edit, add, complete, move, copy and reveal (spec §6.6, added 2026-08-17). V17 added optional **categories**: a `###` heading inside Soon or Someday becomes a named, collapsible group in that column, tasks written above the first one stay loose at the top, adds land in the group they were started from, a Soon ↔ Someday move carries its category (creating the heading when the destination lacks it), and the closed set is remembered across restarts (spec `specs/v17-backlog-categories.md`, added 2026-09-02). Added 2026-07-24, spec `specs/v6-backlog.md`. _(shipped)_

- [x] **Concealed markup in the Markdown editor** — a vault note reads like preview without leaving the editor: while the cursor is elsewhere, heading markers, link syntax and HTML comments fold away invisibly, headings take three stable theme colours, `[[wikilink]]` and `[text](url)` labels are coloured (internal vs external visibly distinct), a `- [ ]` draws as a real checkbox, and a `___` line as a rule. The cursor's line always shows its exact source, the buffer is never touched (display-only by construction), and Markdown outside a vault is unaffected. Toggle per editor with **thock: toggle markdown source** (`cmd-alt-m`), default per vault via `[markdown] conceal`, and `g d` / go-to-definition on a `[[wikilink]]` opens the linked note. V24 added the inline markup a note is actually made of, on the same machinery: `**bold**` and `*italic*` fold their delimiters and take weight and slant with no colour of their own (so emphasis over a link keeps the link's colour), `` `code` `` loses its backticks for the theme's code colour, a list bullet draws as a `•` beside its checkbox, and a `>` line recedes into muted text, while `snake_case`, `a_b_c` in a URL, `2*3*4` and a `*` that opens a list item all stay literal (spec `specs/v24-inline-markdown-conceal.md`, added 2026-09-07). Spec `specs/v10-markdown-conceal.md`. _(shipped)_

### Milestone 2 — Routines & Skills framework
- [x] **Routine package format** — declarative bundle (folder/file scaffold + skills + surfaces + doc), materialized create-if-missing and recorded in a per-vault registry. Shipped in V3 as a compiled-in `manifest.toml`; V7 inverted the source of truth to a vault-visible `routines/<id>/routine.toml` (schema 2: quick links with date templates and open kinds, icon, `agent_doc`) with hash-lockfile provenance and a `[[routines.installed]]` registry. _(shipped)_
- [x] **Dynamic Routines** — `routine.toml` files appearing in the vault are discovered without a restart, validated with visible errors, and offered for explicit activation; removal deletes only declared files left unmodified since activation. Any Routine link or skill is keybindable via the generic `thock::OpenLink` / `thock::RunSkill` actions. Spec `specs/v7-dynamic-routines.md`. _(shipped)_
- [x] **Agentic Routine authoring** — the core **New Routine** ritual: the user's agent interviews them, writes the `routine.toml` + docs + skills into the vault (`routines/ROUTINES.md` is the self-describing format reference), and a ready marker earns an activation toast. _(shipped)_
- [x] **Routines left rail + gallery** — V7: the panel is purely sections-per-Routine, with **Add Routine** listing the catalog and the "In this vault" discoveries, and remove-with-confirmation that preserves user-modified files. V11 rebuilt the section around *places and verbs*: two captions (**Notes**, **Rituals**) replace the old "Skills" folder row, `[[skill]] kind = "setup"` puts one-time steps behind a collapsed **Setup** row instead of among the daily verbs, `[[link]] group = "…"` demotes rarely-opened destinations into a collapsed row of their own, bound links and rituals render their chord on the row, and removal moved off the header onto hover. A ritual now runs on `enter`/click, with `alt-enter` (`g space`) to read its instructions; `left`/`right` (`h`/`l`) close and open groups. Spec `specs/v11-routines-rail.md`. A standalone gallery UI is still to come. _(shipped)_
- [x] **Skills view** — a Routine's skills are inspectable, openable Markdown files with a plain-language summary; read/write scopes are declared in the manifest. Surfacing those scopes in the UI is still pending. _(shipped)_
- [ ] **Skill contract & write sandbox:** scopes are _declared_ in the manifest but not yet enforced. Per-write previews were dropped with V25 decision 16, so enforcement means the OS sandbox on the hosted path (V25 Stage 2). _(planned)_

### Milestone 3 — Context rail & connectors
- [x] **Page-aware Context right rail — day planner** — first page-aware panel (spec `specs/v4-day-planner-panel.md`): a right-dock Day Planner that follows the active editor item and renders a daily note's checklist as a time-block day grid — timed tasks as duration-scaled blocks in Google-Calendar-style overlap columns, time-less tasks as unscheduled chips, done tasks struck through. Read-only with reveal-on-click into the editor, live re-parse on edit, and a `[day_planner]` config section. Week-calendar and finance-dashboard context views still pending. _(shipped)_
- [x] **Calendar sync into the daily note** — a background service mirrors the day's Google Calendar events into a `## Calendar` subsection of the daily note's `# Day planner`, as ordinary checklist lines the existing panel already renders. OAuth loopback + keychain, day-window polling with conditional requests, and a reconciler that corrects times but never touches a line the user edited and never deletes one. Read-only toward Google; ships inside the Timeline Routine as the Connect Calendar skill, with a status row in the Day Planner panel. Spec `specs/v8-calendar-sync.md`. _(shipped)_
- [x] **Gmail capture into the Backlog** — label an email `backlog` in Gmail (name configurable) and within a poll it becomes an unchecked task under the Backlog's Someday section: title-mode tasks link back to the thread in Gmail, full-mode tasks archive the email's text under `archives/emails/` and carry an inert `[[wikilink]]` to it. One task per thread, read-only toward Google, dedup via `.thock/state/gmail/` with the vault's `<!--gmail:…-->` markers as the rebuildable record. The OAuth flow is unified with calendar sync into a single **Connect Google Workspace** action (one consent, both read-only scopes, one keychain entry), and the Backlog panel gains a capture status row. Spec `specs/v9-gmail-backlog-capture.md`. _(shipped; capture pipeline superseded by V15's unified label → folder sync — title mode and the flat-label fallback retired)_
- [x] **A template you can edit without breaking sync** — the planner heading stopped being an exact string match. Headings resolve on a normalized key (links reduced to their label, everything that isn't a letter or digit folded to a space), so `## 📅 Day planner`, `## Day planner:`, `## **Day planner**` and `## Day-planner` all find the section, in any language; extra *words* still don't, because the reconciler writes where it resolves. `[day_planner] heading` now also takes a list — new name first, the old one kept as an alias — which is how a rename or a Set Language translation keeps yesterday's notes parsing. The same matcher backs the Backlog's configured headings. And the silent failure is gone: a hold carries a structured reason, so the Day Planner's status row names the heading it wanted and offers **Add heading** (writes it into today's note at the note's own level) and **Use another…** (points the config at a heading the note already has, through `toml_edit`, so the user's comments survive); a level-6 planner heading, which can never hold a Calendar child, now says so instead of doing nothing. Spec `specs/v26-planner-heading-resolution.md`. _(shipped)_
- [x] **Sectioned Day Planner** — tasks carry the subsection they came from, and each subsection under `# Day planner` renders in its own theme-derived colour, hashed from the section name so it's stable across re-parse and restart (pinnable via `[day_planner.sections]`). Prerequisite for calendar sync. Spec `specs/v8-calendar-sync.md` §11. _(shipped)_
- [x] **Inbox Routine — capture from anywhere, triage at the desk** — a default-installed Routine with an `inbox/` landing zone (a file in it *is* an untriaged item), a **Triage Inbox** ritual that proposes a destination per item and files only what the user confirms — appending tasks or note lines, moving kept notes, deleting what it filed (invisible history plus the append-only `archives/inbox/triage-log.md` make that recoverable and legible) — and an editable `triage-policy.md` written by a six-question **Set Up Inbox** interview. Two read-only mobile transports ride V9's machinery behind an `InboxSource` trait: a Google Tasks list (the account's default, so a phone share sheet just works) and a `thock/inbox` Gmail label, polled by one `InboxService` with dedup in `.thock/state/inbox/` and a queue-depth status row in the Backlog panel. Gmail's labels moved to nested `thock/backlog` / `thock/inbox` (old flat `backlog` honored with a visible rename hint), the unified consent gained `tasks.readonly`, and the Google account consolidated into `.thock/google.toml`. The watched drop directory *outside* the vault (iCloud Drive / Syncthing) is deferred. Spec `specs/v13-inbox-routine.md`. _(shipped; the Gmail transport moved into V15's unified sync — `InboxService` now carries Google Tasks and the landing-zone queue)_
- [x] **Unified Gmail sync — labels route, folders mean** — one pipeline replaces the two parallel Gmail stacks: `.thock/gmail.toml` holds an ordered `[[sync]]` map of Gmail label → vault folder (defaults `thock/backlog` → `archives/emails`, `thock/inbox` → `inbox`; a new pair is a two-line config edit, zero code), the sync service's whole job is landing one V13-format note per thread in the mapped folder, and behavior attaches to the *folder*: notes landing in `archives/emails` get their `- [ ] Title [[stem]]` Someday line appended by a backlog-owned integration hook. One claim pass makes the both-labels fast lane structural, one digest space spans every mapping (V9's old digests honored read-only so nothing is ever captured twice), and title-mode import, its picker, and the flat-label fallback are retired. Spec `specs/v15-unified-gmail-sync.md`. _(shipped)_
- [x] **Email view — reading synced mail as a conversation** — a gmail note (`source: gmail` frontmatter, no new extension) renders as an email in place: machinery frontmatter folded into an envelope (From + Open in Gmail), `## Sender — date` rows drawn as a conversation spine with an own-reply tint, reply bodies and quoted history collapsible via real Zed creases (older replies and quotes collapsed by default), `] m` / `[ m` motions between messages. Display-only on the V10 conceal machinery — bytes on disk never change. Spec `specs/v16-email-view.md`. _(planned)_
- [x] **Week Review skill** — ships with the Timeline Routine: aggregate daily/weekly notes + GitHub PRs (`gh`) / GitLab MRs (`glab`), append an AI review to the weekly note, and feed the dashboard. Rides the `gh`/`glab` CLIs; guided MCP connectors still pending. _(shipped)_
- [x] **Lifestyle Routine — money in the service of a life you named** — the routine that replaces the planned Friday Finance skill with something wider: an editable **Coach** persona (Cal Newport's lifestyle-centric planning, Morgan Housel's psychology of money) that every skill adopts; a ten-question setup interview writing `lifestyle/vision.md`, then — only once real numbers have landed — `lifestyle/plan.md` (cost of the vision → gap → dated targets → weekly mechanics, every number citing the sentence it came from); one source-agnostic data contract over an MCP server, a folder of statements, or plain conversation, normalizing into `lifestyle/site/data.js` as the single numeric record; and a **Money Ritual** that proposes the period's moves from `accounts.md` rules, checks plan drift, ties the week back to the vision, and logs only what the user confirms they did. Read-only toward every source — Thock never moves money. Ships in the Add Routine catalog (not default-installed) with a burn-vs-income Money Dashboard; all prose and HTML in the vault, the only Rust a catalog registration. Spec `specs/v14-lifestyle-routine.md`. _(shipped)_
- [ ] **Journaling Topic skill** — detect avoidance/momentum, surface a neglected topic. Read-only. _(planned)_
- [x] **Dashboard output type** — `data.js → static HTML that computes its own analytics`, shipped as the Timeline Routine's Weekly Dashboard and generalized into the Routine format as an openable browser link, shown in Thock's web pane on macOS since V61. _(shipped)_

### Milestone 4 — Onboarding & de-Zed-ification
- [x] **First-run onboarding** — a fresh vault opens on a *rendered* welcome note; a vault-local
  **Introductory Guide** (`guide/index.html`, the dashboard-output pattern) tells the philosophy in plain
  language; a **Getting started** checklist pinned atop the Routines rail walks read-the-introduction →
  customize (`guide/customize.md` with the live theme selector popped on top — dark is only the default —
  then text size, "⌘⇧P does anything", the panel toggles, and how to rebind, agent included) →
  connect-your-agent → take-the-tour, each step checking off on real evidence and the
  section retiring itself when done (fresh vaults only, state in `.thock/state/getting-started/`); and the **Welcome Tour**
  core ritual has the user's own agent create the first note, demonstrate the append contract, and finish
  with a first Wrap Today. The vault also became agent-agnostic: canonical `AGENTS.md` with
  `CLAUDE.md`/`GEMINI.md` symlinks, slash-command bridges generated for Gemini CLI alongside Claude Code,
  a Gemini fast-tier mapping, and de-Clauded skill copy — a Gemini user gets the full experience. The
  folder picker and a pick-your-Routines step stay deferred. Spec `specs/v18-first-run-onboarding.md`. _(shipped)_
- [x] **Remove code-editor chrome** — the inherited Zed surface is off by default: no sign-in/user menu, no git/collab/debugger/diagnostics/LSP buttons, no tasks, Jupyter or gutter runnables, telemetry and auto-update off, no unconditional phone-home (extension update ping guarded, prettier-for-Markdown off so opening a note downloads nothing). Language servers are opt-in per language (TOML via auto-installed extension, JSON/JSONC/YAML kept for settings editing); the command palette hides the debugger/task/repl/collab/account namespaces; menus list the Thock panels and drop the Run menu and Zed marketing links. All setting-level flips and hides, never code removal, so rebases stay cheap. Spec `specs/v12-de-zed-ification.md`. _(shipped)_
- [x] **Your vault, in your language** — the vault and the agent speak the user's language while the app's
  chrome stays English (stated plainly, not hidden). A **Set Language** ritual (`skills/thock/set-language.md`,
  `thock: set language` in the palette, and the Welcome Tour's new opening question) records the language as a
  binding `## Language` section in `AGENTS.md`, writes `[language]` plus the parsing config, and translates the
  templates, welcome note, customize page, and Routine docs in confirmed batches — shipped skills only as an
  opt-in extra with a stops-receiving-updates warning, existing notes never. Underneath it `[backlog] headings`
  became configurable like `[day_planner] heading`: `SectionKind` split `id()` (stable keys for persisted
  state and element ids) from `heading()` (the configured text), matching falls back to the English defaults so
  half-migrated vaults still parse, and the Backlog panel's columns render the configured headings. The daily
  template retitles to a wordless `YYYY-MM-DD` date; localized month names, chrome i18n, and divergence
  tracking for translated skills stay deferred. Spec `specs/v19-vault-language.md`. _(shipped)_
- [x] **Updates that arrive on their own** — shipped builds replace themselves, so a fix is a tag rather
  than an email with a link. Zed's updater is re-enabled (V12 had disabled it three separate ways) and
  pointed at `updates.thethock.com`: a ~100-line dependency-free Go service on Cloud Run that answers the
  updater's one question — newest build for this OS and arch — from a manifest in GCS, because the client
  sends platform as a query string and a static object cannot vary on it. The bucket holds exactly one
  mutable object: artifacts and their manifests are written once under `dist/<tag>/` with year-long
  immutable cache headers, and pushing a `v*` tag uploads them, archives the manifest beside them, and
  flips `channels/stable.json` last — so a run that dies halfway ships nothing. Rollback is a separate
  dispatch that copies an archived manifest back onto a channel, byte-for-byte, rebuilding nothing. CI
  authenticates by Workload Identity Federation, so no long-lived cloud credential exists in GitHub;
  the publishing identity can write to that one bucket and nothing else. Client-side the service aliases
  the updater's built-in `asset=zed` rather than patching it, and two hardcoded Zed names in the macOS
  and Linux install paths — which broke updates only *after* a full download — are fixed. Spec
  `specs/v20-auto-update.md`. _(shipped; infrastructure live, both workflows rehearsed end to end, and the
  macOS build Developer ID signed and notarized — so a compromised bucket is not on its own enough to
  replace a tester's app. Existing installs predate the updater and need one last manual install.)_
- [x] **The website, and a door with a code on it** — `thethock.com` is live from the same GCP project as the
  release index: a static file server on Cloud Run built from `thock/site`, `www` redirecting to the apex. The
  landing page keeps its waitlist; `/download` is the only place install links appear, and it shows them to a
  visitor holding an **invite code** — the release-manifest URL sits in `gate.json` sealed under the code
  (PBKDF2 → AES-GCM) and the browser decrypts it, so approval is a human replying to a signup with the code.
  Signups go to the site's own `/waitlist` route, one Firestore document per address, and a Cloud Logging
  alert emails each new one — no third-party form service. Unlocked, the page reads `channels/stable.json` and renders version, per-platform
  downloads, and checksums, so a release is still just a tag. Spec `specs/v21-site-hosting-and-download-gate.md`. _(shipped)_
- [x] **Inviting templates and an example first day** — the first non-developer trial found three bare
  headings taught nothing. The daily and weekly templates now carry a `___` rule between sections and one
  italic prompt under each heading, and a fresh vault's first launch writes today's note from a shipped
  example (`crates/thock/assets/example-day.md`): journal prose, timed and untimed checkboxes the Day
  Planner draws, a quote, a wikilink, emojis, and a closing "how this page works" section. Its opening
  callout says it is an example and that `templates/daily.md` is meant to be customized. Startup opens it
  as the active tab with the rendered welcome note behind it; the Welcome Tour asks the user to replace the
  example's planner lines rather than creating the note, and Set Language translates the example only while
  it is still untouched. Existing vaults and **Create vault here** are unaffected. Spec
  `specs/v22-inviting-templates-and-example-day.md`. _(shipped)_
- [x] **Personalized rituals and a dashboard that fits** (the second non-developer trial found the
  rituals still belonged to an engineer: **Wrap Today** went looking for commits and offered to
  authenticate against GitHub and GitLab, **Week Review** counted pull requests, and the weekly
  dashboard spent three stat tiles, a timeline bar, and a full-width panel on merge requests that
  would never exist). A new core ritual, **Set Profile** (`thock: set profile`), interviews the user
  about what their weeks are actually made of and writes `profile.md` at the vault root: who they
  are, the areas they track, the tone to use, and a checklist of the outside sources any ritual may
  look at. The Welcome Tour runs it where it already asked "what brought you here?" and discarded the
  answer; the Timeline setup runs it first when the file is missing. The wrap and review rituals
  treat that checklist as their whole permission list (an unchecked box means *don't look and don't
  ask*, in silence), and omit the `## Commits` and `### Pull & Merge Requests` headings when there is
  nothing to put under them. The dashboard reads `window.PROFILE` in `data.js`: a vault that doesn't
  track code loses the pull-request panel, its tiles, and its bar, and gains carried-over goals and
  personal items, with each area holding one colour across weeks. A vault with no `profile.md`
  behaves exactly as before, and the `"auto"` default decides from the feed. Spec
  `specs/v23-personalized-rituals.md`. _(shipped)_
- [x] **The app itself, changed by asking** — a core **Customize App** ritual
  (`skills/thock/customize-app.md`, `thock: customize app`) that carries everything an agent needs to
  edit `~/.config/thock/settings.json` and `~/.config/thock/keymap.json` in one pass instead of
  reverse-engineering the environment: the four config files and which one owns what (with
  `.thock/config.toml` explicitly handed back to the rituals that own it), the JSONC merge rules, the
  settings people actually ask for with exact keys and value shapes, the bundled theme names, the full
  keystroke and context-predicate syntax, Thock's own actions with the contexts they live in, and the
  precedence rule that decides whether a rebind wins. It names the fork's own traps too — Thock's
  defaults that differ from stock Zed, and the hidden `dev` namespace that makes Zed's usual
  "open the key context view" advice a dead end. `AGENTS.md` points every agent at it the moment a
  user asks for a bigger font or a new shortcut. _(shipped)_
- [ ] **An identity of its own** — Thock stops telling the operating system it is Zed. The bundle id,
  Wayland/X11 app id and Linux `.desktop` name become `com.thethock.Thock` (with `-Dev`, `-Preview`,
  `-Nightly`), and the OS-registered URL scheme becomes `thock://`, so Thock and Zed installed side by side
  no longer fight over Launch Services, "Open With", notification and privacy settings, keychain access,
  dock pairing, or `zed://` links. Incoming `thock://` links are rewritten to `zed://` where they enter the
  app, so every existing handler answers to both and upstream's internal `zed://` strings stay put; a test
  keeps `ReleaseChannel::app_id` and the bundle metadata from drifting apart again. Existing installs keep
  their vault and settings but see one keychain prompt and reset macOS per-app permissions, so it ships as
  a deliberate release. The app also got its own icon (the phone's amber mark, in the macOS and Linux
  shapes) in place of Zed's, the macOS permission prompts, document type and Linux desktop entry stopped
  saying Zed, and the About window and the in-app licences file now carry the GPL notice and the
  not-affiliated-with-Zed line. Spec `specs/v35-app-identity.md`. _(in progress)_
- [ ] **A circuit breaker on the cloud bill** — every Thock service is public, and GCP budgets only send
  email, so a script looping over an installer could run up four figures a day. A small guard service
  listens to budget notifications and, once a project's actual spend reaches twice its budget, switches its
  Cloud Run services to internal-only and takes public access off its buckets. What it changed is recorded
  as labels on the resources, `budget-guard restore <project>` puts it back, and a restore holds for the
  rest of the billing month. Spec `specs/v36-budget-guard.md`. _(in progress: built, not yet deployed)_
- [ ] **BYO-LLM cost visibility** — key/model choice, local vs cloud, graceful failure. _(planned)_
- [x] **A hard fork, and only what Thock uses** — upstream Zed stops being merged and becomes a source
  of fixes, found by the `zed-upstream-review` skill from git history alone (an `Upstream-Reviewed-Through`
  trailer marks how far each review got, and every port carries its upstream sha). The code V12 hid is
  deleted: the AI providers, Copilot, edit prediction, collaboration, the debugger, the REPL, remote
  development, Open Recent and the extension store, with their keymap entries, plus Zed's own repo
  tooling. The app shell becomes Thock's: `crates/zed` → `crates/thock_app`, `zed:` palette actions →
  `thock:` (old names still bind), and a title bar without the collab and git chrome. The target is
  at most 150 compiled workspace crates, down from 206. Spec `specs/v42-hard-fork.md`. _(shipped: 149
  compiled crates on Linux, the shell Thock's own, and the first upstream review ported 200 fixes
  from Zed v1.24.3; bundle size and build time are recorded when v1.20.0 ships)_
- [x] **A desk set in type:** the desk stops looking like Zed. A Thock theme, Dark and Light, built
  from the phone's tokens, becomes the default (One Dark and One Light stay in the picker), and
  heading colours become theme-addressable through `title.h1`–`h3`. A masthead under the window
  title shows the viewed day in Petrona italic with back and forward buttons (`ctrl-cmd-[` /
  `ctrl-cmd-]`, skipping days without a note so browsing never creates a past one), a two-week strip
  that marks the days with a note (`ctrl-cmd-w` walks it from the keyboard) and the note's path small
  on the right. A Desk panel in the right dock folds the Backlog and the Day Planner into three
  tabs — Backlog, Today, Done — with a card that counts down to today's next timed entry and lanes
  stacked under Petrona titles. Notes are set in IBM Plex Sans with `tnum`, `#` and `##` lines draw
  as Petrona blocks that give way to the source line under the cursor, a journal's and a task's
  times take their colours, task items lose their bullet, and line numbers are off. Everything is
  display-only: no byte of a note changes. Design reference:
  https://claude.ai/artifact/6TKpMJ2dQ1mi5XaScvXido. Spec `specs/v43-almanac.md`. _(shipped
  2026-10-19; the light theme's dim and amber are one shade darker than the phone's so muted text
  and text on amber meet the spec's contrast floors)_
- [x] **A companion that floats on the page:** the agent chat leaves the right dock and rests as a
  pebble in the corner of the centre. A turn shows one reply, with everything Thock said or did
  before it folded into a receipt that opens into rows (`enter` opens a row's note at its line); a
  ritual's kickoff is a marker, not a bubble you typed, and nothing a runtime prints before your
  first message renders. Thock speaks in Petrona on the left and you in the UI face on the right.
  A question floats up from the pebble only after you pause typing, with chips answered by
  `cmd-alt-n` and one key, after which focus is back in your note; rituals ask through an `ask`
  tool that pi-acp's extension-UI bridge carries to the chat. `cmd-alt-n` opens the thread beside
  the page, which makes room for it: the centred margin first, then the note down to 400px, then
  the Desk, and only then the thread floats. The lines a message links
  (`[the words](daily/….md#L12)`) and the lines a change touched get a straight amber underline in
  any open note, dimmed for earlier messages, and are quoted when the note isn't open. Thock's
  first conversation of its own is the Reflect nudge: it waits for eight quiet seconds, folds after
  a minute alone, and obeys `thock.openers` (`rare` or `off`). The agent is told to talk to you,
  not about you, and to work silently between steps. Design reference:
  https://claude.ai/artifact/4CyjrGC85uLuU4WfGjNsB2. Spec `specs/v44-passing-notes.md`.
  _(implemented 2026-10-20; the Desk collapsing and returning as the thread opens is checked on the
  first round of manual tests, with "always collapse while Talking" as the fallback)_

### Milestone 5: Thock Plus & the hosted agent
- [x] **Subscription core, billing-agnostic:** a small backend (`thock/services/plus`, Go on Postgres with embedded migrations) with plans as hot-changeable rows (allowance in normalized units, model-tier mapping, per-plan limits, edited through the admin API and live on the next request), its own users/entitlements tables and usage ledger, per-user budget-capped OpenRouter keys minted and disabled through the provisioning API (a fake gateway stands in when no management key is set), and dev entitlements via admin-minted invite codes. The allowance loop runs end to end without Polar: usage syncs from the gateway, 80% warns, zero disables the key, and admin endpoints reset, top up, or revoke any user. Spec `specs/v25-thock-plus-hosted-agent.md`. _(shipped, Stage 1)_
- [x] **Hosted Thock Agent chat panel:** a Thock-owned right-dock chat panel (`crates/thock/src/chat_panel.rs`, `thock::ToggleChatFocus`) over the inherited ACP crates, hosting **Pi** through the `pi-acp` adapter, both installed with the managed Node runtime into a Thock-owned folder on first use. "Connect Thock Agent" takes an invite code, stores the credential in the keychain, and injects the per-user gateway key, the tier's model, and a note-taking system prompt through a private Pi config directory; no keys or model names ever reach the UI. Every permission the harness asks for is granted (no approval prompts); the checkpoint service snapshots the vault before each session; tool activity streams in plain language with diff previews; the footer shows the allowance bar, warns at 80%, and refuses at zero; a revoked entitlement falls back to the free terminal path. Run actions route to the chat when the hosted agent is the chosen connection (`[agent] mode`), and the BYO terminal panel is untouched beside it. Fully keyboard-driven (arrows, `j`/`k`, enter, escape). _(shipped, Stage 1; sandbox pending Stage 2)_
- [x] **Chat that reads like a conversation:** the V26 refinement of the chat panel. Everything the agent does between two messages collapses into one quiet activity line — composed by the renderer from the run's tool kinds, live in present tense while the turn runs — that expands in place to per-call rows with vault-relative paths and diff previews. No tool names, absolute paths, or raw errors ever reach the collapsed transcript; per-call failures are carried by the agent's prose, with one plain-language turn-level line (and retry) as the floor. Reasoning leaves no residue, the agent's questions render inline and are answerable by keyboard, and the user's message sits in a visible bubble. Expansion is keyboard-first (`left`/`right`, vim `h`/`l`). Spec `specs/v26-agent-chat-refinement.md`. _(shipped)_
- [x] **An agent that knows whose vault it is:** the hosted session prompt (V27). `SYSTEM.md` is the agent's identity — who it is to someone who does not program, how it speaks, the rules that hold even in a vault whose `AGENTS.md` was edited away, and an honest account of what it cannot do (it names a note rather than claiming to open one). A generated `APPEND_SYSTEM.md` carries what only this launch knows: today's date and ISO week, today's and this week's note paths, the backlog file with its *configured* headings, the day-plan heading, whether a `profile.md` exists, the language the Set Language ritual recorded, and every installed Routine with its rituals. Pi loads both before the vault's own `AGENTS.md`, so the user's file keeps the last word. Spec `specs/v27-agent-session-prompt.md`. _(shipped)_
- [x] **An agent that remembers:** a `memory/` folder at the vault root, plain Markdown, in three tiers: `memory/index.md` always in context under a configured line cap (`[memory] index_lines`, appended to the V27 context block as *What you already know*), detail pages (`people/`, `projects/`, `preferences.md`, `patterns.md`) read on demand with a date and source on every line, and the daily notes themselves found by search. Written by the core **Reflect** ritual (`skills/thock/reflect.md`, Fast tier) that ends Wrap Today, Wrap Yesterday and Week Review and has its own row in the Timeline Routine, never by per-message extraction; in-session the agent only appends one-liners to `memory/inbox.md`, and the chat panel suggests Reflect after a few sessions with unfiled notes. Facts are kept silently and forgotten only with a tick; imported text never becomes a belief; `profile.md` gains **What Thock should not keep**; `AGENTS.md` carries the same rule for BYO agents. **Rebuild Memory** (`skills/thock/rebuild-memory.md`, `thock::RebuildMemory`) builds `memory/` from an existing vault a fortnight at a time and resumes where it stopped. Spec `specs/v28-agent-memory.md`. _(shipped; Fast-tier eval pending)_
- [x] **Updates that reach existing vaults:** shipped Routine docs and skills and the core files (`AGENTS.md`, the core rituals) are replaced in place on every reconcile when their on-disk hash still matches what the app last shipped (`files.lock` per Routine, new `.thock/core-files.lock` for the core), so most upgrades land with no agent at all. A file the person edited is never overwritten: the newer shipped version is staged under `.thock/pending/` once per shipped version (`.thock/updates.lock`), the Routines rail shows an "N rituals to update" row, and the **Update Rituals** core ritual (`skills/thock/update-rituals.md`, `thock::UpdateRituals`) merges each one with their edits, carries `## Language` over untouched, and asks before writing. Spec `specs/v29-update-rituals.md`. _(shipped)_
- [x] **Readwise sync — your highlights, landed as notes:** an opt-in **Reading** Routine whose
  **Connect Readwise** step takes one pasted token (validated, kept in the keychain, never in the vault)
  and arms a background poll of Readwise's export API. One Markdown note per book in the plugin's
  familiar template, identity in `readwise_id` frontmatter and an invisible `<!--rw:id@date-->` per
  highlight; new highlights are inserted at the end of `## Highlights` and nothing else is ever
  touched — a deleted line or note stays deleted. The category → folder map is `.thock/readwise.toml`
  (books by default, podcasts or articles two lines away), state is a rebuildable cache under
  `.thock/state/readwise/`, the watermark is server time minus a skew margin and only advances after a
  whole pass lands, and the Backlog panel gains a Readwise row. A **Reading Week** ritual joins Week
  Review conditionally, and Reflect and `AGENTS.md` gain the narrow carve-out that lets the agent
  remember *which* passages the person kept. Spec `specs/v31-readwise-sync.md`. _(shipped)_
- [x] **One sync indicator — status out of the way until it needs you:** the four connector rows
  (Calendar in the Day Planner; Gmail, Inbox, Readwise in the Backlog) stopped spending panel height
  on "everything is fine". One icon in the bottom status bar carries a dot for the worst attention
  across connectors (or spins while one is connecting or importing); clicking it, or
  `thock: toggle sync status`, opens a keyboard-navigable popover with one row per connector and
  its action (Sync now, Retry, Reconnect, Add heading, Triage). A panel keeps a row only while the
  user has to act — a failure, a lost sign-in, a fixable hold, inbox items waiting. One pure
  `ConnectorStatus` per service feeds both the popover and the inline rows, replacing four
  hand-rolled copies of the same row grammar. Spec `specs/v32-sync-status-indicator.md`. _(shipped)_
- [x] **The Inbox at the desk — one key per decision:** a keyboard-first **Inbox view** that opens in the
  centre pane like a note: the waiting items on the left in *New* and *Carried over*, the selected note
  rendered on the right (pictures included), and `t` / `s` / `shift-s` / `e` for Today, Soon, Someday and
  Archive as a bar of buttons above the note, each showing its suggestion probability, with `u` to undo.
  The writes are V40's, so a desk decision and a phone swipe leave the same task line, `move_file` and
  triage-log line. For Plus vaults each row carries a
  **suggested destination** from Jev, TypeSafe's decision model on OpenRouter, called from the desk with
  the gateway key it already holds: one `choice` over today / soon / someday / archive / unsure with the
  item and the vault's `triage-policy.md` as state, a filled chip above 0.85 confidence and an outlined one
  above 0.5, and `space` takes it. A suggestion only ever pre-selects a key; nothing is filed without a
  keystroke, and `.thock/state/inbox/decisions.jsonl` records suggestion against choice so the thresholds
  can be tuned on real decisions. Built from Zed's `ui` and `markdown` crates plus two components ported
  from gpui-kit into `crates/thock/src/ui/` (a resizable split and a sectioned-list delegate) rather than
  the kit as a dependency. The Triage Inbox ritual stays for the folder decisions. Spec
  `specs/v41-inbox-desk-view.md`. _(shipped; the Jev call is live code against the documented
  endpoint, untested against the real service until a Plus vault runs it)_
- [ ] **Money + safety:** Polar products referencing backend plans by id (credits with hard stop, top-up packs, license-key credential), OS sandbox on every hosted session (write = vault, network = gateway allowlist), per-session ceilings, anomaly alerts. _(planned)_

### Milestone 6 — Thock on iPhone
- [ ] **A pen for the vault, not a second desk** — an iPhone companion for the moments away from the
  keyboard: capture an idea (inbox by default, Today or Backlog a chip away), journal a timestamped
  paragraph, clip an article with its readable text under `reference/clips/`, glance at today and
  the week with single-line nudges (tick, set a time, add, move to Soon), receipts read from the
  triage log, and Ask through the hosted agent (Plus). Editing feels like Apple Notes over a strict
  Markdown subset; the phone only ever appends or changes one line, and never runs a ritual.
  Design reference: https://claude.ai/artifact/UqePrnerog5SmibGeLD9ZD. Spec
  `specs/v33-iphone-companion.md`. Data model and sync are V34. _(planned)_
- [ ] **The same vault on the desk and the phone** — a Thock Plus benefit: pair by scanning one code at
  the desk; the desk uploads every text file as a blob encrypted with a key that exists only on the two
  devices, the phone downloads them and queues its appends and single-line edits as small writes the
  desk applies after a checkpoint. The server (`thock/services/plus`) stores what it cannot read, so
  the phone has the latest vault while the desk sleeps; a line edited at both ends keeps both versions
  in the note with a quiet marker, and nothing is ever lost. Spec `specs/v34-vault-sync.md`; the wire
  contract the three implementations share is `specs/v34-vault-sync-api.md`. _(in progress: the backend
  routes, the shared rules crate `thock_sync_core` and the desk service with pairing, catch-up, drain
  and the Phone row in the sync indicator are on `main`; the phone app is V33's data layer)_
- [ ] **Ask on the phone:** a question about the vault, answered from the vault, with the desk closed.
  The agent's loop runs on the phone against the copy of the vault it already holds: ranked search,
  read and list over the local store, the desk agent's own voice and memory sections, `memory/index.md`
  in context, and one line to `memory/inbox.md` when the person tells it something worth keeping. The
  phone gets its own budget-capped gateway key drawing on the same allowance, so no Thock server ever
  sees a note. Short answers by default, the notes it read named underneath, *Keep this* appends to
  today. Spec `specs/v35-phone-ask.md`. _(in progress: backend grant route, the phone loop and the Ask
  screen)_
- [ ] **The week, from the date:** tap the date at the top of the phone to open a calendar, reach any
  day, or open the week's note as a second canvas drawn by the same rules as today. Goals tick like
  planner lines; a paragraph, bullet or quote in any prose section, on the week or on a day, can be
  changed or added in place, and a checklist line in any section of the user's ticks, edits and moves
  like a goal — the structure is the note's, the text is the user's (widened 2026-10-06). Headings,
  rules and the agent's review are drawn, never edited, and looking writes nothing.
  Design reference: https://claude.ai/artifact/JCHoKASWt7gcYe49YGkPHn. Spec `specs/v37-week-plan.md`.
  _(on `main`; ships with the next phone build)_
- [ ] **The backlog on the phone:** a Backlog row under today's Inbox opens `backlog.md` drawn as cards,
  Soon and Someday with their categories and a collapsed Done list. Tick, edit, add, send to today,
  remove with undo, and above all move: press a row's handle and carry it anywhere, or take the long
  trip from the menu (*Move to… Someday › Thock*, *Move up*, *Move down*). Every gesture is one write
  of one task block, children travelling with it, through two new shared sync kinds (`move_block`,
  `remove_block`) with fixtures the desk and the phone both pass. The phone is the first surface that
  reorders the backlog; the desk pane only ever moved a task between Soon and Someday.
  Design reference: https://claude.ai/artifact/KoKfR3FuYfJM2zjH7rw2pw. Spec `specs/v38-phone-backlog.md`.
  _(on `main`; ships with the next phone build)_
- [x] **Images in the vault:** one folder, `images/`, and one link shape, `![alt](/images/<name>)`,
  a vault-root path that survives every move a line makes between notes. The desk draws the picture
  under its line on the conceal machinery (the syntax folds to the alt text, the image stays while
  the line is edited), `![` lists the folder the way `[[` lists notes, and **thock: insert image**
  does the same from the palette. Sync carries images both ways without a new route: binary
  snapshots down for the images folder only, a `put_file` write kind up, never overwriting. The phone
  attaches a photo while capturing or editing a waiting item, and the share sheet takes pictures
  beside links. Design reference: https://claude.ai/artifact/Y81PSwkFpv7zxHtzwi9MVE. Spec
  `specs/v39-vault-images.md`. _(shipped 2026-10-10: desk, sync and phone capture; the phone drawing
  pictures in its own editor and pulling binary snapshots, and the desk taking a pasted or dropped
  picture, are still to come)_
- [x] **Inbox gestures on the phone:** swipe a waiting item right for Today or Backlog, left to
  archive, with undo. The note moves to `archives/inbox/` through one new write kind, `move_file`,
  the task line carries a wikilink back to it when there was a body, and the triage log gets the
  ritual's own line, so desk and phone receipts agree. Spec `specs/v40-phone-inbox-gestures.md`.
  _(shipped 2026-10-10)_
- [x] **Report a problem from the phone:** the settings sheet shows how the phone is doing with
  the desk (a glyph, a headline, when it last checked), Looks, and a *Report a problem* form: what
  happened, up to three screenshots, and the connection facts shown before they go. The Plus
  service files each report as an issue on a private repository, so a stuck person reaches us
  without a mail app. Spec `specs/v41-phone-problem-reports.md`. _(shipped 2026-10-07 on `main`;
  the backend needs the feedback repository and token from §7 of the spec)_
- [x] **Reminders, rung on the desk and the phone:** `(@2026-12-02 10:20)` at the end of any line
  (the Obsidian Reminder plugin's format), or `(@10:20)` inside a daily note, makes a reminder
  where it was written. Typing `(@` opens a suggestion list that reads `tom 10` or `dec 2` without
  taking focus, with a keyboard calendar one row down, and off the cursor's line the token draws as
  a chip. `reminders.md` is the index: full lines for reminders with no other home, and a link,
  carried by a hidden `<!--rem:…-->` id, for each that lives elsewhere, so no reader walks the
  vault. A day's note gets `### Reminders` under its planner, kept like `### Calendar` and carrying
  what is still open from earlier days. The desk rings through a system notification, the phone
  through local alerts, each answering *Done*, *In 1 hour* or *Tomorrow 09:00* with one line
  changed. A Reminders tab joins the Desk; the phone gets a *Reminder* capture chip, *Remind me…*
  on any card, and a Reminders screen. Nothing expires: Week Review sweeps what is still open.
  Design reference: https://claude.ai/artifact/XkxotTy8NuxSNtx9Xk7e6M. Spec
  `specs/v45-reminders.md`. _(shipped on `main` with the V45 PR; desk ringing on macOS waits for V35's
  bundle identity, and silent push (§10.6) came with V50)_
- [x] **Edit in place on the phone, and come back to where you were:** a tap on any block of the
  user's own prose opens it live: a journal entry with the bullets under it, a section with a
  level-1 heading of the user's (no longer mistaken for the agent's voice), the text above the
  first section and the notes under a planner group. The planner's *Add a line* sits under the
  last task, with *Add a note…* below any text an idea dropped there. Leaving the app keeps the
  canvas, the sheet, the entry and the cursor, through Face ID and termination; only today's
  canvas is home. A privacy cover keeps the vault out of the app switcher. Spec
  `specs/v46-phone-edit-in-place.md`. _(shipped on `main` with the V46 PR)_
- [x] **Sort the day's loose ends in one sheet:** the Thock Agent gets a second question tool,
  `sort`: a list of items, each with its own row of choices, answered at once inline in the chat.
  The agent pre-selects what it can justify and says why on the row; a row it can't justify waits
  for you, and the sheet won't apply until every row has an answer. Wrap Today asks about finished
  tasks, today's reminders and open tasks in that one sheet instead of up to a dozen questions.
  Spec `specs/v47-wrap-sheet.md`. _(shipped on `main` with the V47 PR)_
- [x] **Thock on the wrist:** an Apple Watch app inside the iPhone app. The large complication names
  the next two things and draws four hours of today's plan, with tasks, calendar events and reminders
  around a "now" that moves on its own; tapping it opens the day's tasks, a day at a time, ticked with a tap. The small
  complication opens capture already listening: system dictation, then *Today*, *Inbox*, *Backlog* or
  *Reminder* with the phone's presets and a date picker, never parsed from speech. The watch is a
  satellite of the phone over WatchConnectivity: the phone sends a reading of a week each way and
  runs the watch's captures and ticks through its own writes, so there is no server or contract
  change, the vault key stays on the phone, and reminders ring once, mirrored from the phone.
  Design reference: https://claude.ai/artifact/86BQKftLcLJPpmBydT3x7s. Spec `specs/v48-watch.md`.
  _(built on `main` with the V48 PR; the watch's two App IDs and app group (§13 step 5) and the
  by-hand checks on a real phone and watch (§12) come before it reaches TestFlight)_
- [x] **Tick a box with a click, format with a slash:** a task's checkbox on the desk is a control:
  a click ticks it in place without moving the cursor, and `cmd-enter` ticks the tasks under the
  cursors. A task's box and a bullet's dot stay drawn while you type in the item, so its text never
  jumps. Typing `/` at the start of a line or after a space offers headings, tasks, quotes,
  emphasis, links, notes, images and reminders by name. A hint on empty lines points at it, then
  retires after 3 picks or 10 sightings. Spec `specs/v49-friendly-editing.md`. _(shipped on `main`
  with the V49 PR)_
- [x] **Desk changes reach a pocketed phone and the wrist:** the service sends the phone a silent
  push when the desk changes the vault, at once after a quiet spell and at most every ten minutes
  during a writing session, each time with the latest state. iOS wakes the app briefly; it syncs,
  hands iOS the new reminders and sends the watch a fresh reading before it is suspended. Opening the
  watch app on a reading over a minute old asks the phone to sync, which wakes the iPhone app too,
  so the watch catches up within seconds even when Apple holds a push back. No note content ever
  travels in a push. Spec `specs/v50-background-sync.md`. _(shipped on `main` with the V50 PR; the APNs
  key is deployed, and the by-hand checks on a real phone and watch passed on TestFlight build 23)_
- [x] **Today's note exists when the day starts:** the desk creates `daily/<today>.md` from
  `templates/daily.md` when a vault opens and again when the date rolls over (midnight, a wake from
  sleep), so calendar sync, the reminders day section and the rituals always find a page to write
  into. A past day whose page is still exactly the template, time line aside, is removed once it
  stops being today, at launch and at rollover, from a window that reaches back to the last day the
  desk made a page; one character of the user's keeps it. Cleanup waits for the phone's queued
  writes to land first, and a cleaned page a phone edit still targets comes back around the words.
  Nothing happens in a vault without a daily template. Spec `specs/v51-today-note-on-open.md`.
  _(shipped on `main` with the V51 PR)_
- [x] **A desk agent that remembers the routine:** the Thock Agent offers a ritual at the right
  moment, as a passing note with two chips, **Go for it** and **Not now**. When the last day you
  wrote in isn't wrapped (looking back three days, so Monday asks about Friday), it offers Wrap
  Yesterday; from Friday afternoon until the week is reviewed, Week Review. The offers are fixed
  words, decided at coarse moments only (vault open, the top of each hour), from one structural
  look at a handful of notes and never from a file event, so it is a colleague remembering, not
  something watching. One at a time, two a day, and *Not now* keeps one away until tomorrow,
  across restarts. A nudge exists only while its Routine is installed; the next one is a registry
  entry, not a subsystem. Spec `specs/v52-nudges.md`. _(shipped on `main` with the V52 PR; people
  on their own terminal agent get no nudge yet)_
- [x] **A page that stays put:** with centred layout on, the note fills the room between the
  panels, up to 80 characters of the body font, centred on the window when the margins allow it.
  While you type, the side panels ebb to a 6pt mark at the window's edge without moving a word,
  and they come back after eight quiet seconds, when you reach one with its key or `ctrl-cmd-\`,
  or when another note opens. The page has no header row: its buttons float faintly over its
  top-right corner. A panel that leaves the page fewer than 48 characters waits at the edge until
  called, and an agent thread takes room only once it shows a message. Each side
  can `stay` instead, and `"tides": false` turns it off. Zed's fractional centred-layout paddings
  are gone. Spec `specs/v54-anchor-and-tides.md`. _(shipped 2026-11-03: merged as #180, with the
  Desk design pass in #183)_
- [x] **Triage an email once:** with Gmail archive turned on, an email labelled `thock/inbox`
  that is filed from the Inbox (a desk key, a phone swipe, or the ritual) leaves the Gmail inbox
  too; only its `INBOX` label changes, a minute after the decision, and undoing the decision puts
  it back. Opt-in through its own action and Google consent for `gmail.modify`, so a vault that
  never opts in stays read-only toward Google; which decisions count is a list in
  `.thock/gmail.toml`, and nothing decided before the opt-in moves. Spec
  `specs/v53-gmail-archive-on-triage.md`. _(shipped 2026-11-02: merged as #179)_
- [x] **The Inbox clears what isn't yours:** once a day, after the first Gmail sync, items Jev
  is sure need nothing from you are archived (in Gmail too) and wait in a collapsed group at the
  bottom of the Inbox until the next run, one key from being sent back. A weekly ritual keeps a
  map of your work in memory and rewrites the triage policy from your notes and your past
  decisions, so a miscategorised ticket is judged by what it's about. Opt-in. Spec
  `specs/v57-inbox-auto-archive.md`. _(shipped 2026-11-18: merged as #197, by-hand checks
  skipped)_

- [x] **Your other agents share the vault's memory:** an opt-in **Agents** Routine makes the
  running desk serve the vault's memory on the local network, and a small `thock-bridge` client
  gives any MCP harness (Claude Code, Codex, Gemini, Hermes, Pi, Goose…) six tools: `context`,
  `search`, `read`, `recent`, `remember` (one dated line to `memory/inbox.md`) and `note_today`
  (lines under `## From your agents`). A harness's own memory can live under
  `memory/agents/<harness>/<host>/`, mirrored one way; Reflect files it with provenance and still
  owns the index. Pair with a one-time code, revoke by name; offline, the client answers from a
  cache and queues writes. Spec `specs/v55-agents-bridge.md`. _(shipped 2026-11-05: merged as #190,
  TestFlight build 25)_

- [x] **An email is a conversation wherever it lives, and can be answered:** a note captured from
  Gmail opens as the Inbox's reader in its own tab (a card per message, the newest open, repeats
  folded), with `o` for the Markdown behind it. Gmail sync appends replies to threads it already
  captured, and a reply from someone else brings a triaged note back to the Inbox unless it was
  archived. `r`, `a` and `alt-r` reply to the author, to everyone or to one address of the
  thread; nothing is sent before a second keystroke on a line naming every recipient, and only to
  addresses already on the thread. Spec `specs/v56-email-reader-and-reply.md`. _(shipped
  2026-11-11: merged as #199, by-hand checks passed)_

- [x] **The agents' log reads as a footer:** the `## From your agents` section of the daily note
  is drawn as a quiet appendix: a hairline rule over a small label with the line count, each
  `harness@host` prefix folded into a muted pill naming the host, and the words in the ink of a
  ticked task. Display-only; the Markdown and `note_today` are unchanged. Spec
  `specs/v58-agents-footer-log.md`. _(shipped 2026-12-07: merged as #217, by-hand checks passed)_

- [x] **The Health Routine:** a bedtime check-in at the desk and on the phone writes a `## Health`
  section in the daily note; the phone reads sleep, workouts and vitals from Apple Health into
  `health/log/`, also while the app is closed; a `#health` tag marks any line about the body, and
  Wrap adds it for you. A generated `health/timeline/` puts each day on a few lines, so an agent
  in the vault can answer "why am I slow today?" from files. Agents reaching in over the bridge
  see none of it. Spec `specs/v59-health-routine.md`. _(shipped 2026-12-15: merged as #223,
  TestFlight build 30, by-hand checks passed)_

- [x] **Exams an agent can trust and find:** Import Exam reads each report twice and asks before
  it changes a row; the timeline marks a row whose flag disagrees with its range and a value that
  sits on a limit, and opens the current month with the latest exam of each kind and its age.
  Spec `specs/v60-exam-fidelity.md`. _(shipped 2026-12-15: merged as #224, by-hand checks passed)_

- [x] **Dashboards open inside Thock:** on macOS a Routine's `browser` link to an HTML file in the
  vault opens in a centre tab instead of the system browser, and reloads when the agent (or anyone)
  changes its files. The page reads its own folder and nothing else: no network, no other vault
  folder, and a web link reaches the browser only when you clicked it. Arrows, `j`/`k`, page keys
  and `g g`/`shift-g` scroll it; `enter` hands the keyboard to the page and `escape` takes it back.
  The files are unchanged and still open in any browser; Linux keeps opening the system browser.
  Spec `specs/v61-web-pane.md`. _(shipped 2026-12-20: merged as #229, by-hand checks passed)_

- [x] **Health dashboard:** the Health Routine ships a page of charts, opened in the web pane:
  sleep per night with its stages, resting heart rate, HRV, steps and workouts, and a grid of
  symptoms against exposures and missed medication, one column per day over 30 days, 90 days or
  everything. Thock writes the numbers (`health/site/data.js`) in the same run as the timeline,
  so the open page follows a check-in or a phone import by itself; the page
  (`health/site/index.html`) is the person's, and their agent changes what it draws by editing
  it. A day nobody answered is drawn as unknown, never as a good day. No network, and behind the
  bridge wall. Spec `specs/v62-health-dashboard.md`. _(shipped 2026-12-20: merged as #230, by-hand checks passed)_

- [x] **Energy prompt:** an opt-in question in the Health Routine, "How's your energy?", at the
  times listed in `health/check-in.md` (`Energy: 10:00, 14:00`), answered from 1 to 5 with one
  tap on the phone's notification or one chord at the desk. Each answer is one append-only line
  in the health log, stamped with the minute it was given; the timeline shows the day's readings
  and the dashboard draws them between sleep and vitals. A prompt nobody answered writes
  nothing, and a day with no reading is unknown, never average. Spec
  `specs/v63-energy-check-in.md`. _(shipped 2026-12-24: merged as #233, TestFlight build 31, by-hand checks passed)_

- [x] **Activity on the health dashboard:** the page opens with days active in a row, days since
  the last activity and active days a week, over one chart of workouts with its streaks and weekly
  counts. Read from the workouts the phone already imports; a day the phone hasn't reported is
  unknown, never a day off. Spec `specs/v64-activity.md`. _(shipped 2026-12-31: merged as #237, by-hand checks passed)_

- [ ] **One owner, and other computers that edit a copy:** a vault can be edited on several of your
  computers. One of them owns it: it keeps the record and runs the syncing, the phone, the
  connectors and the agents. The others hold a whole copy, work offline, and send their changes to
  the owner directly over your own network, encrypted, never through the Plus server. When the same
  note was edited in two places at once, both texts are kept, the second beside the first; a
  small write from the phone or a connector is added to the edited note instead. An owner can run without a screen
  (`thock --headless`), *Move vault to* gives the vault and its history to another computer, and
  the Thock Agent works on a computer you allow it on. With one computer and a phone nothing
  changes. Spec `specs/v65-vault-owner.md`. _(implemented, not yet shipped)_

---

_This is a starting point, not a spec. It exists to give designers and engineers a shared picture of the destination so we can argue productively about the route._
