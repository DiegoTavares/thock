# V59 phone handover

Everything Phase 3 (the iPhone, in Swift) needs from Phases 1 and 2, for a session on another
machine. Copied from the Phase 1 and Phase 2 implementation reports (section 4 of each, and the
Phase 2 review rounds' notes for Phase 3). Where the code changed after a report was written, the
text below is updated to the code on `health-routine` and the change is marked **(updated)**. The
spec is `thock/specs/v59-health-routine.md`; §11 is the phone's part.

## 1. Phase 1: the tag service and the tag grammar

From the Phase 1 report, section 4 ("For Phase 2: the tag service's public API",
`crates/thock/src/tag_service.rs`). The service is the desk's; the phone only needs the shared
grammar and `tags.json`, but the shapes explain what the desk indexes.

```rust
pub fn service_for_project(project: &Entity<Project>, cx: &App) -> Option<Entity<TagService>>;
pub fn is_tag_note(path: &str) -> bool;  // .md, no dot-segment, not under health/timeline/ (updated)

pub struct TaggedLine {
    pub tag: String,          // lowercase, e.g. "health/alcohol"
    pub tags: Vec<String>,    // every tag on the line (updated: added in Phase 1 review)
    pub path: String,         // vault-relative
    pub line: usize,          // 1-based
    pub date: NaiveDate,      // daily note > line date > front matter > mtime day
    pub heading: Option<String>,
    pub text: String,         // trailing HTML comments stripped, trimmed
}

pub enum TagEvent { Changed }                      // impl EventEmitter<TagEvent> for TagService

impl TagService {
    pub fn attach(vault: Vault, project: &Entity<Project>, cx: &mut App) -> Entity<Self>;
    pub fn query(&self, tag: &str, since: Option<NaiveDate>, until: Option<NaiveDate>,
                 limit: Option<usize>) -> Vec<TaggedLine>;   // newest first; prefix match on segments
    pub fn is_loaded(&self) -> bool;
    pub fn when_loaded(&mut self, cx: &mut Context<Self>) -> Task<()>;
    pub fn rebuild(&mut self, cx: &mut Context<Self>) -> Task<Result<()>>;
    pub fn error(&self) -> Option<&SharedString>;
    pub fn vault(&self) -> &Vault;                               // (updated)
    pub fn project(&self) -> Option<Entity<Project>>;            // (updated)
    pub fn fs(&self, cx: &App) -> Option<Arc<dyn Fs>>;           // (updated)
}

pub struct AgentQuery { tag, since, until, limit }  // the hosted tool's arguments and rendering
actions: thock::RebuildTags
```

- `TagEvent::Changed` fires after the first scan and after any batch whose lines changed.
- **(updated)** The index excludes `health/timeline/` (a rule in `is_tag_note`), so the timeline's
  `Tagged:` lines never index themselves.
- Shared grammar in `thock_sync_core`: `line_tags`, `note_tags`, `parse_note_tags`,
  `normalize_tag`, `tag_matches`, `line_date`, `front_matter_date`, `tagged_text`. The phone ports
  these and passes `crates/thock-sync-core/fixtures/v1/tags.json` (contract: the `tags.json`
  section of `fixtures/v1/README.md`).
- Bridge (desk only): `thock_bridge::{HEALTH_TAG, check_tag_query, carries_health_tag,
  HealthWall}` live in `crates/thock-bridge/rules.rs`. The phone has no bridge; its Ask reads
  health like any synced note (spec §11.4).

## 2. Phase 2: what the phone needs

From the Phase 2 report, section 4 ("What Phase 3 (the phone, in Swift) needs").

### The `health.rs` API (`thock_sync_core`)

```rust
pub const HEALTH_HEADING: &str = "Health";
pub const CHECK_IN_PATH: &str = "health/check-in.md";
pub const MEDICATIONS_PATH: &str = "health/medications.md";
pub const HEALTH_LOG_DIR: &str = "health/log";
pub const DAY_ROLLOVER_HOUR: u32 = 4;

pub enum Bedtime { At(NaiveTime), Off }            // Default = At(21:30)
pub struct CheckInItem { label: String, key: String }
pub struct CheckInDefinition { bedtime, symptoms: Vec<CheckInItem>, exposures: Vec<CheckInItem> }
pub fn health_key(label: &str) -> String;
pub fn parse_check_in(text: &str) -> CheckInDefinition;

pub enum Schedule { Daily, AsNeeded, Days(Vec<Weekday>) }   // Schedule::parse(&str)
pub struct Medication { name, key, dose: Option<String>, schedule, since, until: Option<NaiveDate>,
                        other: Vec<(String, String)> }
impl Medication { fn is_active(&self, day) -> bool; fn is_expected(&self, day) -> bool }
pub fn parse_medications(text: &str) -> Vec<Medication>;
pub fn check_in_day(now: NaiveDateTime) -> NaiveDate;          // before 04:00 → the day before
pub fn bedtime_on(day: NaiveDate, time: NaiveTime) -> NaiveDateTime;
    // (updated) when that check-in day's prompt is due; a bedtime before 04:00 is on the next day

pub enum CheckIn { NothingUnusual, Symptoms(Vec<String>) }
pub struct HealthEntry { check_in: Option<CheckIn>, had: Option<Vec<String>>, took: Option<Vec<String>>,
                         note: Option<String>, answered: Option<NaiveDateTime>, other: Vec<String> }
    // (updated) values are keys (hand-written values fold through health_key); `other` is the
    // person's block of lines as written, blank lines included
pub fn parse_health_section(note: &str) -> Option<HealthEntry>;          // the winning version
pub fn health_section_versions(note: &str) -> Option<Vec<HealthEntry>>;
pub fn health_section_lines(entry: &HealthEntry) -> Vec<String>;         // body, starting with ""
pub enum HealthPlacementError { Unreachable(usize) }                     // (updated)
pub fn health_section_operation(note: Option<&str>, lines: Vec<String>)
    -> Result<Operation, HealthPlacementError>;                          // (updated)
pub fn place_health_section(note: Option<&str>, seed: Option<&str>, lines: Vec<String>)
    -> Result<String, HealthPlacementError>;                             // (updated)

pub struct HealthLogLine { date: NaiveDate, record: HealthRecord, marker: Option<String> }
pub enum HealthRecord { Sleep(Sleep), Workout(Workout), Vitals(Vitals) }
pub struct Sleep { start, end: NaiveTime, asleep: u32, deep, rem, core, awake: Option<u32> }   // minutes
pub struct Workout { activity: String, start: NaiveTime, minutes: u32, energy_kcal: Option<u32> }
pub struct Vitals { resting_heart_rate, heart_rate_variability, steps, active_kcal: Option<u32> }
pub fn parse_health_log_line(line: &str) -> Option<HealthLogLine>;
pub fn format_health_log_line(line: &HealthLogLine) -> String;           // with the "- " marker
pub fn format_duration(minutes: u32) -> String;                          // 412 → "6h52"
pub fn health_log_title(month: NaiveDate) -> String;                     // "# Health log 2026-12"
pub fn health_log_path(day: NaiveDate) -> String;                        // "health/log/2026-12.md"
pub fn health_log_seed(path: &str) -> Option<String>;
    // (updated) "# Health log 2026-12\n" for health/log/YYYY-MM.md: the seed a log append creates
    // its file from (the desk's write applier uses it as it uses a daily note's template)
```

The tag grammar from Phase 1 (`tags.json`) is unchanged.

### Fixture files

- `crates/thock-sync-core/fixtures/v1/health.json`, hand-written. The README's `health.json`
  section is the contract. Its top-level keys and shapes:
  - `keys`: `[[label, key]]`.
  - `check_in`: `[{name, text, bedtime: "HH:MM"|"off", symptoms: [[label, key]], exposures: [[label, key]]}]`.
  - `medications`: `[{name, text, medications: [{name, key, dose, schedule: "daily"|"as needed"|["mon",…], since, until, other: [[k, v]]}]}]`.
  - `expected`: `[{name, text, day, active: [key], expected: [key]}]`.
  - `rollover`: `[{now: "YYYY-MM-DD HH:MM", day}]`.
  - `bedtime`: `[{day, bedtime: "HH:MM", due: "YYYY-MM-DD HH:MM"}]` **(updated)**.
  - `sections`: `[{name, note, versions: n, entry: Entry|null}]`.
  - `build`: `[{name, note: str|null, seed: str|null, entry: Entry, lines: [str], operation: "replace_section"|"append"|"refused", result: str|null, refused_line: n|null}]` **(updated)**.
  - `log_lines`: `[{line, parsed: {date, marker, sleep|workout|vitals}|null, formatted: str|null}]`.
  - An Entry is `{check_in: "nothing unusual"|[key]|null, had: [key]|null, took: [key]|null, note, answered: "YYYY-MM-DD HH:MM"|null, other: [str]}`.
- `tags.json` (Phase 1) still has to pass on the phone.
- §11.2's hand fixtures for the phone's `replace_section` and `append` writes are Phase 3. The
  `build` vectors already pin the result text of both operations, including placement before
  `# Daily Closure` and a note created from its template.

### Write shapes the desk expects from the phone

- **The check-in:** the write `health_section_operation(<phone's copy of the note or null>,
  health_section_lines(entry))` returns, to `daily/<day>.md` (the vault's `[daily]` path for
  `check_in_day(now)`). **(updated)** The check-in owns only a level-2 `## Health`:
  - When the note has one, the write is `replace_section` with
    `heading {text: "Health", level: 2, ordinal: n}`. `n` is that heading's position among the
    headings a write naming `Health` matches, so an earlier `### Health` of the person's doesn't
    take it. `base_hash` is that section's hash and `lines` is the built body.
  - When the note has no `Health` heading, the write is `append` with heading `Health`, the same
    `lines`, `placement: end`, `blank_line_before: false`, `create_from_template: true`.
  - When the note has only a `Health` heading at another level, the write is `append` with
    heading `null` of `["", "## Health", …lines]`, carrying an `after` anchor on the last line
    before `# Daily Closure`. There is no anchor, so the section goes at the end of the note, when
    there is no closure, or when that line is in a fence, closes a comment opened on an earlier
    line, or is only a comment. A line with words and a trailing comment (`- [ ] call
    <!--rem:…-->`) is an ordinary anchor.
  - When the placed note can't be read back (an unclosed code fence), both functions return
    `HealthPlacementError::Unreachable(line)`, and the phone should show that reason, as the
    desk does.
  - A stale base on the desk becomes V34 rule 8's `kept_both` (`<!--thock:also-->` on the second
    version). The parser and the timeline then take the later `Answered:`.
  - **(updated)** A section-creating `append` built before the phone saw the desk's answer lands
    at the end of the existing `## Health` on the desk, so the section holds two answers one after
    the other with no marker. A readable `- Check-in:` line, when the current version already has
    a `Check-in:` and an `Answered:`, starts a new version, exactly as after `kept_both`: the later
    `Answered:` wins, the later one in the file on a tie, and the next write (a
    `replace_section`) replaces every version. Every other repeated known line (a second
    `- Note:` the person added below the answer) stays an unknown line and is kept.
