# Health

This Routine keeps a record of how you felt, what you had and took, and how you slept, and
puts everything known about a day in one place. It never diagnoses anything. It helps you
and your agent notice patterns in your own records, and it tells you which days it used.

## The bedtime check-in

Every evening at your bedtime (21:30 unless you change it), Thock asks **How was today?**
Open it any time with **Check in** in this Routine's links, or the `thock: health check in`
command.

1. **Anything unusual today?** Tick the symptoms you had, or press `n` for *nothing unusual*.
2. **What did you have and take?** Tick the exposures (alcohol, a late meal, …) and the
   medications you took.
3. Add a short note if you want one. It is optional.

The answer is written as a `## Health` section in that day's daily note. Answering again
replaces the section, so the latest answer always wins. If you miss a night, Thock offers
the check-in for yesterday once, the next day. A day nobody answered is recorded as
`Check-in: none`, never as a good day.

You choose the questions in `health/check-in.md`: your bedtime, and one bullet per symptom
or exposure. Write `Bedtime: off` to stop the evening prompt; the check-in stays available
by hand.

## Medications

`health/medications.md` lists what you take, one `##` heading per medication, with its dose
and schedule. Active medications appear in the check-in's second step. When a daily
medication isn't ticked, the timeline records it as missed. Medication taken *as needed* is
never counted as missed.

## Tagging a line

Write `#health` at the end of any line in any note to add it to your health record: "Two
glasses of wine at dinner #health". The `thock: toggle health tag` command adds or removes
the tag on the current line. When you run Wrap, it tags lines about your body, sleep, food,
drink, medication or mood that you didn't tag, and lists every tag it added in the Daily
Closure. It never changes your words; it only appends the tag.

## Exams

Drop exam results (PDFs, photos) in `health/exams/` and run **Import Exam**. It reads each
new file and writes a note next to it with the date, the kind of exam and a table of the
values, flagging those outside the range. The originals are never moved or changed, and
they stay on this computer.

## The timeline

`health/timeline/` holds one file per month, with one section per day: the check-in, the
medications taken or missed, sleep, workouts and vitals from Apple Health (written by the
phone into `health/log/`), exams, and every tagged line, with links back to where each fact
was written. Thock writes these files from your notes. Don't edit them; your edits would be
overwritten. Run `thock: rebuild health timeline` if one ever looks wrong.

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
