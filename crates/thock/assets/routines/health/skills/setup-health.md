# Set Up Health

Four questions, then the two files the check-in reads.

**Reads:** `health/check-in.md`, `health/medications.md`, `routines/timeline/skills/wrap-today.md`,
`.thock/pending/routines/timeline/skills/wrap-today.md`, `.thock/config.toml`.
**Writes:** `health/check-in.md`, `health/medications.md`.

Ask one question at a time with the `ask` tool, and wait for the answer.

## 1. Bedtime

*When should Thock ask how your day was?* Offer **21:30** (the default), **22:00**,
**23:00** and **Don't ask me; I'll check in myself**. Write the answer as `Bedtime: HH:MM`
(24-hour), or `Bedtime: off` for the last option.

## 2. What to track

Show the current lists from `health/check-in.md` (symptoms, then exposures) and ask:
*Which of these do you want to track, and what should I add?* Keep what they keep, add what
they name, in their words. Symptoms are things the person feels (headache, brain fog);
exposures are things they had or did (alcohol, a late meal, screen in bed).

## 3. Energy during the day

*Should Thock also ask how your energy is during the day, and when?* It is one tap, a level from
1 (drained) to 5 (full). Offer **10:00 and 14:00**, **Other times** and **No, don't ask**. For
other times, take up to four, 24-hour. Yes writes `Energy: HH:MM, HH:MM` on the line under
`Bedtime:`; no writes no `Energy:` line at all.

## 4. Medications

*Do you take any medication or supplement regularly?* For each one they name, ask nothing
more than you need for: its name, the dose, and whether it's daily, on some days, or as
needed. Always write `Since:`: today's date, unless they tell you when they started. Without it
the timeline would count the medication as missed on every earlier day.

## 5. Write

Rewrite `health/check-in.md` in exactly this shape, one bullet per toggle, leaving out the
`Energy:` line when they said no:

```markdown
# Check-in

Bedtime: 21:30
Energy: 10:00, 14:00

## Symptoms

- Headache
- Brain fog

## Exposures

- Alcohol
- Late meal
```

Add one section per medication to `health/medications.md`, below what is already there, and
leave the existing sections alone unless the person asked to change them:

```markdown
## Vitamin D3

- Dose: 2000 IU
- Schedule: daily
- Since: 2026-11-02
```

`Schedule:` is `daily`, `as needed`, `weekdays`, or a comma list of `mon`…`sun`. If they
take nothing, leave the file as it is.

Then say in two lines what changed, and that the first check-in comes at their bedtime.

## 6. Check that Wrap tags

Read `routines/timeline/skills/wrap-today.md`. If it has no heading containing
`Tag the day's health lines`, Wrap in this vault won't tag the day's lines, because the person
changed their Wrap before it learned to. Tell them so in one sentence, then look for
`.thock/pending/routines/timeline/skills/wrap-today.md`:

- When it exists, say that the new version is waiting as **rituals to update** at the bottom of
  the Routines rail: running it (`thock: update rituals`) merges the health step into their Wrap
  and keeps their changes.
- When it doesn't, and `.thock/config.toml` lists the `timeline` Routine as enabled, say that
  turning the Health Routine off and on again offers the new Wrap under **rituals to update**.
  When Timeline isn't enabled, say nothing more: Thock offers its rituals only while it is on.

If `wrap-today.md` is missing, or already has the heading, say nothing about it.
