# Thock V63 - Energy: a number twice a day

**Status:** Shipped (2026-12-24): merged as #233, TestFlight build 31, by-hand checks passed
**Owner:** Diego · **Date:** 2026-12-20
**Companion docs:** `v59-health-routine.md` §6.1 (`check-in.md`), §6.4 (the log), §7 (the
timeline), §8.4 (the bedtime prompt and its clock), §10 (the bridge wall), §11.1 (the phone's
notification); `v62-health-dashboard.md` §4.2 (`data.js`) and §4.3 (the page);
`v34-vault-sync-api.md` §8.3 (`append`)

---

## 1. Summary

The Health Routine asks once a day, at bedtime, whether anything was unusual. It has no record of
how the day felt while it was happening, so "I'm slow today" has nothing to be compared with.

V63 adds an opt-in **energy prompt**: at the times the person chose (10:00 and 14:00 in the
example), the phone and the desk ask "How's your energy?" and take one answer from 1 to 5. Each
answer is one line in the health log. The timeline shows the day's readings, and the dashboard
gains an energy chart on the same day axis as sleep and symptoms.

## 2. Goals

- **G1: One tap, no app.** On the phone the answer is a button on the notification. At the desk
  it is a button or one chord on the prompt. No typing, no model call.
- **G2: Silence is not data.** A prompt nobody answered writes nothing. A day or a slot with no
  reading is unknown, never a middle value.
- **G3: Opt-in.** A vault with no `Energy:` line gets no prompt (decided 2026-12-20). Nothing
  runs unless the Health Routine is enabled.
- **G4: A reading is true to its time.** A reading is stamped with the minute it was answered,
  not the minute it was asked.
- **G5: Keyboard-complete** at the desk, through named `thock::` actions.

## 3. Non-goals

- Scales for anything else (mood, pain, focus). V59 §3 keeps symptoms present-or-absent; energy
  is a reading, not a symptom, and is the only scale.
- A note with the reading. Words go in the journal, tagged.
- Editing or deleting a reading from the UI. The log is a file; a wrong line is deleted by hand.
- Reading the number back in a nudge ("your energy is low this week"). V59's non-goal stands.
- An App Intent or a watch complication. See §15.

## 4. Decided

1. **Readings live in the health log**, not the daily note (2026-12-20): both devices only
   append, so there is nothing to merge.
2. **Opt-in** through an `Energy:` line in `health/check-in.md` (2026-12-20).
3. **Five buttons on the phone's notification**, with a picker in the app behind a tap
   (2026-12-20).
4. Until V35 gives the macOS desk OS notifications, the desk prompt is in-window while Thock is
   the active window, exactly as the bedtime prompt is (V59 decision 13).
5. A reading carries the time it was answered. There are no "morning" and "afternoon" slots in
   the data; the page splits readings at 12:00.
6. Logging by hand at any time is the same write as answering a prompt.

## 5. Files and grammar (`thock-sync-core`, `health.rs`)

### 5.1 `health/check-in.md`

```markdown
# Check-in

Bedtime: 21:30
Energy: 10:00, 14:00
```

- `Energy:` is a comma-separated list of `HH:MM` (24-hour) times, read as `Bedtime:` is.
  Duplicates are dropped and the list is sorted. At most four times are kept (the earliest four).
- A missing line, `Energy: off`, or a line with no time that parses means **no prompt**. An entry
  that doesn't parse is skipped and the others stand.
- `CheckInDefinition` gains `energy: Vec<NaiveTime>`. Fixtures in `fixtures/v1/health.json`.
- The shipped `check-in.md` seed does not carry the line. Set Up Health writes it (§9).

### 5.2 The log line

```markdown
- 2026-12-20 energy 10:04 3
```

- `energy HH:MM L`, with `L` from `1` to `5`. The date and time are the local calendar day and
  wall-clock minute of the answer (not the check-in day: a reading has no 04:00 rule).
