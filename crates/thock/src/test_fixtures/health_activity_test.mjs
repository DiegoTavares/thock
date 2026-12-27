// Runs the health dashboard's activity rules, cut out of the shipped page, on
// made-up days. Called by a test in health_timeline.rs; by hand:
//   node health_activity_test.mjs <path to index.html>
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const page = readFileSync(process.argv[2], "utf8");
const block = page.split("// activity:start")[1].split("// activity:end")[0];
const { activityRecord, parseDay } = new Function(
  block.slice(block.indexOf("\n")) + "\nreturn { activityRecord, parseDay };",
)();

// One letter a day, the last one today: `a` a workout and the day's vitals,
// `w` a workout alone, `r` vitals alone, `s` a night alone, `.` nothing.
const TODAY = parseDay("2026-12-12");
const DAY_MS = 86400000;
function record(letters) {
  const days = [...letters].flatMap((letter, index) => {
    const date = new Date(TODAY - (letters.length - 1 - index) * DAY_MS).toISOString().slice(0, 10);
    const day = { date };
    if ("aw".includes(letter)) day.workouts = [{ activity: "cycling", start: "07:30", minutes: 48 }];
    if ("ar".includes(letter)) day.vitals = { steps: 5000 };
    if (letter === "s") day.sleep = [{ start: "23:00", end: "06:00", asleep: 400 }];
    return [day];
  });
  return activityRecord(days, TODAY);
}
function check(letters, expected) {
  const actual = record(letters);
  for (const [key, value] of Object.entries(expected)) assert.deepEqual(actual[key], value, `${key} of "${letters}"`);
}

// Today counts once it has a workout, and doesn't end a streak before that.
check("raaw", { streak: 3, daysSince: 0, best: 3, staleAt: null });
check("raas", { streak: 2, daysSince: 1, best: 2, staleAt: null });
check("raa.", { streak: 2, daysSince: 1, staleAt: null });
// A rest day ends it; the best one stays.
check("aaaras", { streak: 1, daysSince: 1, best: 3 });
check("aaarrs", { streak: 0, daysSince: 3, best: 3 });
// Inside the days the phone reported, a day with no data is a rest day.
check("a.as", { streak: 1, best: 1 });
// Days the phone hasn't reported are unknown: the streak is neither kept nor lost.
check("aa...", { streak: null, daysSince: 3, best: 2, staleAt: TODAY - 3 * DAY_MS });
assert.equal(record("aa...").status(TODAY - DAY_MS), "unknown");
// A night alone says nothing about the rest of its day.
check("as..", { streak: null, staleAt: TODAY - 3 * DAY_MS });
// A workout on a later day shows the phone reported on the ones before.
check("a..w", { streak: 1, daysSince: 0, best: 1, staleAt: null });

// The usual break needs four finished ones; the days before the first workout
// and the break under way are not finished breaks.
check("rrrararararrrs", { usualBreak: null });
check("rrrarararrarrarrrs", { usualBreak: 2, daysSince: 4 });

// Frequency: 28 days ending yesterday while today is open, today once active.
check("arrrrrr".repeat(4) + "aaarrrr".repeat(4) + "s", { perWeek: 3, perWeekBefore: 1 });
check("rrrrrra".repeat(4), { perWeek: 1, perWeekBefore: null });
// Only known days count, and under two weeks of them is too few.
check("ar".repeat(7) + "s", { perWeek: 3.5 });
check("ar".repeat(6) + "s", { perWeek: null });

// Nothing to go on.
check("", { last: null, daysSince: null, best: 0, perWeek: null });
check("rrs", { last: null, daysSince: null, streak: 0, best: 0 });
