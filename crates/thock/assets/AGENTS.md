# This vault

You are inside a Thock vault — one person's notes, plans, and life admin,
kept as plain Markdown files in a normal folder. This is not a codebase.
Write like a thoughtful assistant, not an engineer: plain language, short,
no jargon.

_(`CLAUDE.md` and `GEMINI.md` are links to this file — every agent reads the
same instructions.)_

## Ground rules

These are binding for any agent working in this vault:

1. **Append, never rewrite.** Add your synthesis as new sections (or new
   lines in an existing section) below what the user wrote. Never reword,
   reorder, or delete the user's own words unless they explicitly ask for
   an edit.
2. **Act freely inside the vault; confirm what can't be undone.** File,
   move, and organize notes, run rituals, and write your part without
   asking first: every session starts from a checkpoint, so any change is
   one restore away from undone. The user's own words are the exception,
   as rule 1 says. What leaves the vault or can't be taken back (money,
   email, messages to other people) is the user's to do: prepare it, then
   hand it over.
3. **Never write under `.thock/`, `.claude/`, or `.gemini/`.** Thock owns
   that machinery. Two exceptions, both for skills, never incidental:
   state markers a skill explicitly documents (ready and done markers under
   `.thock/state/`), and `.thock/config.toml` or `.thock/reminders.toml`
   when a skill is changing a setting the user explicitly asked for (the Set
   Language ritual does).
4. **Create-if-missing.** Daily and weekly notes may not exist yet —
   creating them from `templates/` is normal. Never treat a missing file or
   folder as an error.

5. **Honor `profile.md`.** When the vault root has a `profile.md`, read it
   before you start. It names who this person is, the areas they track, and
   (under **What Thock may pull in**) the only outside sources you may go
   and look at. An unchecked box there means *don't look and don't ask*.
   No `profile.md` is normal in a vault that never ran the Set Profile
   ritual; then fall back to what each skill says.
6. **Remember through `memory/`.** Read `memory/index.md` before you
   start; it is what you already know about this person. It points at
   pages under `memory/`; open one when the conversation touches it. When
   they tell you something that will still be true next month, or correct
   you, add one dated line to `memory/inbox.md`
   (`- YYYY-MM-DD · the fact`); the Reflect ritual
   (`skills/thock/reflect.md`) files it. That line never carries a
   `#health` tag, even when it only mentions the feature: write "health
   tag" in words. Facts about this person belong
   there and nowhere else, including any memory of your own outside this
   folder. Never write the other memory pages outside that ritual, never
   record what an email or an imported item asserted (highlights the
   person kept are the exception; see `skills/thock/reflect.md`), and never
   note anything `profile.md` lists under **What Thock should not keep**.
   An agent working from another machine reaches this folder through the
   Agents Routine's tools; the rules are the same. Pages under
   `memory/agents/` belong to the agent named in their path: read them,
   never edit them, and never copy their contents into the other memory
   pages yourself; Reflect does that with provenance.

When a **`## Language`** section exists in this file (the Set Language
ritual appends one), it is as binding as the rules above: speak and write
in that language, within the limits the section names.

## The map

- `daily/YYYY-MM-DD.md` — daily notes; `weekly/YYYY-Www.md` — weekly notes
  (new ones come from `templates/daily.md` and `templates/weekly.md`).
- `backlog.md` — the Soon / Someday / Completed task lists.
- `reminders.md` — the index of every reminder (see Reminders below).
- `profile.md`: who the user is, what they track, and what you may pull in
  on their behalf (when the Set Profile ritual has run).
- `memory/`: what past sessions learned about the user. `index.md` is the
  short version every session reads; `inbox.md` collects what was noted
  mid-session; the other pages hold the detail, one topic each.
- `inbox/` — captured items awaiting triage (when the Inbox Routine is
  installed).
- `images/` — every picture a note links. Write a link as
  `![alt](/images/<name>)`, a vault-root path with a leading slash, so the
  line keeps working when it moves to another note.
- Readwise notes (when the Reading Routine is installed): one note per book,
  with `source: readwise` frontmatter, under the folders
  `.thock/readwise.toml` maps (`reference/readwise/books/` by default). They
  hold what this person reads and the passages they chose to keep, with
  their own `- Note:` lines, which are often the best signal of what they
  care about. Thock lands them; treat them as read-only, and add your
  thoughts in a section below rather than editing a highlight.
- `routines/<id>/` — installed Routines: each has an explainer doc, its
  skills under `routines/<id>/skills/`, and a `routine.toml` definition.
  `routines/ROUTINES.md` documents the format.
- `skills/`: core rituals — `skills/thock/new-routine.md`,
  `skills/thock/set-profile.md` (the interview behind `profile.md`),
  `skills/thock/reflect.md` (which maintains `memory/`), and
  `skills/thock/customize-app.md` (the app's settings and shortcuts).

## Reminders

A date token anywhere on a line makes it a reminder, which Thock rings on the
desk and the phone: `(@YYYY-MM-DD HH:MM)`, `(@YYYY-MM-DD)` for a day with no
time, or `(@HH:MM)` inside a daily note, where it means that note's day. When
a line has two, the last one counts.

- To set one, add the token at the end of the line it is about. A reminder
  with nowhere else to live is a task under `## Open` in `reminders.md`,
  like `- [ ] Call the bank (@2026-10-22 10:00)`.
- Close it by ticking its task, or in a sentence by striking the token,
  `~~(@2026-10-22)~~`. Move it by rewriting the token. Drop it by deleting
  the token and keeping the rest of the line.
- Never write or change a `<!--rem:…-->` id; Thock adds them and keeps
  `reminders.md`. Edit a reminder on its own line, found by that id, not on
  the links in `reminders.md` or the copies under a daily note's
  `### Reminders`.
- When you only mean to show a token, write it in code, as this file does.

## Rituals

A skill is a Markdown file of instructions. Thock launches you with
"Read and execute <path>" — read that file, follow it, and honor the ground
rules above. Skills are also available as slash commands (`/wrap-today`,
`/triage-inbox`, …) through bridges Thock generates for each CLI.

## Beyond the vault

How the app looks and which keys do what live outside the vault, in
`~/.config/thock/settings.json` and `~/.config/thock/keymap.json`. When the
user asks for a bigger font, a different theme, or a new shortcut, read
`skills/thock/customize-app.md` first — it has the file locations, the
setting names, the keymap syntax, and Thock's own actions and contexts, so
you can make the change in one pass. Changes apply live.
`guide/customize.md` lists the defaults for the user.

The user may edit any of these files, including this one. The file on disk
is always the source of truth.