- No marker. Every line is a reading; a second answer is a second reading. Two devices writing
  the same level in the same minute write one line (V34's append no-op), which is correct.
- `HealthRecord::Energy(Energy { time, level })`; parse and format beside the other records,
  with fixtures. A level outside 1–5 or extra tokens make the line not a record.
- The write is an `append` to `health/log/YYYY-MM.md` under the title, creating the file from
  `health_log_seed` when missing. Hand fixture:
  `fixtures/v1/append/hand-health-log-energy-*.json` (appends to an existing file; creates it).

### 5.3 When a slot is open

Pure functions in `health.rs`, shared with the phone, with fixtures:

- A slot at time `T` on a day is **open** from `T` until the earlier of `T + 2h` and the next
  slot's time.
- A slot is **answered** when the day's log has a reading from `T - 30min` up to the slot's
  close. Logging by hand at 09:50 therefore silences the 10:00 prompt.
- `open_energy_slot(times, readings, now) -> Option<NaiveDateTime>`: the open, unanswered slot,
  named by its start. It is a date and time, not a time, because a late slot runs past midnight
  (a 23:00 slot is still open at 00:30 on the next calendar day), and the prompt's shown ledger
  is keyed by it. `energy_readings(log)` and `energy_log_line(at, level)` are the shared reader
  and writer.

## 6. The desk

### 6.1 Writing a reading

`health_check_in.rs` gains `log_energy(level, now)`: appends the line through the project `Fs`
(the open buffer when the log is open, as the check-in does), creating the month file from its
seed. With the Routine disabled the action says so. A failed write is shown; nothing fails
silently.

Actions:

- `thock::LogEnergy`: opens a small picker (modal, key context `ThockEnergyPicker` with `menu`):
  five rows, `1`–`5` answer directly, `up`/`down` and `j`/`k` move, `g g`/`shift-g` first and
  last, `enter` confirms, `escape` cancels. Palette and a Routine quick link (**Log energy**).
- `thock::LogEnergyLevel { level }`: writes at once. This is what the prompt's buttons dispatch.
  Bound to `cmd-alt-shift-1` … `cmd-alt-shift-5` on macOS and `ctrl-alt-shift-1` … `5` on Linux,
  if free (the implementer checks both keymaps and `vim.json`; if taken, the prompt's buttons
  and the picker are the keyboard path and the spec is updated). No single key answers the
  prompt, so typing never does.

### 6.2 The prompt

In `health_prompt.rs`, on the same 60-second clock, after the bedtime and missed-day checks:

- When `open_energy_slot` names a slot that hasn't been shown today: with OS notifications
  available, one notification ("How's your energy?", body "1 is drained, 5 is full", actions
  `1`–`5`); otherwise, when Thock is the active window, a notification in the window with the
  same five buttons and **Not now** (`thock::EnergyPromptDismiss`, palette only: the spec asks
  for no chord). It never takes focus. Clicking the body of the OS notification opens the picker.
- It has its own notification id per slot, so it and the bedtime prompt don't replace each
  other, and putting one slot's prompt away can't take the next slot's with it.
- It is put away when its slot closes, when the slot is answered some other way (the phone's
  line arrived, logged by hand), or when it went away on its own. Dismissed, it doesn't return
  for that slot.
- Shown state per day and slot is kept in the key-value store beside the bedtime ledger.
- A check reads `check-in.md` and, only when a slot is open, this month's log.
- The in-window prompt waits while Thock isn't the active window, and counts as shown only once
  it appears; a slot that closed meanwhile is never shown.

## 7. Timeline and dashboard data (`health_timeline.rs`)

- A day's section gains one line, after `Note:` and before `Sleep:`, readings in time order:
  `- Energy: 3 at 10:04, 4 at 14:10`. A day with no reading has no line.
- A reading is an entry: its day appears in the timeline, and a past day with only readings
  reads `- Check-in: none` as any other.
- `data.js`: a day gains `"energy": [{"time":"10:04","level":3},{"time":"14:10","level":4}]`,
  absent when the day has none. `version` stays 1: the field is additive and a page that ignores
  it is still right.
- `conventions.md` gains the line in "How a day reads" (1 is drained, 5 is full; no `Energy:`
  line means nobody answered, **unknown, never average**; a reading is a self-report at one
  minute, not the whole day) and the field in the dashboard schema. The schema-in-the-doc test
  covers it.

## 8. The page (`assets/index.html`)

A fourth section, **Energy**, between Sleep and Vitals, over the shared range and day axis:

- One column per day, vertical scale 1 to 5 with all five gridlines. Each reading is a dot at its
  level. Readings before 12:00 and from 12:00 on are two series, told apart by colour **and**
  shape, with a legend.
- A line joins each day's mean; it breaks across days with no reading (a gap, never a zero and
  never interpolated).
- The selected day's text line lists the readings with their times.
- Empty state: "No energy readings yet. Add `Energy: 10:00, 14:00` to `health/check-in.md`."
- Every V62 §4.3 page rule holds (`textContent`, no network, real buttons, colour scheme). The
  static page test still passes.

The page is `upgrade = true`: an untouched page is replaced, an edited one gets the new version
staged under `.thock/pending/` (V29). The Routine's `version` goes to 3.

## 9. Docs and rituals

- `Health.md` (`doc.md`) gains a short section on the energy prompt and how to turn it on.
- Set Up Health gains a fourth question: whether to be asked about energy during the day and at
  what times (suggesting 10:00 and 14:00). Yes writes the `Energy:` line under `Bedtime:`; no
  writes nothing. Its manifest summary changes from "Three questions" accordingly.
