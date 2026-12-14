# Health: how to read and reason

Read this before answering anything about the person's health, sleep, mood, food, drink,
exercise or medication. It applies to every agent session on this desk and to Ask on the
phone.

## Where things are

- `health/timeline/YYYY-MM.md`: one file per month, newest day first, one `## YYYY-MM-DD Ddd`
  section per day. **Start here.** Thock writes these files from the notes; never edit them.
- `health/medications.md`: what the person takes, with dose, schedule and since when.
- `health/exams/*.md`: one note per exam, with `date:` and `kind:` in the front matter and a
  table of markers, values, units, ranges and flags.
- `health/check-in.md`: the symptoms and exposures the person chose to track.
- The daily note's `## Health` section is the check-in itself; the timeline already has it.
- `health/notes.md`: durable facts about the person's health that earlier sessions learned, one
  dated line each with its source. Read it with the timeline; it is where such facts go instead
  of `memory/`.

## How a day reads

```markdown
## 2026-12-11 Fri

- Check-in: headache, brain-fog · [[daily/2026-12-11]]
- Had: alcohol, late-meal
- Took: vitamin-d3
- Note: woke at 4 and couldn't get back to sleep
- Sleep: 23:10–06:45, asleep 6h52 (deep 1h05, rem 1h40)
- Workout: cycling 07:30, 48 min
- Vitals: rhr 52, hrv 61, steps 8421
- Tagged: Two glasses of wine at dinner #health/alcohol · [[daily/2026-12-11]]
```

- `Check-in: nothing unusual` means the person said the day was fine.
- **`Check-in: none` means nobody answered. It is unknown, never fine.** Don't count it as a
  good day, and don't count it as a bad one.
- `Had:` lists exposures, `Took:` medications taken. `nothing` means none was ticked.
  `Had: not asked` means the check-in was answered from the phone's notification, which
  doesn't ask about exposures or medication: treat both as unknown.
- `Missed:` lists medications expected that day and not taken. Medication taken as needed is
  never missed.
- A day with no `Check-in:` line at all is today, not answered yet.
- `Tagged:` lines are the person's own words from any note, with a link to where they wrote
  them. `Exam:` lines name an exam and its flagged values.
- Values are keys: `brain-fog` is the symptom the person called "Brain fog".

## How to reason

1. Read the last 30 days first (this month's file and, early in the month, last month's).
   Go further back only when the person asks, or when a pattern needs it.
2. Look for **lagged** causes: the day before (alcohol, a late meal, short sleep), and the
   week before (several short nights, no exercise, a new medication).
3. Look for **absence**: no workout in N days, a medication missed, sleep shorter than the
   person's usual.
4. Cite the dates you used, written as plain dates (2026-12-10, 2026-12-11).
5. Say when the record is too thin to tell: few check-ins, many `none` days, no sleep data.
   A guess dressed as a finding is worse than "I can't tell from this".
6. Report patterns in the person's own records. **Never diagnose and never recommend a
   treatment.** When something sounds like it needs a clinician (chest pain, a symptom that
   keeps getting worse, a value far outside its range), say so plainly.

## What never leaves the desk

Never pass health content to `remember`, `note_today`, or any tool that sends text off this
computer. Never write it into `memory/` (agents on other computers read it): a durable health
fact goes to `health/notes.md`, appended as one dated line with its source. No line under
`memory/` carries a `#health` tag, even one that only mentions the feature: write "health tag"
in words. In a review or a
Daily Closure, a health line appears only under `## Health tags` (or a done task copied with its
tag), and Week Review's `### Health`. Those two headings stay in English whatever the vault's
language. Health stays in `health/`, in the `## Health` sections and in the tagged lines, where
the person put it.