- **The notification's Nothing unusual:** `HealthEntry { check_in: NothingUnusual, had: None,
  took: None, note: None, answered: now, other: <kept> }`. With no `Had:` line, the timeline
  shows `Had: not asked` and leaves out `Missed:`.
- **`Answered:` (updated)** is local wall-clock time, exactly `YYYY-MM-DD HH:MM`: zero padded,
  one space, nothing else. `2026-12-1 9:05`, two spaces before the time, a tab, seconds or a `T`
  make the line an unknown line (vectors in `sections`).
- **Bedtime (updated):** the notification and the Today row use `bedtime_on(check_in_day, time)`,
  the same rule as the desk.
- **Health log:** `append` with `heading: null`, `blank_line_before: false`,
  `create_from_template: true` to `health_log_path(day)`, one line per record from
  `format_health_log_line`, with the marker `<!--hk:sleep:YYYY-MM-DD-->`,
  `<!--hk:<workout UUID>-->` or `<!--hk:vitals:YYYY-MM-DD-->`. **(updated)** A missing file is made
  from `health_log_seed(path)` (the title line), so the records sit directly under the title; the
  phone applies the same seed to its own copy. A line already there is a no-op. Sleep is dated by
  the wake day. The timeline uses the last line for a marker.
- **Ask on the phone:** the conventions file is `routines/health/conventions.md`. Its sample day
  is pinned to the timeline's real output by a desk test.

## 3. Notes for Phase 3 from the Phase 2 review rounds

From review round 1 ("Notes"):

- **API change for Phase 3:** `health_section_operation` and `place_health_section` now return
  `Result<_, HealthPlacementError>`. `health.json` `build` vectors gained `refused_line` and the
  operation value `refused`, plus a new top-level `bedtime` list. New public items:
  `bedtime_on`, `HealthPlacementError`.
- **The fail-closed wall walls more than before by design:** code samples that mention `#health`,
  a whole paragraph or item around a tagged line, and the lazy continuation right under a tagged
  item (pinned: `<!--\n- migraine #health\n-->\nok` → `<!--\n`). This is the desk's bridge; the
  phone doesn't port it.

