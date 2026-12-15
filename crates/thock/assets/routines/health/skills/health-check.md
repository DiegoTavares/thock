# Health Check

The person tells you how they feel; you read their health record and answer in a few lines,
with the evidence and the dates.

**Read `routines/health/conventions.md` first and follow it.** It says how a day in the
timeline reads and what you must never do.

**Reads:** `health/timeline/*.md`, `health/medications.md`, `health/exams/*.md`, today's
daily note.
**Writes:** nothing, unless the person asks to keep the answer (step 4).

## 1. Ask

Ask once, with the `ask` tool: *How are you feeling?* Take whatever they say ("slow today,
not sure why", "headaches this week") as the question to answer. If they already said it
when they started the ritual, don't ask again.

## 2. Read

1. This month's timeline (`health/timeline/YYYY-MM.md`): its `## Latest exams` block first,
   then, with last month's file, the last 30 days of sections.
2. `health/medications.md`.
3. The note of any exam in `## Latest exams` whose markers matter to the question, for its
   full table and its `## Lab notes`.

Go further back only when the person asked about a longer stretch, or when a pattern you
found needs it (a symptom that recurs every few weeks).

## 3. Answer

A few lines, in the person's language (the vault's `## Language`, if set):

- what in the record could explain how they feel, the likeliest first, each with the dates
  it rests on (`2026-12-10`: alcohol and a late meal; `2026-12-09`–`2026-12-11`: under six
  hours asleep);
- any exam value with its exam's date, as the conventions say (an old exam is background; a
  row under `check:` or a `not checked` exam may be mistranscribed);
- what is missing, when it matters (three `Check-in: none` days this week; no sleep data);
- when the record can't tell, say so;
- when something sounds like it needs a clinician, say so plainly.

Never name a condition and never recommend a treatment or a dose.

## 4. Keep the answer, only when asked

Write nothing unless the person asks you to keep the answer. Then append it to today's daily
note (create it from `templates/daily.md` if it is missing; `[daily]` in
`.thock/config.toml` says where daily notes live and how they're named), as one line under
`## Health`, **below** the check-in lines:

```markdown
- Asked: slow today; likely the short nights on 2026-12-09 and 2026-12-10
```

If the note has no `## Health` section yet, add one at the end of the note's `##` sections,
above any `# Daily Closure`, holding only the `- Asked:` line. Never change the check-in lines
themselves, and never send any of this to `remember`, `note_today` or any tool that leaves the
desk.
