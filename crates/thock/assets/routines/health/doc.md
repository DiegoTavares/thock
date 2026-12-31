# Health

This Routine keeps a record of how you felt, what you had and took, and how you slept, and
puts everything known about a day in one place. It never diagnoses anything. It helps you
and your agent notice patterns in your own records, and it tells you which days it used.

## The bedtime check-in

Every evening at your bedtime (21:30 unless you change it), Thock asks **How was today?**
Open it any time with **Check in** in this Routine's links, the `thock: health check in`
command, or `ctrl-alt-shift-y` (`cmd-alt-shift-y` on a Mac). `thock: health check in yesterday`
checks in for the day before; it has no shortcut, so use the command palette.

1. **Anything unusual today?** Tick the symptoms you had, or press `n` for *nothing unusual*.
2. **What did you have and take?** Tick the exposures (alcohol, a late meal, …) and the
   medications you took.
3. Add a short note if you want one. It is optional.

The answer is written as a `## Health` section in that day's daily note. Answering again
replaces the section, so the latest answer always wins. If you miss a night, Thock offers
the check-in for yesterday once, the next day. When Thock asks inside its window, it never takes
the keyboard from you: answer with the buttons, or `ctrl-alt-shift-enter` (something),
`ctrl-alt-shift-n` (nothing unusual) and `ctrl-alt-shift-z` (later), `cmd-alt-shift-…` on a Mac. A day nobody answered is recorded as
`Check-in: none`, never as a good day.

You choose the questions in `health/check-in.md`: your bedtime, and one bullet per symptom
or exposure. Write `Bedtime: off` to stop the evening prompt; the check-in stays available
by hand.

## Energy during the day

Thock can also ask **How's your energy?** at times you choose, and take one answer from 1
(drained) to 5 (full). It is off until you turn it on: add a line under `Bedtime:` in
`health/check-in.md`, with up to four times:

```markdown
Energy: 10:00, 14:00
```

Each prompt stays open for two hours, or until the next time. Answer with its buttons, or
`ctrl-alt-shift-1` … `ctrl-alt-shift-5` (`cmd-alt-shift-1` … `5` on a Mac); no single key
answers it, so typing never does. Log a reading any time with **Log energy** in this Routine's
links or `thock: log energy`, then a digit. A reading up to half an hour before a prompt
answers it. Each reading is one line in `health/log/`, stamped with the minute you answered.
A prompt nobody answered writes nothing: a missing reading is unknown, never a middle value.
Write `Energy: off`, or remove the line, to stop the prompts.

## Medications

`health/medications.md` lists what you take, one `##` heading per medication, with its dose
and schedule. Active medications appear in the check-in's second step. When a daily
medication isn't ticked, the timeline records it as missed. Medication taken *as needed* is
never counted as missed.

## Tagging a line

Write `#health` at the end of any line in any note to add it to your health record:

```markdown
- Two glasses of wine at dinner #health
```

The `thock: toggle health tag` command (`ctrl-alt-shift-t`, `cmd-alt-shift-t` on a Mac) adds or
removes the tag on the current line. When you run Wrap, it tags lines about your body, sleep, food,
drink, medication or mood that you didn't tag, and lists every tag it added in the Daily
Closure. It never changes your words; it only appends the tag.

A tag covers its line's whole list item or paragraph, and the items nested under it, but not the
line above it: tag the parent line when the whole entry is about your health. A note whose front
matter lists `health` among its `tags` is treated as a health note as a whole.

## Exams

Drop exam results (PDFs, photos) in `health/exams/` and run **Import Exam**. It reads each
new file and writes a note next to it with the date, the kind of exam, a table of the
values, flagging those outside the range, and the lab's comments. A file holding several
reports gets one note per report. The originals are never moved or changed, and they stay on
this computer.

Import Exam reads every row a second time against the original, adds `checked:` with the
date, and ends with a short list of rows to look at. Look at them against the original
yourself: a transcription can still be wrong. The timeline shows `check:` next to a row whose
flag, value and range don't agree, or next to a value with a unit and no range in a table
where the other rows have one. `not checked` marks a note nobody has compared yet. If a row
is right as written (a lab that flags a value inside its own range, or a row that simply has
no range, like a sample volume), add the word `ok` to its `Flag` cell, on its own or after
the flag (`ok`, `high ok`), and the timeline stops asking. Keep only the flag and `ok` in the
cell: the word must be `ok` exactly, in any case, and any other word beside it (`not ok`,
`okay`) means the timeline keeps asking.

Thock compares a value with its range only when both are plain numbers (`48`, `7.5`) and the
range reads `75–250`, `<5`, `≤5`, `>60` or `≥60`. A value exactly on a strict bound (`60`
with `>60`) is not compared, because labs write `>60` for "60 or more" as well as "above
60". A decimal comma (`3,5–5,1`) is not compared either; Import Exam writes it with a point.

This month's timeline opens with the latest exam of each kind and how old it is.

## The timeline

`health/timeline/` holds one file per month, with one section per day: the check-in, the
medications taken or missed, your energy readings, sleep, workouts and vitals from Apple Health (written by the
phone into `health/log/`), exams, and every tagged line, with links back to where each fact
was written. Thock writes these files from your notes. Don't edit them; your edits would be
overwritten. Run `thock: rebuild health timeline` from the command palette if one ever looks
wrong.

## The dashboard

**Dashboard** in this Routine's links draws your record as charts. It opens with your activity:
how many days in a row you have been active, how many days since the last time, and how many days
a week you manage, over a chart of your workouts. An active day is a day with a workout in Apple
Health. Today never breaks a streak while it is still open, and a day your phone hasn't reported
yet is unknown, not a day off. Below are sleep per night, your energy readings, resting
heart rate, HRV and steps, and a grid of symptoms against what you had and the
medication you missed, one column per day, over the last 30 days, 90 days or everything. A day
nobody answered is hatched, never drawn as a good day. Thock keeps the numbers in
`health/site/data.js` current as you check in and as the phone imports, so the open dashboard
updates by itself; don't edit that file. The page, `health/site/index.html`, is yours: ask your
agent for a different chart ("HRV against alcohol") and it edits the page, which reloads on save.
The page makes no network request and stays on this computer.

## Asking about your health

Run **Health Check** and say how you feel ("I'm slow today, not sure why"). It reads the
last 30 days of the timeline, your medications and your latest exams, and answers in a few
lines with the evidence and the dates. `routines/health/conventions.md` is how every agent
in this vault reasons about your health. It is a file you can open and edit.

`health/notes.md` is where your rituals keep durable facts about your health ("headaches tend
to follow short nights"), one dated line each. Thock never keeps them in `memory/`.

## Privacy

Your health records stay on your own devices. Agents on this computer and Ask on your phone
can read them. Agents that reach your vault through the Agents bridge, from another computer
or another app, never see `health/`, a `## Health` section, or a line tagged `#health`.