From review round 2 ("Notes for Phase 3"):

- `place_health_section` / `health_section_operation` can now return an `append` with an
  `after` anchor, for the case where the note has a Health heading at another level. The `build`
  vectors pin the exact result.
- The README pins the blank-line merge in the person's block, and the 32-bit limit on log
  numbers.

From review round 3:

- The fallback placement goes to the end of the note when the last line before
  `# Daily Closure` is inside a fence, closes a comment opened on an earlier line, or is only a
  comment; a line with words and a trailing comment is an ordinary anchor (round 4). Four
  `build` vectors pin it.
- Not verified on any machine yet: the Swift and Go suites. The Phase 1 and Phase 2 work ran on a
  Linux desk without `swift` or Go.

## 4. The phone's write fixtures (§11.2, §11.3)

Hand cases in the existing write-fixture shape (`fixtures/v1/README.md`, "Case files"), so the
Swift runner already reads them: `before`, `seed`, `write`, `after`, `outcome`,
`effect_present_before`, `effect_present_after`, then the same write applied to `after` is a
`noop`.

| File | What it pins |
| --- | --- |
| `fixtures/v1/replace_section/hand-health-check-in-replaces-the-section-against-a-current-base.json` | the check-in replacing `## Health` (level 2, ordinal 0) against the current hash → `applied` |
| `fixtures/v1/replace_section/hand-health-check-in-against-a-stale-base-keeps-both.json` | the same against a stale base → `kept_both`, the new version after V34 rule 8's blank line plus the body's own leading one (two blank lines until the next answer replaces the section); the parser takes the later `Answered:` |
| `fixtures/v1/append/hand-health-check-in-adds-the-section-to-an-existing-note.json` | `append` with heading `Health` adding the section before `# Daily Closure` → `section_added` |
| `fixtures/v1/append/hand-health-check-in-creates-the-note-from-its-template.json` | the same on a missing note, from the expanded daily template as `seed` → `created` |
| `fixtures/v1/append/hand-health-check-in-anchored-fallback-lands-before-the-closure.json` | the whole-note `append` with an `after` anchor, when the note's only Health heading is the person's `### Health` → `applied` |
| `fixtures/v1/append/hand-health-check-in-meets-a-section-the-phone-has-not-seen.json` | **(new)** the phone's section-creating `append` (answered 21:42) applied to a note whose `## Health` already holds the desk's answer (21:10) → `applied`, the second answer below the first; the parse takes 21:42 and placing the next answer leaves one version |
| `fixtures/v1/append/hand-health-log-creates-the-file-with-its-title.json` | a log line on a missing file, `seed` = `health_log_seed` → `created` |
| `fixtures/v1/append/hand-health-log-appends-to-the-existing-file.json` | a second line under the first → `applied` |
| `fixtures/v1/append/hand-health-log-repeated-line-is-a-noop.json` | a line already in the file → `noop` |

`tests/fixtures.rs::health_write_cases_agree_with_the_builder` checks that the check-in writes are
exactly what `health_section_operation` builds, that the log seed is `health_log_seed`, and that
every log line parses. V33 §14 gained the two rows for these writes (`daily/<day>.md` under
`## Health`, `health/log/YYYY-MM.md`).

