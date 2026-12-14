# Import Exam

Transcribe the exam results dropped in `health/exams/` into notes Thock can read: one note
per exam, next to its original.

**Reads:** every file in `health/exams/`.
**Writes:** `health/exams/<original name>.md`, created only, never overwritten.

## 1. Find the new originals

List the files directly in `health/exams/`. An **original** is any file that isn't a `.md`
note. Read the front matter of every `.md` note there; an original is already imported when
a note's `source:` names its file name exactly. Import the rest. If there is nothing new,
say so in one line and stop.

## 2. Read each original

Open the PDF or the image and read it. Find the date the sample was taken or the exam was
done (not the date the report was printed, when both appear), the kind of exam, the lab or
clinic, and every marker with its value, unit and reference range.

## 3. Write the note

Name the note after the original, with `.md` in place of its extension:
`2026-10-14 blood panel.pdf` → `2026-10-14 blood panel.md`. If that note already exists,
don't touch it; tell the person.

Write exactly this shape:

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

- `date:` is `YYYY-MM-DD`. `kind:` is one lowercase word or hyphenated words: `blood`,
  `urine`, `imaging`, `ecg`, `vision`, … `lab:` is omitted when the report doesn't name one.
  `source:` is the original's file name, exactly.
- The title is `# <exam name>, YYYY-MM-DD`: the exam's name, a comma, a space, and the same date
  as `date:` (`# Blood panel, 2026-10-14`). The timeline shows the name without the date.
- One row per marker, in the report's order, with the marker's name as printed. `Flag` is
  `low` or `high` when the report flags the value or it is outside the range, and empty
  otherwise. Leave `Unit` or `Range` empty when the report has none. Never put a `|` inside
  a cell.

## 4. Leave out what you can't read

A value you can't read with confidence is left out of the table: never guess a number. List
those markers at the end of your answer, per exam, so the person can fill them in.

Never edit, rename or move an original. Exam originals stay on this computer; only the
notes sync.
