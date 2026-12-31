# Thock V64 - Activity: am I keeping it up?

**Status:** Shipped (2026-12-31): merged as #237, by-hand checks passed
**Owner:** Diego · **Date:** 2026-12-27
**Companion docs:** `v62-health-dashboard.md` §4.2 (`data.js`) and §4.3 (the page's rules),
`v59-health-routine.md` §11.3 (the Apple Health import)

---

## 1. Summary

The dashboard drew a workout as a dot under the vitals. That shows what happened on a day, not
whether the habit is holding. V64 adds an **Activity** section at the top of the page that answers
three questions: how many days in a row, how long since the last one, and how often.

Only the page changes. `data.js` already carries every workout.

## 2. The section

Three figures, always about now, whatever range is chosen:

| Figure | Beside it |
| --- | --- |
| **Active in a row**, green while a streak is going | the best streak on record |
| **Since last activity**, amber once the break is longer than usual | what it was, and the usual break |
| **How often**, active days a week over the last 4 weeks | the same for the 4 weeks before |

Below them, one chart on the page's shared day axis: active minutes per day, a band joining the
days of each streak with its length, and the active days of each week (Monday first). Under it, the
range's active days, time and sessions by activity, the commonest first, each with a bar.

Workouts leave the vitals section, now "Vitals and steps", so nothing is drawn twice.

### The selected day, under every chart

V62's one line of text per chart was hard to read once a day had several values. Every chart now
has the same strip: the day in the charts' label column, then one labelled value after another,
with the chart's own colour where it has one. A value the day lacks shows `–` and keeps its place,
so values don't move while the pointer crosses the chart. A day with nothing gets one sentence,
which says "Unknown" when it is unknown.

## 3. Rules

- **An active day is a day with a workout.** Steps don't count: a threshold would be a guess.
- **Today is open** until it has a workout. It never ends a streak.
- **Unknown is not a day off.** The phone writes a day's vitals once the day is over, and each
  import covers every day since the last. So the days up to the last one with vitals, or before
  the last one with a night or a workout, are known; later ones are unknown. When yesterday is
  unknown the streak reads `?` with the date the phone's data ends.
- **How often** divides by the known days, and needs 14 of the 28.
- **The usual break** is the median of the finished breaks between streaks, and needs four.

## 4. Tests

`src/test_fixtures/health_activity_test.mjs` runs the page's own rules, cut out between two
markers, under Node. A Rust test calls it; it is skipped only outside CI on a computer with no
Node. The static page test pins where the section sits.

By hand: open the dashboard on a real vault, log a workout on the watch, and see the figures move
once the phone imports it. Check the section in light and dark.

## 5. Not done

- A goal, a reminder or a nudge. The page shows the habit; it doesn't ask for one.
- The figures on the phone.
