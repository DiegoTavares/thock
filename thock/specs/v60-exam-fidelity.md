# Thock V60 - Exams an agent can trust and find

**Status:** Draft
**Owner:** Diego · **Date:** 2026-12-14
**Companion docs:** `v59-health-routine.md` §6.5 (the exam note), §7 (the health timeline), §9.1
(`conventions.md`), §9.3 (Import Exam), §10 (the bridge wall)

---

## 1. Summary

V59 lets the person drop an exam in `health/exams/` and run Import Exam, which writes a note with
the values. The first real import (one PDF holding two reports) showed five gaps. The examples
below use made-up values:

1. **Three rows were wrong and nothing said so.** The last rows of a blood panel were shifted by
   one: a marker carried its neighbour's value and unit and was left with no range. A wrong lab value is worse than a
   missing one.
2. **The exam can't be found.** `conventions.md` starts an agent on the last 30 days of the
   timeline; a panel from two years ago sits in that month's timeline file, where nobody looks.
3. **Nothing says how old an exam is.** A two-year-old value reads like a current one.
4. **A value on the edge of its range is silent.** A ferritin of 30 with a range of 30–400 has no flag,
   which is correct, and is still what the person wants to see.
5. **The lab's comments are dropped.** A sentence the lab prints under a value ("borderline,
   deficiency is possible") is part of the result.

V60 closes them: Import Exam checks its own transcription and Thock checks what it can by rule;
the current month's timeline opens with the latest exam of each kind and its age; values at a
limit are listed; comments are kept under the table.

## 2. Goals and non-goals

- **G1: No silent wrong value.** Every row is read twice from the original, and a row Thock can
  prove inconsistent is marked in the timeline until someone fixes it.
- **G2: One place to look.** An agent that reads this month's timeline sees every kind of exam the
  person has, its date, its age and what stood out.
- **G3: Plain files.** The exam note stays a Markdown table anyone can edit. No new store.
- **G4: Nothing leaves the desk.** Everything here lives under `health/`, already behind the wall
  (V59 §10). Originals still never sync.

Non-goals: guaranteeing the transcription (the person's check is the last one, and the ritual says
so); trends across exams; unit conversion; reference ranges Thock knows by itself; capturing an
exam from the phone.

## 3. The exam note

V59 §6.5 with three additions. A note written before V60 stays valid.

```markdown
---
date: 2026-10-14
kind: blood
lab: Example Labs
source: 2026-10 reports.pdf
checked: 2026-10-20
---
# Blood panel, 2026-10-14

| Marker | Value | Unit | Range | Flag |
| --- | --- | --- | --- | --- |
| Vitamin D (25-OH) | 48 | nmol/L | 75–250 | low |
| Ferritin | 30 | µg/L | 30–400 | |
| Vitamin B12 | 190 | pmol/L | 153–655 | |

## Lab notes

- Sample: 12 hours after a meal
- Vitamin B12: 150-220 pmol/L Borderline, deficiency is possible.
```

- **`checked:`** is the day the rows were last compared with the original (§4). Absent means
  never. The person may set it by hand after their own check.
- **`## Lab notes`** holds the lab's comments, one list item each: `- <Marker as in the table>:
  <the lab's words>` for a comment printed under a marker, and `- <label>: <words>` for one about
  the whole sample. The words are the lab's, copied, with line breaks joined; nothing is
  summarised or added. Citations and the report's boilerplate footer are left out. The section is
  omitted when there are none. Thock doesn't parse it; Health Check reads it with the table.
- **Several reports in one original.** One note per report, each with the same `source:`. A note
  is then named `<date> <exam name>.md` instead of after the original. An original counts as
  imported when at least one note names it; Import Exam says how many reports it found in it.

### 3.1 The range grammar

`parse_exam` (`health_timeline.rs`) learns to read `Value` and `Range` so Thock can compare them.
Anything outside this grammar is kept as text and never compared.

- **Value:** a decimal number (`48`, `7.5`, `0.25`), with `.` as the decimal mark and no
  thousands separator. A leading `<` or `>` (`<0.5`) or any other text (`negative`) is not a
  number.
- **Range:** `a–b` (en dash or hyphen, both ends inclusive), or one bound: `<x`, `>x`, `≤x`, `≥x`
  (`<=` and `>=` read the same). Commas inside a number are dropped (`<100,000`).
- **Outside:** a numeric value below `a` or above `b`, or failing a one-sided bound.
- **At a limit:** a numeric value equal to `a` or `b`, or equal to the bound of `≤x` / `≥x`.
  Equality is on the written decimals (`30` equals `30.0`). A strict bound (`<x`, `>x`) has no
  limit to sit on.

## 4. Checking the transcription

### 4.1 In the ritual

`import-exam.md` gains a step between writing and answering, and can be run on notes that exist:

- **Second reading.** After the note is written, open the original again and read it from the
  last marker to the first. For each row compare the marker's value, unit and range **together**
  with what the note has. A shift by one row shows as a unit or a range that belongs to the
  neighbouring marker. Fix what differs, then write `checked:` with today's date.
- **Count.** The number of rows in the note equals the number of markers read in the original;
  say both numbers.
- **What to eyeball.** End the answer with, per exam: the row count; every flagged row; every row
  with a value and no range; every row whose value isn't a number; every marker left out because
  it couldn't be read (V59's rule, unchanged). One line each, so the person's own check takes a
  minute.