- `routine.toml`: the **Log energy** link (`action = "thock::LogEnergy"`), `version = 3`.

## 10. The phone

- **Grammar.** Swift ports of §5 (the `Energy:` line, the log record, `open_energy_slot`) passing
  the shared fixtures.
- **Notifications.** One repeating local notification per time
  (`UNCalendarNotificationTrigger`, `repeats: true`), identifier `health:energy:HH:MM`, category
  `thock.energy`, title "How's your energy?", body "1 is drained, 5 is full", five background
  actions titled `1`–`5`. Scheduled, rescheduled and removed under the bedtime notification's
  rules (V59 §11.1): the Routine on in the phone's copy, the line present, permission asked the
  same way.
- `ReminderSchedule.limit` drops by one per scheduled energy time.
- **An action** appends the line (§5.2) stamped with the time of the tap, then does one sync
  round, as a reminder's answer does. It does not run the Health import.
- **Tapping the notification** opens a picker sheet (a new `AppSheet` case): five large buttons,
  one tap writes and closes.
- **Today canvas.** While a slot is open and unanswered in the phone's copy, a row "How's your
  energy?" with the five buttons inline. It is also the path when notifications are denied.
- A delivered notification is withdrawn the next time the phone looks (foreground, after a sync)
  once its slot is answered or closed, or its time was removed from `Energy:`.
- A notification answered from the lock screen hours late logs a reading at the time of the tap
  (G4). That is a true reading, so it is kept.
- V33 §14's row for `health/log/YYYY-MM.md` already covers the write.
- **By hand, on a real phone:** that iOS shows all five actions on a long press. If it shows
  fewer, the category drops its actions, tapping the notification (the picker) becomes the
  answer, and this spec is updated.

## 11. Privacy

Nothing new crosses the wall: readings are under `health/`, and the notification's text carries
no reading. A test pins that a log holding an energy line is invisible to the bridge's `read`,
`search` and `recent`.

## 12. Inherited crates

None expected.

## 13. Edge cases

- **Both devices answer one slot:** two readings a few minutes apart. Both are true; the page
  draws both.
- **`Energy:` times closer than two hours:** a slot closes when the next opens (§5.3).
- **A time before 04:00 or late at night:** allowed; the reading's day is its calendar day.
- **The log is open in an editor with unsaved edits:** the desk appends through the buffer.
- **The laptop wakes at 11:30:** the 10:00 slot is still open and is asked; at 12:30 it is not.
- **Time zone change:** a reading keeps the wall-clock time it was written with.
- **Bedtime and an energy time coincide:** two prompts, two ids; both show.

## 14. Tests

- **Grammar** (fixtures, Rust and Swift): the `Energy:` line (list, `off`, missing, a bad entry,
  duplicates, more than four); the log record round trip and its rejections; `open_energy_slot`
  (before, open, answered by an early reading, closed by the next slot, closed after two hours).
- **Write** (GPUI, `FakeFs`): `LogEnergyLevel` appends to an existing log and creates a missing
  one from its title; refused with the Routine disabled; a failed write is shown.
- **Picker**: keystroke tests including `1`–`5` and vim motions.
- **Prompt**: shown once when a slot opens; not shown with no `Energy:` line; put away when the
  slot is answered or closes; dismissed stays dismissed; independent of the bedtime prompt.
- **Timeline and data**: the `Energy:` line and the `energy` field for a day with two readings;
  absent for a day with none; the agreement and schema-in-the-doc tests.
- **Manifest**: the link and version 3; the static page test.
- **Wall**: §11.
- **Phone** (`ThockKit`): scheduling per time and the limit; an action's write; withdrawal.

By hand: answer the desk prompt from the keyboard and watch the open dashboard update; answer
from the phone's lock screen and see the line arrive at the desk.

## 15. Follow-ups

- An App Intent (`LogEnergyIntent`) and a watch complication.
- OS notification on the macOS desk once V35 ships (the path exists).
- Energy against sleep and exposures as a shipped chart, once there are weeks of readings.

## 16. Plan

**Phase 1: grammar and the desk**
- [x] §5 in `thock-sync-core` with fixtures
- [x] `log_energy`, the two actions, the picker, keymaps (§6.1)
- [x] The prompt (§6.2)
- [x] Timeline line and `data.js` field (§7)
- [x] The page's Energy section (§8)
- [x] `conventions.md`, `Health.md`, Set Up Health, manifest (§7, §9); wall test (§11)

**Phase 2: the phone**
- [x] Swift grammar passing the fixtures
- [x] Notifications, category, the limit; the action's write and sync round
- [x] Picker sheet and Today row; withdrawal
- [x] `script/test` and `script/smoke` pass; TestFlight build 31; the five-actions check by hand
      (2026-12-24)

`VISION.md` §12 gains its entry when this ships.
