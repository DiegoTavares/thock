# Thock V59 - Health: a Routine that remembers how you felt, and why

**Status:** Shipped (2026-12-15): merged as #223, TestFlight build 30, by-hand checks passed
**Owner:** Diego · **Date:** 2026-12-11
**Companion docs:** `v7-dynamic-routines.md` (the Routine manifest), `v45-reminders.md` §5–§9 (the
cross-file index this spec copies, and the notifier's clock) and §10.5 (interactive phone
notifications), `v33-iphone-companion.md` §14 (where the phone may write), `v34-vault-sync-api.md`
§8 (write rules), `v47-wrap-sheet.md` (Wrap), `v55-agents-bridge.md` (the bridge's tools),
`v14-lifestyle-routine.md` (a Routine with a persona and a drop folder), `v50-background-sync.md`
(no background refresh on the phone; unchanged here)

---

## 1. Summary

Thock can tell you what you did on a day. It can't tell you how you felt, what you took, how you
slept, or connect any of that. V59 adds an opt-in **Health Routine** that collects four kinds of
entry and links them by day:

1. a **bedtime check-in** on the phone and the desk: anything unusual today, then what you had
   and took;
2. **Apple Health** sleep, workouts and daily vitals, read by the phone;
3. **tagged lines**: `#health` on any line of any note, written by you or added by Wrap;
4. **exams**: originals dropped in a folder, transcribed by a ritual into notes with the values.

A new **tag index** gathers tagged lines across the vault, and a **health timeline** (one Markdown
file per month, one section per day) puts every entry of a day in one place. An agent answering
"I'm slow today, not sure why" reads one or two timeline files and nothing else.

Health data stays on the person's own devices: desk agents and the phone's Ask can read it;
agents that reach the vault through the bridge never see it.

The work lands in three phases, each complete before the next starts (§13):
**Phase 1** tags and the tag index, **Phase 2** the Health Routine on the desk, **Phase 3** the
phone.

## 2. Goals & success criteria

- **G1: Five seconds at bedtime.** A day with nothing unusual is one keypress or one tap. A day
  with something is toggles and an optional line; no typing is required and no model is called.
- **G2: Silence is not data.** A day is `nothing unusual`, a list of symptoms, or `no check-in`.
  The timeline never lets an unanswered day read as a good one.
- **G3: One read answers a question.** Everything known about a day (check-in, exposures,
  medication taken or missed, sleep, workouts, vitals, tagged lines) is in that day's section of
  `health/timeline/YYYY-MM.md`, with links back to where each fact was written.
- **G4: Plain files.** Every entry is Markdown in the vault. The index cache under
  `.thock/cache/` can be deleted and is rebuilt from the notes.
- **G5: Private by construction.** No bridge tool returns a health line, a `## Health` section,
  or anything under `health/` (§10). This is tested per tool.
- **G6: Modular life.** Nothing in V59 runs unless the Health Routine is enabled, except the tag
  index, which is generic and always on.
- **G7: Keyboard-complete.** The desk check-in is fully operable from the keyboard, with vim
  motions, through named `thock::` actions.

## 3. Non-goals

- **Diagnosis.** The agent reports patterns in the person's own records and cites the days. It
  does not name conditions or recommend treatment (§9.1).
- **Proactive health commentary.** No nudge fires because a pattern appeared.
- **Scheduled background work on the phone.** No BGTaskScheduler; V50's non-goal stands. Health
  is read when Health itself wakes the app (background delivery, §11.3), when the app opens and
  when a check-in is answered, nowhere else.
- **Syncing exam originals.** PDFs and photos under `health/exams/` stay on the desk; V34 and V39
  are unchanged. Only the transcribed note syncs.
- **A tags UI.** No tags panel and no per-tag pages. Tags are highlighted, indexed and queryable.
- **Tagging from the phone's UI.** Typing `#health` on the phone works because it is text; there
  is no phone affordance for it.
- **Recurring tasks.** Medication is logged in the check-in, not as repeating planner tasks.
- **Writing to Apple Health.** Read only.
- **Severity scales.** A symptom is present or not; nuance goes in the note line.

## 4. Decisions

1. Health is a shipped, opt-in Routine (`health`), not installed by default.
2. Both devices prompt; the latest answer for a day replaces that day's `## Health` section.
3. Exposures are a second check-in step, always asked, plus tagged lines for everything else.
4. Check-ins live in the daily note; Apple Health records live in `health/log/YYYY-MM.md`.
5. The index is a generic tag index plus a health timeline, one file per month.
6. Tags are `#name` with optional `/sub` segments. This is Thock's first tag syntax.
7. Wrap appends health tags to the person's lines without asking and lists them in the Daily
   Closure. **This is a deliberate, narrow exception** to "the agent never changes your words":
   the edit is an appended tag at the end of a line, never a change to the words, and it is
   reported every time (§8.3).
8. Sub-tags come from `health/check-in.md` and `health/medications.md` only; otherwise bare
   `#health`.
9. The check-in definition is `health/check-in.md`; medication is `health/medications.md`.
10. Health never crosses the bridge, including sections and lines inside daily notes.
11. The phone's Ask reads health like any synced note.
12. A missed night is offered once the next day, then recorded as `no check-in`.
13. Until V35's app identity gives the desk OS notifications on macOS, the desk offers the
    check-in in-app when Thock is the active window.

## 5. Tags and the tag index (Phase 1)

### 5.1 Grammar

A tag is `#` followed by a segment, then zero or more `/segment`:

- A segment starts with a letter and continues with letters, digits, `-` or `_`. Unicode letters
  count. Tags are compared case-insensitively and stored lowercase.
- The `#` must be at the start of the line's text or follow whitespace or `(`. `a#b`, `#123`,
  `##` and a `#` inside a URL are not tags.
- Not tags: ATX heading lines (`# Title`, and a tag written after a heading's text), anything
  inside inline code, fenced code blocks, HTML comments, link destinations (an inline link's
  `(…)`, a `[[wikilink]]`'s inside, a reference definition), bare URLs and frontmatter.
- A line may carry several tags. A tag applies to its **line** (one list item or one paragraph
  line), not to the note.
- `#health/alcohol` is also a match for the query `health` (prefix match on whole segments).

The grammar lives in `crates/thock-sync-core` (`tags.rs`) with shared fixtures
(`fixtures/v1/tags.json`), because the phone parses the same lines in Phase 3.

### 5.2 Editor

Tags are highlighted in Markdown notes using an existing highlight slot (count the slots; V43 §5.2).
`thock::ToggleHealthTag` (Phase 2, §8.2) is the only tag-editing action; there is no generic one.

### 5.3 The tag service

`tag_service.rs`, one per vault, modelled on `reminder_service.rs`:

- Follows worktree `PathChange` events for `.md` files outside dot-folders and not ignored by the
  worktree (`.gitignore`), the same files its full scan lists; batches for 500 ms and waits 2 s
  after typing stops.
- Keeps an mtime-keyed scan cache at `.thock/cache/tags/scan.json`, versioned. A missing,
  unreadable or wrong-version cache triggers a full rescan; it is never an error shown to the user.
- Holds in memory, per tagged line: `tag`, `path`, `line` (1-based), `date`, `heading` (nearest
  heading above, if any), and `text` (the line with trailing HTML comments stripped).
- **A line's date** is, in order: the date of the daily note it is in; else an explicit
  `YYYY-MM-DD` at the start of the line's text (after list and checkbox markers); else a `date:`
  frontmatter key; else the file's modification day.
- `thock::RebuildTags` discards the cache and rescans. It reports failure to the user.
- The service is generic: it knows nothing about health. It exposes
  `query(tag, since, until, limit) -> Vec<TaggedLine>` to the rest of the crate and an
  observable "tags changed" event that Phase 2's timeline subscribes to.
- It never writes into the vault.

### 5.4 Queries

- **Bridge:** a new MCP tool `tagged { tag, since?, until?, limit? }` returns matching lines
  (path, line number, date, text), newest first. It refuses `health` and any `health/…` tag with
  a plain message (§10). The tool is listed in `context`'s "You, from here" text.
- **Desk terminal agents:** `thock-bridge tagged <tag> [--since D] [--until D] [--limit N]`
  prints the same result as text, through the same endpoint and the same refusal.
- **Hosted agent:** a `tagged` tool beside `ask` and `sort`, backed by the tag service directly.
  It is a desk agent, so it may query `health`.

## 6. The Health Routine: files (Phase 2)

Enabling the Routine scaffolds (create-if-missing, never overwriting):

```
routines/health/routine.toml
routines/health/Health.md            what this Routine is, for the person
routines/health/conventions.md       agent_doc: how to read and reason (§9.1)
routines/health/skills/health-check.md
routines/health/skills/import-exam.md
routines/health/skills/setup-health.md   onboarding
health/check-in.md
health/medications.md
health/notes.md                      durable health facts the rituals learn (§9.1)
health/exams/
health/log/
health/timeline/
```

The manifest declares quick links (Check in → `thock::HealthCheckIn`, This month's timeline,
Medications), a `[[collection]]` over `health/exams/` grouped by `Kind`, and the three skills.

### 6.1 `health/check-in.md`

```markdown
# Check-in

Bedtime: 21:30

## Symptoms

- Headache
- Slowness
- Nausea
- Sleepiness
- Brain fog

## Exposures

- Alcohol
- Caffeine after 14:00
- Late meal
- Screen in bed
```

- `Bedtime: HH:MM` (24-hour) is the prompt time. Missing or unparseable means 21:30. `Bedtime: off`
  disables the prompt on both devices; the check-in stays available by hand.
- Each bullet under `## Symptoms` and `## Exposures` is one toggle, in file order. Its **key** is
  the label lowercased, with runs of non-alphanumerics turned into `-` (`Caffeine after 14:00` →
  `caffeine-after-14-00`). Keys are the sub-tag vocabulary (§8.3).
- Headings are matched with `heading_key`, so decoration is tolerated. A missing file or missing
  heading yields an empty list, and the check-in still works with what remains.
- The parser lives in `thock-sync-core` (`health.rs`) with fixtures; the phone uses it too.

### 6.2 `health/medications.md`

```markdown
# Medications

## Vitamin D3

- Dose: 2000 IU
- Schedule: daily
- Since: 2026-11-02
- Why: low vitamin D on the 2026-10 blood panel

## Ibuprofen

- Dose: 400 mg
- Schedule: as needed
```

- One `##` heading per medication. `- Key: value` lines; unknown keys are kept and ignored.
- `Schedule:` is `daily` (default when missing), `as needed`, or `weekdays`/a comma list of
  `mon..sun`. `Since:` and `Until:` bound when it is **expected**. A medication with an `Until:`
  in the past is inactive.
- Active medications appear in the check-in's second step after the exposures, labelled
  `<name> taken`. Expected-but-unticked is recorded as missed in the timeline; `as needed` is
  never "missed".

### 6.3 The check-in entry

The check-in for a day is the `## Health` section of that day's daily note (created from the
template if the note is missing). The section is owned by the check-in: it is replaced whole on
each answer.

```markdown
## Health

- Check-in: headache, brain-fog
- Had: alcohol, late-meal
- Took: vitamin-d3
- Note: woke at 4 and couldn't get back to sleep
- Answered: 2026-12-11 21:42
```

- `- Check-in: nothing unusual` when the first answer is No.
- `- Had: nothing` / `- Took: nothing` when no toggle is on. The `Took:` line is omitted when no
  medication is active.
- `- Note:` is omitted when empty. Values are keys, comma-separated.
- `- Answered:` is local wall-clock time, exactly `YYYY-MM-DD HH:MM` (zero padded, one space;
  any other shape is an unknown line); it makes the section differ between answers and tells
  the timeline which device's answer is newer after a sync conflict.
- The section is placed after `## Journal`'s siblings: at the end of the note's level-2 sections
  and before any level-1 agent section (`# Daily Closure`). The parser and the builder live in
  `thock-sync-core` (`health.rs`) with fixtures.
- If sync keeps two versions of the section (`<!--thock:also-->`, V34 API §8.4), the timeline
  uses the one with the later `Answered:`. The same holds when a phone that hadn't seen the
  desk's answer queued a section-creating `append` and it landed below the existing answer: a
  `- Check-in:` line (the line every built answer starts with) repeated after an `Answered:`
  starts a new version. Any other repeated known line is the person's and stays an unknown line.
  The next answer replaces every version.
- The check-in owns only a **level-2** `## Health`. A `Health` heading at another level (a
  `### Health` inside the journal) is the person's prose and is never read or rewritten. When a note
  has only such a heading, the check-in's section is added by a whole-note `append` anchored on the
  last line before `# Daily Closure` (at the end when there is none, or when that line is inside a
  fence, closes a comment opened above it, or is only a comment, which an anchor above would pull
  into the check-in's section; a line with words and a trailing comment anchors as usual), because a
  write naming `Health` would otherwise land in the person's section.
- Values are read as keys (`Headache, Brain fog` reads as `headache, brain-fog`).
- Everything else in the section (`- Asked:` lines, prose, a subsection, a fenced block) is kept
  as one block below the known lines, after one blank line, with its own blank lines as written.
- A check-in that would land where the note's parse can't see it (inside a code block that never
  closes) is refused with that reason, so a save never adds a second copy.

### 6.4 `health/log/YYYY-MM.md`

Append-only, one record per line, written by the phone (§11.3). Every line starts with a date so
that an append is never taken for a duplicate (V34 API §8.3):

```markdown
# Health log 2026-12
- 2026-12-11 sleep 23:10–06:45 asleep 6h52 deep 1h05 rem 1h40 core 4h07 awake 0h43 <!--hk:sleep:2026-12-11-->
- 2026-12-11 workout cycling 07:30 48min 410kcal <!--hk:5F2C…-->
- 2026-12-11 vitals rhr 52 hrv 61 steps 8421 active 530kcal <!--hk:vitals:2026-12-11-->
```

- `sleep` is dated by the **wake** day. Stages are omitted when Health has none.
- `workout` carries the activity name (lowercased, hyphenated), local start time, minutes, and
  energy when known. Its marker is the HealthKit sample UUID.
- `vitals` is one line per day; missing values are omitted. A later reading for the same day
  (steps grow through the day) is a **new line** with the same marker; the timeline uses the last
  line for a marker. The phone writes a day's vitals only once the day is over and has settled
  (§11.3), so repeats are rare. A night is written as it stands on any import, so a night the
  watch was still handing over gets a corrected line the same way.
- The grammar (parse and format) lives in `thock-sync-core` (`health.rs`) with fixtures.
- The lines sit directly under the title: each record is a line-by-line `append`, which keeps no
  blank line between them (V34 rule 5), and a new file is made from the title line alone
  (`health_log_seed`).

### 6.5 Exams

`health/exams/` holds originals (any file type) and one sidecar note per exam, written by Import
Exam (§9.3):

```markdown
---
date: 2026-10-14
kind: blood
lab: Example Labs
source: 2026-10-14 blood panel.pdf
---
# Blood panel, 2026-10-14

| Marker | Value | Unit | Range | Flag |
| --- | --- | --- | --- | --- |
| Vitamin D (25-OH) | 48 | nmol/L | 75–250 | low |
| Ferritin | 110 | µg/L | 30–400 | |
```

The timeline indexes each sidecar by its `date:` and lists flagged rows (§7). V60
(`v60-exam-fidelity.md` §3) adds `checked:`, a `## Lab notes` section and one note per report
when an original holds several, and reads the range so values at a limit and doubtful rows show.

## 7. The health timeline (Phase 2)

`health_timeline.rs` maintains `health/timeline/YYYY-MM.md`. It is generated: a header comment
says so, and edits by hand are overwritten.

```markdown
<!-- Generated by Thock from your notes. Edits here are overwritten. -->
# Health timeline 2026-12

## 2026-12-11 Fri

- Check-in: headache, brain-fog · [[20261211_Dec-Fri]]
- Had: alcohol, late-meal
- Took: vitamin-d3
- Note: woke at 4 and couldn't get back to sleep
- Sleep: 23:10–06:45, asleep 6h52 (deep 1h05, rem 1h40)
- Workout: cycling 07:30, 48 min
- Vitals: rhr 52, hrv 61, steps 8421
- Tagged: Two glasses of wine at dinner #health/alcohol · [[20261211_Dec-Fri]]

## 2026-12-10 Thu

- Check-in: none
- Sleep: …
```

- **Sources:** `## Health` sections of daily notes; `health/log/*.md`; `health/medications.md`
  (to compute `Missed:`); exam sidecars (`- Exam: Blood panel · low: Vitamin D (25-OH) 48 nmol/L
  · [[…]]`); and tag-service lines for `health` and its sub-tags from the person's own notes.
  A tagged line under `routines/`, `skills/`, `templates/` or `memory/` (compared without case) is
  never listed: those folders hold Routine docs, rituals, templates and agent memory, whose
  mentions of the tag are examples, not records. The tag index itself stays generic and indexes
  them as before.
- **Days:** newest first. A day appears when it has any entry, and every day from the Routine's
  first check-in to yesterday appears at least as `- Check-in: none` (G2). The start is fixed: the
  first check-in on or after the Routine's recorded install date (the first check-in ever when no
  date is recorded), so a check-in hand-written into an old note fills nothing and old months stop
  changing. Today appears once it has an entry. This month's file always exists (header only when
  empty), for the check-in day and for the calendar month, so the quick link opens between 00:00
  and 04:00 on the 1st too. The day is looked at every minute, so a laptop that slept through
  04:00 catches up on waking.
- **`Missed:`** lists medications expected that day (§6.2) and not in `Took:`, after `Took:`. On a
  `Check-in: none` day medication is unknown and `Missed:` is omitted, and so it is on a day whose
  section has no `Had:` line (the phone's *Nothing unusual*, §11.1, which shows
  `- Had: not asked`) or no `Took:` line (no medication was offered when it was answered). Set Up
  Health and the medications seed always give `Since:`, so a medication added today isn't
  missed on every earlier day.
- **Every listed day before today without a check-in** reads `- Check-in: none`, also before the
  first check-in when the day has other entries. Links are note paths without `.md`, as reminder
  index links are (`[[daily/20261211_Dec-Fri]]`); the example above shortens them.
- **Lines per source:** sleep shows deep and rem only; workouts are in start order; vitals show
  rhr, hrv and steps; an exam shows its title without the trailing date and every row with a
  `Flag`. Tagged lines from the folders above and from the daily note's own `## Health` section
  are left out; a tagged line's reminder token is left out (a copy would be a second reminder), and the
  same words on one day show once.
- **Rewrites** are whole-file for a generated file, through the project `Fs`, and only when the
  content changed. Old months stop changing, so sync stays quiet. A month file whose days are all
  gone is rewritten with its header only, never deleted. Only a file named `YYYY-MM.md` is a month;
  any other file in `health/timeline/` is the person's and is never touched.
- **Triggers:** the tag service's change event, plus file events for the sources above, debounced
  like the tag service. Runs only when the Health Routine is enabled.
- **Latest exams:** this month's file opens with the newest exam of each kind, its age and its
  findings, and the `Exam:` line gains `at limit:`, `check:` and `not checked` (V60 §5).
- `thock::RebuildHealthTimeline` regenerates every month.
- Timeline files are excluded from the tag index (their `Tagged:` lines would index themselves).
- A tag-index read error, or a source the timeline can't read or a month it can't write, is shown
  in every window on the vault once per distinct failure, and returned by
  `RebuildHealthTimeline`.

## 8. The desk check-in (Phase 2)

### 8.1 The sheet

`health_check_in.rs`: a modal, key context `ThockHealthCheckIn` (with `menu`), opened by
`thock::HealthCheckIn` (palette, keymap, Routine quick link).

- **Step 1:** "Anything unusual today?" with the symptom toggles below. `n` or confirming with
  nothing ticked answers *nothing unusual* and moves on.
- **Step 2:** "What did you have and take?" exposures, then active medications.
- **Note:** a single-line editor, reachable with `tab`, optional.
- Keys: `up`/`down` and `j`/`k` move, `space` toggles, `g g`/`shift-g` first/last, `enter`
  confirms the step (saves on the last step), `escape` cancels without writing, `shift-tab`
  goes back a step. Vim keys are bound under the context gated on vim mode and don't apply while
  the note editor has focus.
- Opening the sheet for a day that already has a check-in pre-fills it; saving replaces the
  section (decision 2).
- The day is today, or yesterday when opened from the missed-day offer or with
  `thock::HealthCheckInYesterday`. Before 04:00 "today" is the previous calendar day, since
  bedtime can pass midnight.
- Saving writes the `## Health` section (§6.3). A failed write is shown in the sheet and keeps it
  open; nothing fails silently.
- Saving writes through the note's open buffer when it has one (one undoable change; a note with
  unsaved edits stays unsaved), and takes the section's unknown lines from the note as it is at
  save time.