- **Notes that exist.** A note with no `checked:` is offered a check on the next run. The ritual
  reads the original, lists each row that differs as *note says → original says*, and changes the
  note only after the person says yes: it may hold their edits. With a yes it corrects those rows
  and writes `checked:`. With no original on this computer, it says the note can't be checked.

The "created only, never overwritten" rule of V59 §9.3 becomes: a new note is created only; an
existing note changes only in this check, row by row, with the person's yes.

### 4.2 By rule

`parse_exam` compares each row with §3.1 and keeps what it finds for the timeline (§5):

- **Flag disagrees with the numbers:** `Flag` is empty and the value is outside its range, or
  `Flag` is `low`/`high` and the value is inside it or on the wrong side.
- **A number with a unit and no range, in a table where most rows have one.** "Most" is more than
  half of the numeric rows. One such row is the shape a shifted row leaves behind.

These rows are **doubtful**. Thock never changes the note; it says so where the exam is shown. A
row that is right as written (a lab that flags inside its own range) is silenced by the person
adding the word `ok` to the row's `Flag` cell: `high ok` or `ok`.

## 5. The timeline

### 5.1 Latest exams

The current month's file (and only it) opens with a block, after the title and before the first
day:

```markdown
## Latest exams

- Blood panel, 2026-10-14 (2 months ago) · low: Vitamin D (25-OH) 48 nmol/L · at limit:
  Ferritin 30 µg/L · [[health/exams/2026-10-14 blood panel]]
- Eye exam, 2024-03-02 (2 years 9 months ago) · not checked · [[health/exams/2024-03-02 eye exam]]
```

- One line per `kind:`, the newest note of that kind, newest first. It is written on one line;
  the example wraps for the page.
- **Age** is whole years and months between the exam's date and the check-in day: `today`,
  `N days ago` under a month, `N months ago` under a year, then `N years` or `N years M months
  ago`. It moves with the day roll-over the timeline already watches.
- `low:` and `high:` as in V59 §7. `at limit:` lists rows at a limit (§3.1) that have no flag.
  `check:` lists doubtful rows (§4.2) by marker name, and `not checked` is added before the link
  when the note has no `checked:`.
- The block is omitted when there are no exam notes. When the month turns, last month's file is
  written once more without it.
- The heading is not a day, so nothing that reads days (the fill of `Check-in: none`, the first
  day) sees it. Timeline files stay out of the tag index.

### 5.2 The day's `Exam:` line

The line on the exam's own day (V59 §7) gains the same `at limit:`, `check:` and `not checked`
parts, in that order after the flags. No age: the day is the heading.

## 6. Conventions and Health Check

`conventions.md`:

- "How a day reads" documents `## Latest exams`, `at limit:`, `check:` and `not checked`.
- "How to reason" gains:
  - Read `## Latest exams` with the last 30 days; open an exam's note for its full table and
    its `## Lab notes` when a marker matters to the question.
  - **Always give an exam's date with any value from it.** An exam older than 12 months is
    background: say it may no longer hold, and don't explain this week with it alone.
  - A row under `check:`, or an exam marked `not checked`, may be mistranscribed: say so and
    don't build on it.
  - `at limit` is inside the lab's range. Report it as "at the edge of the range", never as
    abnormal.

`health-check.md` reads the block first where it read "the latest exam sidecars".

`Health.md` gets a short paragraph on checking an import and on `ok`.

## 7. Edge cases

- **Two notes of one kind on the same date:** both are listed, in path order.
- **A note with no `kind:`:** listed under its title, as its own kind.
- **A date in the future:** shown with no age.
- **A range written as text** ("negative", "see comment"): never compared, never doubtful.
- **Equal bounds or `a` above `b`:** the range is not read.
- **A person's hand-written exam note:** treated the same; `not checked` shows until they add
  `checked:`.
- **The original is gone:** the note stays; the ritual can't check it and says so once.

## 8. Tests

- `parse_exam`: vectors for the range grammar (each form, commas, `<=`, a value with `<`),
  outside, at a limit on either end, and both doubtful rules, including the half threshold and
  `ok`.
- Timeline: the block's order, one per kind, each age form, omitted when empty, absent from last
  month's file after the month turns; the day line's new parts; a pre-V60 note renders as before
  plus `not checked`.
- `import-exam.md`: the existing format test parses the new example (front matter with
  `checked:`, a `## Lab notes` section, two notes sharing a `source:`), and a test pins that the
  ritual's text keeps the second reading, the count and the yes-before-change rule.
- The real case as a fixture with made-up names: a table whose last three rows are shifted by one
  yields `check:` for the row left with a unit and no range.

## 9. Plan

One phase, desk only (the phone gets the new timeline and conventions through sync and needs no
code).

- [ ] Range grammar, at-limit and doubtful rows in `parse_exam` (§3.1, §4.2)
- [ ] `## Latest exams` and the day line's new parts (§5)
- [ ] `import-exam.md`: second reading, count, what to eyeball, checking notes that exist,
      `## Lab notes`, several reports in one original (§3, §4.1)
- [ ] `conventions.md`, `health-check.md`, `Health.md` (§6)
- [ ] V59 §6.5, §7 and §9.3 point here; VISION.md §12 when shipped

## 10. Open questions

- Should a doubtful row also hold back the `high:`/`low:` it carries, or show both? This draft
  shows both.
- `at limit` is exact equality. A band (within 2% of a bound) would also catch a value just
  inside its range; it would also make noise on every panel.
