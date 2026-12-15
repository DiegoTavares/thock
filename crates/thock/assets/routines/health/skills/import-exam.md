# Import Exam

Transcribe the exam results dropped in `health/exams/` into notes Thock can read: one note
per report, next to its original. Then read every row again against the original, because a
wrong value is worse than a missing one.

**Reads:** every file in `health/exams/`.
**Writes:** new notes in `health/exams/`. An existing note changes only in step 5, row by row,
after the person says yes.

## 1. Find the new originals

List the files directly in `health/exams/`. An **original** is any file that isn't a `.md`
note. Read the front matter of every `.md` note there; an original is already imported when
at least one note's `source:` names its file name exactly. Import the rest.

Note also every note with no `checked:` in its front matter: step 5 offers to check them.

**Finish an interrupted import.** Step 3 writes every report's note before any is checked, so
an original named only by notes with no `checked:` may come from a run that stopped part way.
Open each such original now, whatever the person later answers in step 5 (reading an original
changes nothing), and count its reports. Import, as in steps 2 to 4, every report with no
note of its kind and date.

If there is nothing new and every note has `checked:`, say so in one line and stop.

## 2. Read each original

Open the PDF or the image and read it. One original can hold several reports (a blood panel
and a urine test printed together); each report becomes its own note. For each report find
the date the sample was taken or the exam was done (not the date the report was printed, when
both appear), the kind of exam, the lab or clinic, every marker with its value, unit and
reference range, and the lab's comments.

## 3. Write the note

Name the note after the original, with `.md` in place of its extension:
`2026-10-14 blood panel.pdf` → `2026-10-14 blood panel.md`. When the original holds several
reports, name each note `<date> <exam name in lowercase>.md` instead, and give every one the
same `source:`: `2026-10 reports.pdf` → `2026-10-14 blood panel.md` and
`2026-10-14 urinalysis.md`. Write the notes for every report of an original before you move
on to step 4. If a note with that name already exists, don't touch it; tell the person.

Write exactly this shape (`checked:` is added in step 4; it is shown here as the note ends up):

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
- Vitamin B12: 140-210 pmol/L Low normal, a repeat test may help.
```

The second report of the same original:

```markdown
---
date: 2026-10-14
kind: urine
lab: Example Labs
source: 2026-10 reports.pdf
checked: 2026-10-20
---
# Urinalysis, 2026-10-14

| Marker | Value | Unit | Range | Flag |
| --- | --- | --- | --- | --- |
| pH | 6.0 | | 5.0–8.0 | |
| Protein | negative | | negative | |
```

- `date:` is `YYYY-MM-DD`. `kind:` is one lowercase word or hyphenated words: `blood`,
  `urine`, `imaging`, `ecg`, `vision`, … `lab:` is omitted when the report doesn't name one.
  `source:` is the original's file name, exactly.
- The title is `# <exam name>, YYYY-MM-DD`: the exam's name, a comma, a space, and the same date
  as `date:` (`# Blood panel, 2026-10-14`). The timeline shows the name without the date.
- One row per marker, in the report's order, with the marker's name as printed. `Flag` is
  `low` or `high` when the report flags the value or it is outside the range, and empty
  otherwise. Leave `Unit` or `Range` empty when the report has none. Never put a `|` inside
  a cell.
- Write every number, in `Value` and at both ends of a range, with `.` as the decimal mark and
  no thousands separator: `7,5` is written `7.5`, `3,5–5,1` is written `3.5–5.1`, and `1.200`
  meaning twelve hundred is written `1200`. Write a range as `75–250`, `<5`, `≤5`, `>60` or
  `≥60`, so Thock can compare the two. Anything else (`<0.5`, `negative`, `see comment`) is
  written as printed. When you can't tell whether a mark is a decimal mark or a thousands
  separator, read the other values on the report; if they don't settle it, write the cell as
  printed and list it at the end of your answer.
- `## Lab notes` holds the lab's comments, one list item each: `- <marker as in the table>:
  <the lab's words>` for a comment printed under a marker, and `- <label>: <words>` for one
  about the whole sample. Copy the lab's words, joining their line breaks; never summarise or
  add to them. Leave out citations and the report's boilerplate footer. Omit the section when
  there are no comments.
- **Leave out what you can't read.** A value you can't read with confidence is left out of the
  table: never guess a number. List those markers at the end of your answer, per exam, so the
  person can fill them in.

## 4. Read it again

**Second reading.** After the note is written, open the original again and read it from the
last marker to the first. For each row compare the marker's value, unit and range
**together** with what the note has: a row shifted by one shows as a unit or a range that
belongs to the neighbouring marker. Fix what differs, then add `checked:` with today's date
to the front matter.

**Count.** The number of rows in the note must equal the number of markers you read in the
original, less the ones you left out because you couldn't read them. Say both numbers.

## 5. Check the notes that exist

For each note with no `checked:`, offer the person a check. With a yes, read its original and
list every row that differs as *note says → original says*. A marker the original has and the
note doesn't, and a row the note has and the original doesn't, are listed the same way. The
note may hold the person's own edits, so **change it only after the person says yes** to that
list: then correct those rows, one by one, and add `checked:` with today's date. Change
nothing else in the note. **When no row differs, say so and add `checked:`**: the yes to the
check covers it.

When the original isn't on this computer, say that the note can't be checked, and that the
person can add `checked:` with the date of their own check to stop this offer.

## 6. Answer

Say how many reports you found in each original and which notes you wrote. Then end with
what the person should look at, per exam, one line each, so their own check takes a minute:

- the row count (rows in the note, markers in the original);
- every flagged row;
- every row with a value and no range;
- every row whose value isn't a number;
- every marker left out because it couldn't be read.

Your reading can still be wrong: the person's own check against the original is the last one.

Never edit, rename or move an original. Exam originals stay on this computer; only the
notes sync.