- The note sits below the list on both steps. `tab` moves between the list and the note, and
  `shift-tab` from the note returns to the list; `enter` in the note confirms the step and `escape`
  cancels. A key an earlier answer holds that the lists no longer offer (a renamed label) is kept
  on save, after the ticked ones.
- Bindings: `thock::HealthCheckIn` is `ctrl-alt-shift-y` (`cmd-alt-shift-y` on macOS);
  `thock::HealthCheckInYesterday` is palette-only. With the Routine disabled the action says so
  instead of opening. Opening the check-in for a day whose sheet is already open leaves that
  sheet as it is; a sheet open for another day gives way to the new one.

### 8.2 Tagging a line

`thock::ToggleHealthTag` appends ` #health` to the current line (before any trailing HTML
comment), or removes a bare `#health` that is already there. Bound in the editor context on
macOS and Linux (`ctrl-alt-shift-t`, `cmd-alt-shift-t`), and available only when the Routine is
enabled (checked on each use, so a note opened before the Routine was enabled works; disabled,
the action says so). The note's own parse decides whether the line holds the tag; on a line
where a tag can't count (a heading, a fence, a comment) the action changes nothing.

### 8.3 Wrap

With the Routine enabled, Wrap Today / Wrap Yesterday gain one step, described in a section of
`wrap-today.md` that applies only "if `routines/health/` exists":

- Read the day's journal and planner lines. For each line that is plainly about the person's
  body, sleep, food, drink, medication or mood **and has no `#health` tag**, append one tag at
  the end of the line: `#health/<key>` when a key from `health/check-in.md` or a medication name
  fits, else `#health`. Never change any other character of the line. Never tag a line inside
  `## Health` or an agent section.
- List every tag added under `## Health tags` in the Daily Closure, one line each: the line's
  words in double quotes, then the added tag in backticks (``- "Two glasses of wine at dinner"
  `#health/alcohol` ``). The backticks keep the list from being tagged lines itself, so the index
  and the timeline count each line once.
- If the day has no check-in, say so in `## Suggestions`; don't ask the check-in questions.
- Never restate a health line elsewhere in the closure; a done task about health is copied into
  `## Done` with its tag (the timeline shows the words once). `## Health tags` and Week Review's
  `### Health` stay in English whatever the vault's language, because the wall finds them by name.
- A key that doesn't start with a letter can't be a tag segment; Wrap uses bare `#health` for it.

Week Review gains a short `### Health` paragraph, last in its review, built from the week's
timeline sections, under the same "if the Routine exists" condition. (`###`, so it stays inside the
review's `## Week Review` section; the wall removes a Health section at any level.) The Timeline
Routine's manifest goes to version 14 for the new reads and writes.

These steps reach a vault through V29: an untouched Wrap is replaced on the next reconcile, an
edited one is staged under `.thock/pending/` and offered by the rail's "rituals to update" row.
A person may have declined that update before Health mattered to them, and V29 never offers a
declined version again (V29 decision 4 now names this exception). So enabling the Health Routine
(first install or re-enable) calls `offer_health_rituals`, which re-offers the shipped Wrap Today,
Week Review, Reflect and Rebuild Memory through the same pending folder when the vault's copy
lacks its health step, ignoring the updates lock for that one pass. Each ritual has a marker:
a heading line containing `Tag the day's health lines` for Wrap, the words "Add a short
`### Health` paragraph" for Week Review (so a person's own `### Health & fitness` heading doesn't
count), and **No health tag in memory, ever** for Reflect and Rebuild Memory (words are read
across line wrapping). A copy that has its
marker, merged earlier or written by hand, is left alone, so enabling again doesn't ask again. An
untouched older copy is replaced in place; an edited one is only staged; a ritual missing from
the vault is left to its Routine; Wrap and Week Review are offered only while Timeline is
enabled. The offer runs after Health is registered, so a lock it can't read leaves Health on
and shows "Health is on, but Thock couldn't offer the rituals that use it" with the cause. Set Up Health then reads the vault's `wrap-today.md` and, when it has no
"Tag the day's health lines" heading, tells the person in one sentence that Wrap won't tag yet.
When `.thock/pending/routines/timeline/skills/wrap-today.md` exists it points at **rituals to
update** in the rail; when it doesn't, and Timeline is enabled, it says that turning Health off
and on offers the new Wrap. With Timeline off it says nothing more, since nothing would be offered.

### 8.4 The bedtime prompt

`health_prompt.rs`, on the reminder notifier's 60-second clock:

- At or after `Bedtime`, if today has no check-in and the prompt hasn't been shown today: when
  V35's notifications are available, ring one OS notification ("How was today?", actions **Nothing
  unusual** / **Something** / **Later**); otherwise, when Thock is the active window, show a
  notification in the window with the same three answers. It never takes focus; the answers are
  its buttons and the named actions `thock::HealthPromptSomething`,
  `thock::HealthPromptNothingUnusual` and `thock::HealthPromptLater`, bound to
  `ctrl-alt-shift-enter`, `ctrl-alt-shift-n` and `ctrl-alt-shift-z` (`cmd-alt-shift-…` on
  macOS). No single key answers it, so typing never does.
- A bedtime before 04:00 belongs to the evening before: `Bedtime: 00:30` is due at 00:30 on the
  calendar day after the check-in day (`bedtime_on` in `health.rs`, with fixtures).
- **Nothing unusual** from the notification doesn't write yet: it opens the sheet on step 2,
  since exposures are always asked (decision 3).
- **The missed day:** at vault open and at the first tick after 06:00, if yesterday has no
  check-in and the offer hasn't been made for it, offer "Check in for yesterday?" once, the same
  way. Declined or ignored, it is never offered again for that day.
- Shown/offered state per day is kept in the key-value store (like the nudge ledger), not in the
  vault.
- "V35's notifications are available" is `reminder_notifier::os_notifications_available`: true
  everywhere but macOS, where the notification center needs V35's bundle identity. The reminder
  notifier itself had no such check; this is the one the health prompt reads.
- The in-window notification waits while Thock isn't the active window, and counts as shown only
  once it appears. An OS notification's answer opens the sheet in the most recent window on the
  vault.
- An in-window prompt never waits forever: each check puts it away (wherever it shows) when its
  day has passed, its day got a check-in some other way, or it went away on its own (window
  closed, notifications cleared), so later prompts still come. Answered from any window, it is
  dismissed where it shows. A morning offer left on screen never holds back the bedtime question:
  at bedtime it is replaced by it.
- "Has a check-in" reads the day's note through its open editor when it has one, so an answer not
  saved yet counts (the sheet's pre-fill does the same).
- When both are due, the missed day is asked first; the bedtime prompt follows on a later tick.
  A missed day that turns out answered is recorded as offered. A day before the Routine was
  enabled (by its recorded install date) is never offered.
- A check reads only what it needs (yesterday's note for the missed day, `check-in.md`, then
  today's note once bedtime has come). A read that fails is shown once, not every minute.

## 9. Agents and rituals (Phase 2)

### 9.1 `conventions.md` (the Routine's `agent_doc`)

Tells any desk agent session: where the timeline is and how a day reads; to read the last 30
days first and go further back only when asked or when a pattern needs it; to look for **lagged**
causes (the day before, the week before) and for **absence** (no workout in N days, a medication
missed); that `Check-in: none` is unknown, never fine; to cite the dates it used; to say when the
record is too thin to tell; never to diagnose or recommend treatment, and to say plainly when
something sounds like it needs a clinician; and never to pass health content to `remember`,
`note_today` or any tool that leaves the desk, nor to write it into `memory/`, which agents on
other computers read. When `routines/health/` exists, Reflect and Rebuild Memory never file health
into `memory/`; a durable health fact goes to `health/notes.md` instead, appended as one dated
line with its source, and walled by its path.

Whether or not the Routine is installed, no line a ritual writes under `memory/` carries a
`#health` tag, including a line that only talks about the feature (a project adding health
tags): the ritual writes "health tag" in words. The wall removes any tagged line (§10), so a
tagged memory line would vanish for bridge agents. Reflect states this as a ground rule (**No
health tag in memory, ever**); Rebuild Memory, Reading Week (`memory/inbox.md`), Refresh Inbox
Policy (`memory/work.md`), `conventions.md`, and the agent instructions that append to
`memory/inbox.md` (`AGENTS.md` rule 6, the hosted agent's `SYSTEM.md`) repeat it.

### 9.2 Health Check (ritual)

`health-check.md`: ask what the person is feeling (one `ask`), read the timeline as above, the
medications note and the latest exam sidecars, and answer in a few lines with the evidence. It
writes nothing unless the person asks to keep the answer, and then appends it under `## Health`
of today's note **below** the check-in lines as a `- Asked:` line. V60 (`v60-exam-fidelity.md`
§6) replaces "the latest exam sidecars" with the timeline's `## Latest exams` block, opening a
note only when a marker matters.

### 9.3 Import Exam (ritual)

`import-exam.md`: list files in `health/exams/` that no sidecar's `source:` names; for each, read
the PDF or image, and write the sidecar note (§6.5) next to it, named after the original. Values
it can't read are left out and listed at the end for the person to fill in. It never edits or
moves an original and never overwrites an existing sidecar. A test parses exactly the format the
ritual tells the agent to write. V60 (`v60-exam-fidelity.md` §4.1) adds a second reading of every
row, the count, a closing list of rows to look at, and a check of existing notes that changes
them only row by row with the person's yes.

### 9.4 Set Up Health (onboarding)

Three questions (`ask`): the bedtime hour; which symptoms and exposures to track (editing the
default lists); medications. Writes `check-in.md` and `medications.md`. Then it checks that the
vault's Wrap has the health step and, when it doesn't, says so in a sentence and points at
**rituals to update** (§8.3).

## 10. Privacy: the bridge wall

Applies to every agent that reaches the vault through `bridge_service` (V55), whatever its
harness. Implemented in one place (`thock-bridge` `rules.rs`, a `HealthWall`) and used by every
tool:

- **Paths:** `health/` and `routines/health/` don't exist to the bridge. `read` answers as for a
  missing note; `search` and `recent` never list them; `[[links]]` to them don't resolve.
- **Sections:** in any note, a `## Health` section (heading through the line before the next
  heading of the same or higher level) is removed before the note is returned, indexed for
  search, or snippeted.
- **Lines:** any line carrying `#health` or `#health/…` is removed the same way. In the Daily
  Closure, the `## Health tags` section is removed.
- **`tagged`** refuses the `health` tag (§5.4). **`remember`** and **`note_today`** refuse a line
  containing a health tag.
- **`context`** omits the Health Routine from its Routines list.
- The search index is built from walled text, so a health word can't be found by keyword even
  without its line being returned. The client's offline cache keeps only walled text: notes and
  the index are walled when kept and again when served (a copy kept before the wall may hold
  health lines), a walled path is never kept or served, and the first start after the upgrade
  drops cached `context` and searches, which can't be walled again from their rendered text.
- The wall is always on, whether or not the Routine is enabled: a disabled Routine leaves its
  files behind, and the Phase 1 `tagged` refusal was already unconditional. There is no setting
  to lower it in V59.
- **The wall fails closed.** It does not trust the Markdown parse the editor and the tag index
  use: what the parse can't see (a fence, an HTML comment, text taken for front matter) still
  counts.
  - A section starts at any line shaped like a heading (indented, quoted, in a list item, setext,
    inside a fence or a comment) whose text reads `Health` or `Health tags` (V26 key, any level),
    and at a heading the parse recognises that carries a health tag. It runs to the next heading
    the parse recognises at the same or a higher level, else to the end of the note.
  - A line that carries `#health` (or a tag below it) by the note's parse, read alone, or as
    bare text at a tag boundary (inside code too), or that links into a walled path (a reminder
    mirror line, an index link, a reference definition; percent-escapes and `..` folded, a link
    by name alone not resolved), is removed with its whole block: its list item with
    continuation lines and children (a later paragraph of a loose item takes the item), or its
    paragraph. A tagged child leaves its untagged parent; `Health.md` tells the person to tag
    the parent.
  - A note whose front matter `tags` (or `tag`) names `health` or a tag below it, as a scalar, a
    list, or a flow list over one or several lines, is walled whole: not indexed, and `read`
    answers as for a missing note, like a walled path.
  - A reminder whose home line is walled (in a Health section, a walled note, under `health/`)
    is mirrored into its day with `#health` after its words (once: a home line that already
    carries the tag isn't tagged again), so the copy is walled too.
  - Paths compare without case and without invisible characters, and `read` (tool and resource)
    resolves links inside the vault before deciding, so a link into `health/` answers as missing.
    A walled `read` answers with the missing-note sentence.
  - `memory/index.md` is walled in `context` and `memory_index` too. The search index walls each
    note inside `SearchIndex::upsert`, so search, `recent`, snippets and `[[link]]` resolution all
    see walled text.
  - `remember` and `note_today` refuse a health tag and any `<!--` or `-->` (a comment would hide
    the lines below it) through `check_fact`, which the client's dispatch also runs before queueing
    a write offline.
  - `tagged` also drops a line in a walled note (resolving links) or in a walled block of its
    note, judged against the text the index read (the open buffer when there is one); a note it
    can't read has its lines left out.
- **Tests:** one per tool, each with a note holding a `## Health` section, a tagged line in the
  journal, and a file under `health/`, asserting none of the three appears in the output; plus
  a search for a word that appears only in walled text returning nothing.

The desk's own agents (hosted and terminal) work in the vault folder and are not behind the wall.
Sync is end-to-end encrypted; the server sees paths (`health/log/2026-12.md`), never content.

## 11. The phone (Phase 3)

### 11.1 Bedtime notification

- One repeating local notification (`UNCalendarNotificationTrigger`, `repeats: true`) at
  `Bedtime` from the synced `health/check-in.md`, identifier `health:check-in`, category
  `thock.health` with actions **Nothing unusual** (background) and **Something…** (foreground).
  Rescheduled when the file changes; removed when the Routine is off in the phone's copy of
  the vault or `Bedtime: off`. The Routine is on when the vault's registry in `.thock/config.toml`
  lists it enabled (`[[routines.installed]]` with `id = "health"`), the desk's `health_enabled`
  rule; a Routine deactivated at the desk leaves its files behind, so they say nothing. Everything
  on the phone in §11 checks this.
- `ReminderSchedule.limit` drops from 64 to 63 while the health notification is scheduled.
- Permission is asked the first time the Routine is seen on the phone with a bedtime, with the
  same wording pattern as reminders, never at first launch.
- **Nothing unusual** writes the section with `Check-in: nothing unusual` and **no** `Had:` /
  `Took:` lines, then runs the Health import and one sync round, exactly like a reminder answer
  (`AppModel.answer`). The timeline shows such a day's exposures as not asked. Opening the app
  afterwards offers step 2 for that day once.
- Both answers are for the check-in day the notification rang for (`check_in_day` of its delivery
  time), however much later they come: *Nothing unusual* tapped on the lock screen the next
  morning answers the evening before, not the new day. When that day already has a check-in,
  *Nothing unusual* writes nothing and keeps it; a button on the lock screen never replaces what
  the person wrote. A delivered notification is withdrawn once its day has a check-in or has
  passed (04:00 the next morning, as the desk puts its prompt away), the next time the phone
  looks (on foreground, after a sync).
- **Something…** and tapping the notification open the check-in sheet for that day.
- The notification fires even when the desk already answered and the phone hasn't synced; the
  sheet then opens pre-filled once it has. Latest answer wins (decision 2).

### 11.2 The check-in sheet

A new `AppSheet` case: the same two steps and note as the desk, rendered from the phone's copy of
`check-in.md` and `medications.md`, reachable from the notification, a row on the Today canvas
(shown from `Bedtime` until answered, and for the missed day once), and an App Intent
(`HealthCheckInIntent`, added to `ThockShortcuts`).

- The missed day's row shows through the next check-in day until it is opened or put away (the
  row's *Not now*), then never again for that day; a day before the Routine first appeared on
  this phone is never offered. Like the desk's offer, it is kept on the device, not in the vault.

- The write is a `replace_section` of `## Health` in the day's note, or an `append` of the whole
  section when the note has none (creating the note from its template, as `keptAnswer` does).
  Built in `PhoneWrites` from the shared builder's output; both shapes get hand fixtures in
  `thock-sync-core` and pass on both sides: `fixtures/v1/replace_section/hand-health-check-in-*`
  (a current base, and a stale base ending in `kept_both`) and
  `fixtures/v1/append/hand-health-check-in-*` (a section added to an existing note, a note made
  from its template, the anchored fallback, and an append from a phone that hadn't seen the
  desk's answer landing below it).
- V33 §14 gains rows for `daily/<day>.md` under `## Health` and `health/log/YYYY-MM.md`.
- Before 04:00 "today" is the previous day, as on the desk, and a bedtime before 04:00 belongs to
  the evening before (`bedtime_on`): the notification and the Today row use the same rule.

### 11.3 Apple Health import

- Capability: HealthKit (read only) with background delivery
  (`com.apple.developer.healthkit.background-delivery`), `NSHealthShareUsageDescription`. Types:
  sleep analysis, workouts, resting heart rate, HRV (SDNN), step count, active energy.
- Authorization is requested from the check-in sheet's footer ("Add sleep and exercise from
  Health") and from the You screen, never on launch. Denied or unavailable (iPad, no Health) is
  an empty state, never an error.
- **When:** when Health wakes the app, on app foreground, and after any check-in answer. Real use
  showed why the first matters: with only the other two, the log was written at the evening
  check-in, so a morning question ("I'm slow today, why?") couldn't see the night before.
  - **Background delivery.** An `HKObserverQuery` and `enableBackgroundDelivery` for sleep analysis
    and workouts, `.immediate` (falling back to `.hourly` where iOS refuses it). Vitals have no
    observer of their own: every wake runs the whole import below, which reads them too.
  - **On and off.** Observing is wanted when the Routine is on, the person has already been through
    the Health sheet, Health is on the device and the phone isn't lapsed. A wake never asks for
    permission. The phone keeps its last decision on the device (a yes or a no, nothing from
    Health). At every launch, foreground or background, `didFinishLaunching` runs the observer
    queries synchronously when the last decision was yes, because iOS hands a wake only to an
    observer the running launch has started. Once the notebook opens (no network on that path, under
    background time), the phone confirms or undoes that. After that it checks again after every
    change to the notebook and every change of sync state (with the alerts, as the bedtime
    notification is checked).
  - **Turning off.** Observing stops, with `disableAllBackgroundDelivery` since iOS keeps background
    delivery across launches, when the Routine goes off in the phone's copy, when the phone lapses,
    when it is unpaired or revoked at the desk, and at a launch whose notebook says it isn't wanted.
    A launch whose notebook can't be opened (its store is locked before the phone's first unlock)
    decides nothing and leaves iOS's registration as it was. Decisions run one after another and
    the last one wins. A start or stop that fails is logged and left undecided, so the next check
    tries again in either direction.
  - **A wake** opens the notebook without UI and runs the import, all under one background task.
    When the import queued something, or writes are waiting, it does one sync round (V50 §6.2's
    `syncInBackground`, as a notification's answer does). Otherwise it lets the feed go and ends
    without a round. The observer's completion handler is called once, always: when the wake ends
    (including on failure or with nothing to write), or at 25 seconds if the wake is still running
    (V50's push deadline). In that case the work goes on under its background task. Wakes run one
    at a time. HealthKit calls each observer once when it starts, so a launch runs three imports:
    the foreground's and one wake per observer. Only the first can find anything new, and the
    others spend no round.
  - **A night the watch is still handing over** is written as it stands (no settle time for sleep).
    The import that sees the rest writes a corrected line under the same marker (§6.4), which the
    timeline reads as the night. A watch that hands a night over in several batches can give one
    line per batch, the last one right. Nothing schedules that later import: it is the next wake or
    the next foreground. There is no timer and no BGTaskScheduler, because V50 gives no hook for
    scheduled work (its §3 and D2). Until then the last line can be a partial night, so a short
    night read in the morning may be the start of one still coming in.
  - **The start of a night before midnight waits.** A session that began after noon and ended the
    same day less than an hour ago is not written yet. It may still run past midnight, which would
    move it to the next day's marker and leave the short line as this day's night for good (the
    bedtime check-in imports at exactly that moment). These are written at once: a night that began
    the day before or after midnight, a morning nap, and a day sleeper's sleep, since none can still
    reach the next midnight. An afternoon nap is written an hour after it ends. The hour is a
    limit, not a guarantee (§12).
  - **A session ending well after the phone's clock** (more than five minutes) is not written: that
    is a bedtime some app planned into Health, not a watch a minute ahead.
- **What:** everything since the cursor, at most 30 days back on first run (and the evening
  before, for a night that began then). Each run reads from the day before the cursor's day, and
  sleep and workouts also from what Health received since the last run whatever day it is about
  (HealthKit's anchored queries, kept in the phone's store, always asked from the first run's
  30-day start), so a device that hands Health its data days late still comes in. Every wake day
  such a late sample touches is rebuilt whole, so a nap handed over late competes with that day's
  night instead of replacing it:
  - one `sleep` line per night Health has, built from the main in-bed/asleep session for the
    night (samples merged across sources, the longest sleep period ending that day). Samples less
    than an hour apart are one session; the session with the most time asleep (any asleep stage,
    overlaps counted once; in bed less awake when Health has no asleep samples) wins its wake
    day. A night is written as it stands, however recently it ended, and a later import corrects
    it. The exceptions are a session that began after noon and ended the same day less than an
    hour ago, which waits, and one ending more than five minutes after the phone's clock (above);
  - one `workout` line per workout sample that ended, its minutes the time worked out (pauses
    left out; end minus start when Health records no duration);
  - one `vitals` line per **completed** day (never today), read once the day ended two hours
    ago so the watch's last hours are in.
- **Dedup:** the cursor, the anchors, and for each marker a hash of the last record queued for it
  are kept in the phone's store. The hash is of the record's instants and values (start and end as
  absolute times, the minutes, the figures), never of the formatted line, which depends on the
  phone's time zone. A record that is what was last queued, under its marker or under another (a
  zone change can move a wake day across midnight), is not written again; a record that changed (a
  night that went on, a day whose steps grew after it was read) is written as a new line with the
  same marker, which the timeline reads as the record (§6.4). The cursor, the anchors and the markers move only after the writes are queued; a run cut
  short after queueing writes nothing twice, since a line already in the phone's copy is a no-op.
  Markers are kept for every record from the first run's start on, since the anchored queries
  can bring back any of them; a marker is forgotten only once it is 60 days older than that.
- HealthKit never says whether reading was allowed, so the phone imports once the person has been
  through iOS's Health sheet from Thock; a denied read finds nothing. Like everything in V59, the
  import runs only with the Routine on the phone (G6).
- **Write:** `append` with `heading: null`, no `blank_line_before`, `create_from_template: true`, to
  `health/log/YYYY-MM.md`. The desk seeds a missing file with its `# Health log YYYY-MM` title
  line (`health_log_seed`, used by the write applier as a daily note's template is). A line
  already there is a no-op. The line format is the shared one (§6.4). Hand fixtures:
  `fixtures/v1/append/hand-health-log-*.json`.
- Writes reach disk when the desk next drains the queue (V34 API §10.4); the phone's own copy and
  its Ask see them at once.
- The HealthKit reads and the observing sit behind a protocol (`HealthSource`, with
  `startObserving`, `enableBackgroundDelivery` and `stopObserving`) so `ThockKit` tests run with a
  fake store. `HealthDelivery` decides when to observe and runs the wakes.

### 11.4 Ask on the phone

No change to code paths: `health/timeline/*.md` and `routines/health/conventions.md` sync as
text. The Ask system prompt includes the conventions file when the Routine is on (§11.1).

## 12. Edge cases

- **Routine enabled, files deleted by hand:** every reader treats a missing file as empty. The
  check-in with no lists still asks the first question and takes a note.
- **A label renamed in `check-in.md`:** old entries keep the old key; the timeline shows keys as
  written. No migration.
- **Two symptoms with the same key:** the second is dropped from the sheet.
- **The daily note has a hand-written `## Health`:** it is the check-in's section; unknown lines
  in it are preserved by the desk and phone builders as one block below the known ones (`Asked:`
  lines too), paragraphs and blank lines as written (§6.3). A hand-written section with no
  `Answered:` line takes an answer the phone appended without seeing it as unknown lines, a known
  choice: without an `Answered:` there is no first answer to tell apart from the second.
- **Check-in after midnight:** see the 04:00 rule (§8.1).
- **Time zone change:** records keep the local wall-clock time they were written with. The phone
  doesn't write a sleep or workout record again in the new zone's clock (§11.3). A day's vitals
  still inside the re-read window are summed over the new zone's day, so they may get a new line
  there. Two different nights can share a wake day across zones (one ended in the old zone's
  morning, the next in the new zone's): both lines stay in the log, and the timeline reads the
  later.
- **An evening partial left in Health over an hour before an import** (a tracker that hands over
  in bursts: 22:30 to 22:55, imported at 23:58) is written as that day's night and never taken
  back once the night runs past midnight, a known limit. The hour's hold-back (§11.3) only narrows
  it, since the log has no way to take a line back.
- **A Health record that returns to an earlier value** (steps 8000, then 9000, then 8000 again; a
  night whose source's samples were added, then deleted) keeps its last different line (9000) in
  the log, a known limit: the phone appends the third line, but a line already in the file is a
  no-op under V34's append rule. Writing nights as they stand makes intermediate states, so this
  is a little likelier for nights than before. It is still rare.
- **Phone answers for a day whose note the desk has not created:** the append creates it from the
  template (V33 §14 create-if-missing).
- **Health wakes the app while the phone is locked:** HealthKit's data can't be read while the
  phone is locked, so the import fails and is logged, and the observer is still answered. Such a
  wake writes nothing. Nothing retries it: the night comes in at the next wake (a new sample of
  either type) or the next time Thock is opened. The cursor, the anchors and the markers have not
  moved, so nothing is lost or written twice.
- **Before the phone's first unlock after a restart:** neither Thock's store nor the remembered
  decision can be read. The phone recognizes this case as protected data unavailable with nothing
  stored under the key. A phone locked later still reads its yes or no and follows it. A background
  launch before the first unlock then starts the observer queries anyway, so a wake that launched
  it is answered. That wake imports nothing, since the store is locked. The launch
  decides nothing else and leaves iOS's registration as it was (§11.3). The process doesn't keep
  that failed opening: opening Thock later opens the notebook again.
- **Background App Refresh off, Low Power Mode, or the app swiped away:** iOS may hold Health's
  wakes back or not deliver them (V50 §3). The import on foreground is the backstop, as before.
- **Health log over 2 MB:** impossible in practice at ~100 bytes a line and a file per month.
- **A folder hidden by the person's own ignore file:** the tag index reads only what the
  worktree lists (§5.3), so a vault kept in the person's own repository that ignores a folder
  (`health/`, `private/`, to keep it off a remote) has no tags indexed from it, and the timeline
  shows nothing from there. Thock writes no ignore files itself. `search` through the bridge
  walks the disk and can still find such a note; the wall (§10) applies to it separately.
- **Tag service and timeline on a vault with thousands of notes:** first scan runs in the
  background; the timeline is written when it finishes.

## 13. Phases and acceptance

Each phase is done when every item below is implemented, tested and reviewed. The next phase
doesn't start before that.

**Phase 1: tags and index**
- [x] Tag grammar in `thock-sync-core` with `tags.json` fixtures (§5.1)
- [x] Tag highlighting in the editor (§5.2)
- [x] Tag service with scan cache, date rule, `RebuildTags`, change event (§5.3)
- [x] Bridge `tagged` tool, `thock-bridge tagged` CLI, hosted `tagged` tool (§5.4)
- [x] Health tag refusal in the bridge `tagged` tool (§5.4, §10)

**Phase 2: the Routine on the desk**
- [x] Routine in the catalog with manifest, docs, three skills, scaffold (§6)
- [x] `health.rs` in `thock-sync-core`: check-in definition, medications, `## Health` section,
      log lines; fixtures for each (§6.1–§6.4)
- [x] Health timeline with rebuild action (§7)
- [x] Check-in sheet with keystroke tests, including vim motions (§8.1)
- [x] `ToggleHealthTag` with keymaps on macOS and Linux (§8.2)
- [x] Wrap and Week Review sections; a test parsing what Wrap is told to write (§8.3)
- [x] Bedtime prompt and missed-day offer (§8.4)
- [x] `conventions.md`, Health Check, Import Exam (with its format test), Set Up Health (§9)
- [x] The bridge wall with a test per tool (§10)

**Phase 3: the phone**
- [x] Swift ports of the tag and health grammars passing the shared fixtures
- [x] Bedtime notification with its category and the 63 limit (§11.1)
- [x] Check-in sheet, Today row, App Intent; `replace_section` and `append` fixtures (§11.2)
- [x] HealthKit capability, authorization, import with cursor and dedup behind a protocol (§11.3)
- [x] Background delivery: observers on with the Routine and the Health sheet, a wake that imports,
      syncs and always answers (§11.3); ThockKit tests pass, in TestFlight build 30; the wake was
      checked on a real phone (2026-12-15)
- [x] Ask includes the conventions (§11.4)
- [x] V33 §14 rows; `script/test` and `script/smoke` pass; TestFlight build uploaded (build 29,
      2026-12-11; build 30, 2026-12-14, adds Health background delivery and the fixes found in use)

**Found in use (2026-12-14)**

The first days in a real vault showed three gaps, fixed on this branch:

- The timeline listed two `Tagged:` lines the person never wrote: a wrapped example sentence in
  the Routine's own `Health.md` and a `memory/projects/` line that mentioned the tag. The
  timeline now takes tagged lines only from the person's notes (§7), and `Health.md` shows its
  example in a code block; a test checks that no shipped asset carries a health tag outside code.
- That memory line was walled from bridge agents, as designed. The cause was a ritual writing the
  tag into `memory/`; the memory-writing rituals now write "health tag" in words (§9.1).
- Wrap never tagged: the vault's Wrap was edited, so V29 had staged the health step under
  `.thock/pending/`, and the rail's "rituals to update" row offered it, but nothing pointed at it
  when Health was enabled. Enabling Health now re-offers the health-aware rituals and Set Up Health
  says when Wrap has no health step (§8.3, §9.4).

## 14. Follow-ups

- OS notification on the macOS desk once V35 ships (the code path exists from Phase 2).
- A tags panel and tagging from the phone, when a second domain uses tags.
- Exam capture from the phone's camera.
- Proactive patterns, if the Health Check ritual proves it can be trusted.
- A bridge setting to let a chosen agent through the wall.
