//! The Health Routine's file grammars (spec `thock/specs/v59-health-routine.md`
//! §6): the check-in definition (`health/check-in.md`), the medications note
//! (`health/medications.md`) and when a medication is expected, the
//! `## Health` section a check-in writes into the daily note, and the lines of
//! `health/log/YYYY-MM.md`, energy readings among them, and when an energy
//! prompt is open (`thock/specs/v63-energy-check-in.md` §5). The desk and the
//! phone read and write these files through this module, so both agree on
//! every byte.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Weekday};

use crate::apply::{CONFLICT_MARKER, apply};
use crate::markdown::{
    Document, HeadingLine, heading_key, line_hash, normalize_line, section_hash, strip_checkbox,
    strip_list_marker,
};
use crate::reminder::{parse_clock, parse_iso_date, trailing_comments_start};
use crate::write::{Anchor, Heading, Operation, Write};

/// The heading a check-in owns in the daily note.
pub const HEALTH_HEADING: &str = "Health";
/// Where the check-in's questions live, vault-relative.
pub const CHECK_IN_PATH: &str = "health/check-in.md";
/// Where the medications live, vault-relative.
pub const MEDICATIONS_PATH: &str = "health/medications.md";
/// The folder of the phone's Apple Health records, one file per month.
pub const HEALTH_LOG_DIR: &str = "health/log";
/// Before this hour a check-in belongs to the previous day, since bedtime can
/// pass midnight (§8.1).
pub const DAY_ROLLOVER_HOUR: u32 = 4;
/// The most energy prompts a day: the earliest four times are kept.
pub const MAX_ENERGY_TIMES: usize = 4;
/// The lowest energy level, drained.
pub const ENERGY_MIN: u8 = 1;
/// The highest energy level, full.
pub const ENERGY_MAX: u8 = 5;
/// How long an energy prompt stays open at most.
pub const ENERGY_SLOT_HOURS: i64 = 2;
/// How long before its time a reading still answers a slot.
pub const ENERGY_EARLY_MINUTES: i64 = 30;

const NOTHING_UNUSUAL: &str = "nothing unusual";
const NOTHING: &str = "nothing";
const ANSWERED_FORMAT: &str = "%Y-%m-%d %H:%M";

/// When the bedtime prompt rings (§6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bedtime {
    At(NaiveTime),
    /// `Bedtime: off`: no prompt on either device; the check-in still works
    /// by hand.
    Off,
}

impl Bedtime {
    /// 21:30, used when the line is missing or can't be read.
    pub fn default_time() -> NaiveTime {
        NaiveTime::from_hms_opt(21, 30, 0).unwrap_or(NaiveTime::MIN)
    }
}

impl Default for Bedtime {
    fn default() -> Self {
        Self::At(Self::default_time())
    }
}

/// One toggle of the check-in: the label as written and its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckInItem {
    pub label: String,
    pub key: String,
}

/// `health/check-in.md` read (§6.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckInDefinition {
    pub bedtime: Bedtime,
    pub symptoms: Vec<CheckInItem>,
    pub exposures: Vec<CheckInItem>,
    /// When to ask about energy, sorted, each once, at most four. Empty is no
    /// prompt (V63 §5.1).
    pub energy: Vec<NaiveTime>,
}

/// A label's key: lowercased, every run of characters that are not letters
/// or digits turned into one `-`, with none at either end.
/// `Caffeine after 14:00` → `caffeine-after-14-00`.
pub fn health_key(label: &str) -> String {
    let mut key = String::with_capacity(label.len());
    for character in label.chars() {
        if character.is_alphanumeric() {
            key.extend(character.to_lowercase());
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    while key.ends_with('-') {
        key.pop();
    }
    key
}

/// Reads `health/check-in.md`. A missing heading is an empty list; a missing
/// or unreadable `Bedtime:` is 21:30.
pub fn parse_check_in(text: &str) -> CheckInDefinition {
    let document = Document::split(text);
    let protected = document.protected();
    let mut bedtime = None;
    let mut energy = None;
    for (index, line) in document.lines.iter().enumerate() {
        if protected.get(index).copied().unwrap_or(false) {
            continue;
        }
        if bedtime.is_none()
            && let Some(value) = field_value(&line.text, "bedtime")
        {
            bedtime = Some(parse_bedtime(value));
        }
        if energy.is_none()
            && let Some(value) = field_value(&line.text, "energy")
        {
            energy = Some(parse_energy_times(value));
        }
        if bedtime.is_some() && energy.is_some() {
            break;
        }
    }
    CheckInDefinition {
        bedtime: bedtime.unwrap_or_default(),
        symptoms: section_items(&document, "symptoms"),
        exposures: section_items(&document, "exposures"),
        energy: energy.unwrap_or_default(),
    }
}

/// An `Energy:` value: comma-separated clock times, unreadable ones skipped,
/// sorted, each once, the earliest four. `off` is none.
fn parse_energy_times(value: &str) -> Vec<NaiveTime> {
    if value.eq_ignore_ascii_case("off") {
        return Vec::new();
    }
    let mut times: Vec<NaiveTime> = value
        .split(',')
        .filter_map(|entry| parse_clock(entry.trim()))
        .collect();
    times.sort();
    times.dedup();
    times.truncate(MAX_ENERGY_TIMES);
    times
}

fn parse_bedtime(value: &str) -> Bedtime {
    if value.eq_ignore_ascii_case("off") {
        return Bedtime::Off;
    }
    parse_clock(value).map_or_else(Bedtime::default, Bedtime::At)
}

/// The unindented bullets directly under the first heading whose key is
/// `key`, each once by key, in file order.
fn section_items(document: &Document, key: &str) -> Vec<CheckInItem> {
    let headings = document.headings();
    let Some(heading) = headings
        .iter()
        .find(|heading| heading_key(&heading.text) == key)
    else {
        return Vec::new();
    };
    let section = document.section(heading);
    let protected = document.protected();
    let mut items: Vec<CheckInItem> = Vec::new();
    for index in section.start..section.own_end {
        if protected.get(index).copied().unwrap_or(false) {
            continue;
        }
        let Some(line) = document.lines.get(index) else {
            continue;
        };
        let Some(label) = bullet_text(&line.text) else {
            continue;
        };
        let key = health_key(&label);
        if key.is_empty() || items.iter().any(|item| item.key == key) {
            continue;
        }
        items.push(CheckInItem { label, key });
    }
    items
}

/// The text of an unindented `-`, `*` or `+` bullet, without a checkbox or
/// trailing comments, trimmed.
fn bullet_text(line: &str) -> Option<String> {
    let rest = ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))?;
    let rest = strip_checkbox(rest.trim_start());
    let text = rest[..trailing_comments_start(rest)].trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// `Key: value` (optionally a list item), the key compared without case.
fn field_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let text = strip_list_marker(line.trim_start());
    let (name, value) = text.split_once(':')?;
    name.trim().eq_ignore_ascii_case(key).then(|| value.trim())
}

/// When a medication is taken (§6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    Daily,
    AsNeeded,
    /// The weekdays it is taken on, Monday first, each once.
    Days(Vec<Weekday>),
}

impl Schedule {
    /// `daily`, `as needed`, `weekdays`, or a comma list of `mon`…`sun` (full
    /// names too). Anything else is `daily`, the default.
    pub fn parse(value: &str) -> Self {
        let value = value.trim().to_lowercase();
        match value.as_str() {
            "" | "daily" | "every day" => return Self::Daily,
            "as needed" | "as-needed" => return Self::AsNeeded,
            "weekdays" => {
                return Self::Days(vec![
                    Weekday::Mon,
                    Weekday::Tue,
                    Weekday::Wed,
                    Weekday::Thu,
                    Weekday::Fri,
                ]);
            }
            _ => {}
        }
        let mut days = Vec::new();
        for part in value.split(',') {
            let Some(day) = parse_weekday(part.trim()) else {
                return Self::Daily;
            };
            if !days.contains(&day) {
                days.push(day);
            }
        }
        days.sort_by_key(|day| day.num_days_from_monday());
        Self::Days(days)
    }

    fn includes(&self, day: Weekday) -> bool {
        match self {
            Self::Daily => true,
            Self::AsNeeded => false,
            Self::Days(days) => days.contains(&day),
        }
    }
}

fn parse_weekday(text: &str) -> Option<Weekday> {
    const DAYS: [(&str, Weekday); 7] = [
        ("monday", Weekday::Mon),
        ("tuesday", Weekday::Tue),
        ("wednesday", Weekday::Wed),
        ("thursday", Weekday::Thu),
        ("friday", Weekday::Fri),
        ("saturday", Weekday::Sat),
        ("sunday", Weekday::Sun),
    ];
    if text.len() < 3 {
        return None;
    }
    DAYS.iter()
        .find(|(name, _)| name.starts_with(text))
        .map(|(_, day)| *day)
}

/// One `##` section of `health/medications.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Medication {
    /// The heading as written.
    pub name: String,
    /// `health_key(name)`: what `Took:` and `Missed:` list.
    pub key: String,
    pub dose: Option<String>,
    pub schedule: Schedule,
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
    /// Every other `- Key: value` line, kept as written and ignored.
    pub other: Vec<(String, String)>,
}

impl Medication {
    /// Taken in this period at all: `day` is within `Since:`…`Until:`. Active
    /// medications are offered in the check-in, `as needed` ones included.
    pub fn is_active(&self, day: NaiveDate) -> bool {
        self.since.is_none_or(|since| since <= day) && self.until.is_none_or(|until| day <= until)
    }

    /// Expected on `day`: active and scheduled for its weekday. `as needed`
    /// is never expected, so never missed.
    pub fn is_expected(&self, day: NaiveDate) -> bool {
        self.is_active(day) && self.schedule.includes(day.weekday())
    }
}

/// Reads `health/medications.md`: one medication per level-2 heading, each
/// once by key, in file order.
pub fn parse_medications(text: &str) -> Vec<Medication> {
    let document = Document::split(text);
    let protected = document.protected();
    let mut medications: Vec<Medication> = Vec::new();
    for heading in document.headings() {
        if heading.level != 2 {
            continue;
        }
        let key = health_key(&heading.text);
        if key.is_empty() || medications.iter().any(|medication| medication.key == key) {
            continue;
        }
        let section = document.section(&heading);
        let mut medication = Medication {
            name: heading.text.trim().to_string(),
            key,
            dose: None,
            schedule: Schedule::Daily,
            since: None,
            until: None,
            other: Vec::new(),
        };
        for index in section.start..section.own_end {
            if protected.get(index).copied().unwrap_or(false) {
                continue;
            }
            let Some(text) = document
                .lines
                .get(index)
                .and_then(|line| bullet_text(&line.text))
            else {
                continue;
            };
            let Some((name, value)) = text.split_once(':') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            match name.to_lowercase().as_str() {
                "dose" => medication.dose = Some(value.to_string()),
                "schedule" => medication.schedule = Schedule::parse(value),
                "since" => medication.since = parse_iso_date(value),
                "until" => medication.until = parse_iso_date(value),
                _ => medication.other.push((name.to_string(), value.to_string())),
            }
        }
        medications.push(medication);
    }
    medications
}

/// The day a check-in made at `now` belongs to: the calendar day, or the one
/// before it before 04:00.
pub fn check_in_day(now: NaiveDateTime) -> NaiveDate {
    if now.hour() < DAY_ROLLOVER_HOUR {
        now.date() - Duration::days(1)
    } else {
        now.date()
    }
}

/// When the bedtime prompt for the check-in `day` is due: `time` on that day,
/// or on the next calendar day when it is before 04:00 (a bedtime past
/// midnight belongs to the evening before).
pub fn bedtime_on(day: NaiveDate, time: NaiveTime) -> NaiveDateTime {
    if time.hour() < DAY_ROLLOVER_HOUR {
        (day + Duration::days(1)).and_time(time)
    } else {
        day.and_time(time)
    }
}

/// The first answer of a check-in (§6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckIn {
    NothingUnusual,
    /// Symptom keys, in the order they were ticked or written.
    Symptoms(Vec<String>),
}

/// A `## Health` section read (§6.3). `None` on `had`/`took` means the line
/// is absent (the question wasn't asked, or no medication was active);
/// an empty list means `nothing`. Values are keys: a hand-written
/// `Headache` reads as `headache`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealthEntry {
    pub check_in: Option<CheckIn>,
    pub had: Option<Vec<String>>,
    pub took: Option<Vec<String>>,
    pub note: Option<String>,
    pub answered: Option<NaiveDateTime>,
    /// Everything else in the section, as one block of lines as written
    /// (`- Asked:` lines, a second copy of a known line other than a
    /// `- Check-in:` after `Answered:`, prose, a
    /// subsection, a fenced block), blank lines inside it included. Kept
    /// below the known lines, after one blank line, on rewrite.
    pub other: Vec<String>,
}

/// Why a check-in can't be placed in a note.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HealthPlacementError {
    /// The section would land where the note's own parse can't see it,
    /// such as inside a code fence that never closes (opened on this line,
    /// counting from 1), so every save would add another copy.
    #[error(
        "the note has a code block that never closes (line {0}); close it, then check in again"
    )]
    Unreachable(usize),
}

/// The note's check-in heading: the first level-2 heading named `Health`
/// that a V34 write naming `Health` can reach, with its ordinal among that
/// write's matches. A `Health` heading at another level is the person's own.
fn check_in_heading(document: &Document) -> Option<(HeadingLine, usize)> {
    let headings = document.headings();
    let matches = health_heading_matches(&headings);
    matches
        .iter()
        .enumerate()
        .find(|(_, heading)| heading.level == 2)
        .map(|(ordinal, heading)| ((*heading).clone(), ordinal))
}

/// The headings a write naming `Health` matches, as `Document::resolve`
/// finds them: exact text first, else by heading key.
fn health_heading_matches(headings: &[HeadingLine]) -> Vec<&HeadingLine> {
    let wanted = HEALTH_HEADING.to_lowercase();
    let exact: Vec<&HeadingLine> = headings
        .iter()
        .filter(|heading| heading.text.trim().to_lowercase() == wanted)
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let key = heading_key(HEALTH_HEADING);
    headings
        .iter()
        .filter(|heading| heading_key(&heading.text) == key)
        .collect()
}

/// The line a whole-note `append` lands after to sit where a new `## Health`
/// heading would (V34 rule 4): the last line with words before the first
/// level-1 heading that is not the note's first (`# Daily Closure`). `None`
/// when there is no such heading, so the append goes at the end.
fn before_agent_section(document: &Document) -> Option<Anchor> {
    let headings = document.headings();
    let first_row = headings.first()?.index;
    let agent = headings
        .iter()
        .find(|heading| heading.level == 1 && heading.index != first_row)?;
    // When the last thing before the closure is a block the rules can't
    // anchor on (a fence, a comment), an anchor above it would pull the
    // person's block into the check-in's section: go to the end instead.
    let protected = document.protected();
    let last_content = (0..agent.index).rev().find(|index| {
        document
            .lines
            .get(*index)
            .is_some_and(|line| !line.is_blank())
    })?;
    // A comment block: a line that closes a comment opened on an earlier
    // line, or a line that is nothing but a comment. A line with words and
    // a trailing comment (`- [ ] call <!--rem:…-->`) is an ordinary anchor.
    let in_comment = document.lines.get(last_content).is_some_and(|line| {
        let text = line.text.trim_end();
        let closes_earlier = text.ends_with("-->") && !text.contains("<!--");
        let only_comment = text[..trailing_comments_start(text)].trim().is_empty();
        closes_earlier || only_comment
    });
    if protected.get(last_content).copied().unwrap_or(false) || in_comment {
        return None;
    }
    let named = |text: &str| !normalize_line(text).is_empty();
    let candidates: Vec<(usize, &str)> = document
        .matchable(&document.whole())
        .into_iter()
        .filter(|(index, text)| *index < agent.index && named(text))
        .collect();
    let (_, anchor) = *candidates.last()?;
    let hash = line_hash(anchor);
    let ordinal = candidates
        .iter()
        .filter(|(_, text)| line_hash(text) == hash)
        .count()
        - 1;
    Some(Anchor {
        line_hash: hash,
        ordinal,
    })
}

/// The note's `## Health` check-in, or `None` when the note has no such
/// heading. When the section holds more than one answer (sync kept both
/// sides, `<!--thock:also-->` on the first line of the second, or a
/// `- Check-in:` line repeats after an `Answered:`), the one with the later `Answered:` wins,
/// the later one in the file on a tie. Unknown lines are kept from every
/// version; a later version's lines already kept from an earlier one are
/// dropped, and the versions' blocks are joined by a blank line.
pub fn parse_health_section(note: &str) -> Option<HealthEntry> {
    let versions = health_section_versions(note)?;
    let mut best: Option<HealthEntry> = None;
    let mut other: Vec<String> = Vec::new();
    for version in versions {
        let mut added: Vec<String> = version
            .other
            .iter()
            .filter(|line| line.trim().is_empty() || !other.contains(line))
            .cloned()
            .collect();
        trim_blank_lines(&mut added);
        if !added.is_empty() {
            if !other.is_empty() {
                other.push(String::new());
            }
            other.extend(added);
        }
        let newer = match &best {
            None => true,
            Some(current) => version.answered >= current.answered,
        };
        if newer {
            best = Some(version);
        }
    }
    best.map(|mut entry| {
        entry.other = other;
        entry
    })
}

fn trim_blank_lines(lines: &mut Vec<String>) {
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let leading = lines
        .iter()
        .take_while(|line| line.trim().is_empty())
        .count();
    lines.drain(..leading);
}

/// Every version of the note's `## Health` section, in file order: one, or
/// more when sync kept both sides of a conflict or a `- Check-in:` line
/// repeats after an `Answered:`.
pub fn health_section_versions(note: &str) -> Option<Vec<HealthEntry>> {
    let document = Document::split(note);
    let (heading, _) = check_in_heading(&document)?;
    let section = document.section(&heading);
    let protected = document.protected();
    let mut versions = vec![HealthEntry::default()];
    for index in section.start..section.body_end {
        let Some(line) = document.lines.get(index) else {
            continue;
        };
        let is_protected = protected.get(index).copied().unwrap_or(false);
        if line.is_blank() {
            // Blank lines on both sides of a known line would meet once it
            // moves out of the block; one is kept.
            if let Some(entry) = versions.last_mut()
                && entry
                    .other
                    .last()
                    .is_some_and(|last| !last.trim().is_empty() || is_protected)
            {
                entry.other.push(line.text.clone());
            }
            continue;
        }
        let (text, conflicted) = match line.text.trim_end().strip_suffix(CONFLICT_MARKER) {
            Some(rest) if !is_protected => (rest.trim_end().to_string(), true),
            _ => (line.text.clone(), false),
        };
        if conflicted
            && versions
                .last()
                .is_some_and(|entry| *entry != HealthEntry::default())
        {
            if let Some(entry) = versions.last_mut() {
                trim_blank_lines(&mut entry.other);
            }
            versions.push(HealthEntry::default());
        }
        // A repeated `- Check-in:` after `Answered:` begins a second answer: a
        // phone append that couldn't see this section lands below it. Every
        // built answer starts with that line; other repeats are the person's.
        if !is_protected
            && let Some(entry) = versions.last()
            && entry.answered.is_some()
            && entry.check_in.is_some()
            && starts_an_answer(text.trim_end())
        {
            if let Some(entry) = versions.last_mut() {
                trim_blank_lines(&mut entry.other);
            }
            versions.push(HealthEntry::default());
        }
        let Some(entry) = versions.last_mut() else {
            continue;
        };
        if is_protected || !read_known_line(entry, text.trim_end()) {
            entry.other.push(text);
        }
    }
    for version in &mut versions {
        trim_blank_lines(&mut version.other);
    }
    Some(versions)
}

/// Whether `line` is a readable `- Check-in:` line.
fn starts_an_answer(line: &str) -> bool {
    let mut entry = HealthEntry::default();
    read_known_line(&mut entry, line) && entry.check_in.is_some()
}

/// Fills one known field of `entry` from `line`; `false` when the line is
/// not a known field or the field is already set.
fn read_known_line(entry: &mut HealthEntry, line: &str) -> bool {
    let Some(rest) = ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))
    else {
        return false;
    };
    let Some((name, value)) = rest.split_once(':') else {
        return false;
    };
    let value = value.trim();
    match name.trim().to_lowercase().as_str() {
        "check-in" if entry.check_in.is_none() => {
            entry.check_in = Some(if value.eq_ignore_ascii_case(NOTHING_UNUSUAL) {
                CheckIn::NothingUnusual
            } else {
                CheckIn::Symptoms(read_keys(value))
            });
        }
        "had" if entry.had.is_none() => entry.had = Some(read_keys(value)),
        "took" if entry.took.is_none() => entry.took = Some(read_keys(value)),
        "note" if entry.note.is_none() => entry.note = Some(value.to_string()),
        "answered" if entry.answered.is_none() => {
            let Some(answered) = parse_answered(value) else {
                return false;
            };
            entry.answered = Some(answered);
        }
        _ => return false,
    }
    true
}

/// An `Answered:` value: exactly `YYYY-MM-DD HH:MM`, zero padded, one space.
fn parse_answered(value: &str) -> Option<NaiveDateTime> {
    let shape = value.len() == 16
        && value.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b' ',
            13 => byte == b':',
            _ => byte.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    NaiveDateTime::parse_from_str(value, ANSWERED_FORMAT).ok()
}

/// The comma-separated values folded to keys, each once, in order.
fn read_keys(value: &str) -> Vec<String> {
    if value.eq_ignore_ascii_case(NOTHING) {
        return Vec::new();
    }
    let mut keys: Vec<String> = Vec::new();
    for key in value.split(',').map(health_key) {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// The body of a `## Health` section for `entry`, starting with the blank
/// line under the heading: the known lines in their fixed order, then, after
/// one blank line, the unknown block as written.
pub fn health_section_lines(entry: &HealthEntry) -> Vec<String> {
    let mut lines = vec![String::new()];
    if let Some(check_in) = &entry.check_in {
        let value = match check_in {
            CheckIn::Symptoms(keys) if !keys.is_empty() => keys.join(", "),
            CheckIn::Symptoms(_) | CheckIn::NothingUnusual => NOTHING_UNUSUAL.to_string(),
        };
        lines.push(format!("- Check-in: {value}"));
    }
    for (name, keys) in [("Had", &entry.had), ("Took", &entry.took)] {
        if let Some(keys) = keys {
            let value = if keys.is_empty() {
                NOTHING.to_string()
            } else {
                keys.join(", ")
            };
            lines.push(format!("- {name}: {value}"));
        }
    }
    if let Some(note) = &entry.note {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        if !note.is_empty() {
            lines.push(format!("- Note: {note}"));
        }
    }
    if let Some(answered) = entry.answered {
        lines.push(format!("- Answered: {}", answered.format(ANSWERED_FORMAT)));
    }
    let mut other = entry.other.clone();
    trim_blank_lines(&mut other);
    if !other.is_empty() {
        if lines.len() > 1 {
            lines.push(String::new());
        }
        lines.extend(other);
    }
    lines
}

/// The write that puts `lines` in the note as its `## Health` section: a
/// `replace_section` against the current level-2 section when there is one;
/// else an `append` that adds the heading after the last level-2 section
/// and before any later level-1 section (`# Daily Closure`), creating the
/// note from its template when it is missing; else, when the note has a
/// `Health` heading at another level that a write naming `Health` would
/// reach, an `append` of the whole section at the end of the note. The phone
/// queues this write; the desk applies it with [`place_health_section`].
/// Refused when the placed section couldn't be read back.
pub fn health_section_operation(
    note: Option<&str>,
    lines: Vec<String>,
) -> Result<Operation, HealthPlacementError> {
    Ok(place(note, None, lines)?.0)
}

/// `note` (`None` when missing, then built from `seed`) with its `## Health`
/// section replaced by, or added as, `lines`.
pub fn place_health_section(
    note: Option<&str>,
    seed: Option<&str>,
    lines: Vec<String>,
) -> Result<String, HealthPlacementError> {
    Ok(place(note, seed, lines)?.1)
}

fn place(
    note: Option<&str>,
    seed: Option<&str>,
    lines: Vec<String>,
) -> Result<(Operation, String), HealthPlacementError> {
    let document = note.map(Document::split);
    let found = document.as_ref().and_then(check_in_heading);
    let operation = match (note, found) {
        (Some(note), Some((_, ordinal))) => {
            let heading = Heading {
                text: HEALTH_HEADING.to_string(),
                level: 2,
                ordinal,
            };
            let base_hash = section_hash(note, &heading).unwrap_or_default();
            Operation::ReplaceSection {
                heading,
                base_hash,
                lines,
            }
        }
        (_, None)
            if document.as_ref().is_some_and(|document| {
                !health_heading_matches(&document.headings()).is_empty()
            }) =>
        {
            let mut section = vec![String::new(), format!("## {HEALTH_HEADING}")];
            section.extend(lines);
            Operation::Append {
                heading: None,
                lines: section,
                placement: Default::default(),
                blank_line_before: false,
                create_from_template: false,
                after: document.as_ref().and_then(before_agent_section),
            }
        }
        _ => Operation::Append {
            heading: Some(Heading::new(HEALTH_HEADING)),
            lines,
            placement: Default::default(),
            blank_line_before: false,
            create_from_template: true,
            after: None,
        },
    };
    let text = apply(note, &Write::new("", "", operation.clone()), seed).text;
    if check_in_heading(&Document::split(&text)).is_none() {
        let opener = Document::split(&text).open_fence_at_end().unwrap_or(0);
        return Err(HealthPlacementError::Unreachable(opener + 1));
    }
    Ok((operation, text))
}

/// One line of `health/log/YYYY-MM.md` (§6.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthLogLine {
    /// The day the record belongs to; a night's sleep is dated by the wake
    /// day.
    pub date: NaiveDate,
    pub record: HealthRecord,
    /// The text of the trailing `<!--hk:…-->` marker, without `hk:`.
    pub marker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthRecord {
    Sleep(Sleep),
    Workout(Workout),
    Vitals(Vitals),
    Energy(Energy),
}

/// A self-reported energy level at the minute it was answered (V63 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Energy {
    pub time: NaiveTime,
    /// From 1 (drained) to 5 (full).
    pub level: u8,
}

/// Durations are whole minutes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sleep {
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub asleep: u32,
    pub deep: Option<u32>,
    pub rem: Option<u32>,
    pub core: Option<u32>,
    pub awake: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workout {
    /// Lowercased and hyphenated: `cycling`, `traditional-strength-training`.
    pub activity: String,
    pub start: NaiveTime,
    pub minutes: u32,
    pub energy_kcal: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vitals {
    pub resting_heart_rate: Option<u32>,
    pub heart_rate_variability: Option<u32>,
    pub steps: Option<u32>,
    pub active_kcal: Option<u32>,
}

const MARKER_OPEN: &str = "<!--hk:";
const MARKER_CLOSE: &str = "-->";

/// Reads one log line, or `None` when it isn't a record (the title, a blank
/// line, prose, a malformed record).
pub fn parse_health_log_line(line: &str) -> Option<HealthLogLine> {
    let rest = line.trim().strip_prefix("- ")?;
    let (body, marker) = match rest.rfind(MARKER_OPEN) {
        Some(open) if rest.ends_with(MARKER_CLOSE) => {
            let inner = rest.get(open + MARKER_OPEN.len()..rest.len() - MARKER_CLOSE.len())?;
            if inner.is_empty() || inner.contains(MARKER_CLOSE) {
                return None;
            }
            (rest[..open].trim_end(), Some(inner.to_string()))
        }
        _ => (rest, None),
    };
    let mut tokens = body.split_whitespace();
    let date = parse_iso_date(tokens.next()?)?;
    let kind = tokens.next()?;
    let tokens: Vec<&str> = tokens.collect();
    let record = match kind {
        "sleep" => HealthRecord::Sleep(parse_sleep(&tokens)?),
        "workout" => HealthRecord::Workout(parse_workout(&tokens)?),
        "vitals" => HealthRecord::Vitals(parse_vitals(&tokens)?),
        "energy" => HealthRecord::Energy(parse_energy(&tokens)?),
        _ => return None,
    };
    Some(HealthLogLine {
        date,
        record,
        marker,
    })
}

fn parse_sleep(tokens: &[&str]) -> Option<Sleep> {
    let (range, pairs) = tokens.split_first()?;
    let (start, end) = range.split_once('–').or_else(|| range.split_once('-'))?;
    let mut sleep = Sleep {
        start: parse_clock(start)?,
        end: parse_clock(end)?,
        asleep: 0,
        deep: None,
        rem: None,
        core: None,
        awake: None,
    };
    let mut asleep = None;
    for pair in pairs.chunks(2) {
        let [name, value] = pair else {
            return None;
        };
        // An unknown name is skipped with its value, whatever its shape.
        let slot = match *name {
            "asleep" => &mut asleep,
            "deep" => &mut sleep.deep,
            "rem" => &mut sleep.rem,
            "core" => &mut sleep.core,
            "awake" => &mut sleep.awake,
            _ => continue,
        };
        *slot = Some(parse_duration(value)?);
    }
    sleep.asleep = asleep?;
    Some(sleep)
}

fn parse_workout(tokens: &[&str]) -> Option<Workout> {
    let [activity, start, minutes, rest @ ..] = tokens else {
        return None;
    };
    let energy_kcal = match rest {
        [] => None,
        [energy] => Some(parse_with_unit(energy, "kcal")?),
        _ => return None,
    };
    if activity.is_empty() || activity.chars().any(char::is_uppercase) {
        return None;
    }
    Some(Workout {
        activity: activity.to_string(),
        start: parse_clock(start)?,
        minutes: parse_with_unit(minutes, "min")?,
        energy_kcal,
    })
}

fn parse_vitals(tokens: &[&str]) -> Option<Vitals> {
    let mut vitals = Vitals::default();
    for pair in tokens.chunks(2) {
        let [name, value] = pair else {
            return None;
        };
        match *name {
            "rhr" => vitals.resting_heart_rate = Some(parse_with_unit(value, "")?),
            "hrv" => vitals.heart_rate_variability = Some(parse_with_unit(value, "")?),
            "steps" => vitals.steps = Some(parse_with_unit(value, "")?),
            "active" => vitals.active_kcal = Some(parse_with_unit(value, "kcal")?),
            _ => {}
        }
    }
    Some(vitals)
}

fn parse_energy(tokens: &[&str]) -> Option<Energy> {
    let [time, level] = tokens else {
        return None;
    };
    let level = match level.as_bytes() {
        [digit] => digit.checked_sub(b'0')?,
        _ => return None,
    };
    if !(ENERGY_MIN..=ENERGY_MAX).contains(&level) {
        return None;
    }
    Some(Energy {
        time: parse_clock(time)?,
        level,
    })
}

/// ASCII digits followed by `unit` (empty for a bare number): no sign, no
/// decimals.
fn parse_with_unit(token: &str, unit: &str) -> Option<u32> {
    let digits = token.strip_suffix(unit)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `6h52` → 412 minutes; minutes are always two digits.
fn parse_duration(token: &str) -> Option<u32> {
    let (hours, minutes) = token.split_once('h')?;
    if hours.is_empty()
        || minutes.len() != 2
        || !hours
            .bytes()
            .chain(minutes.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let minutes: u32 = minutes.parse().ok()?;
    if minutes >= 60 {
        return None;
    }
    hours
        .parse::<u32>()
        .ok()?
        .checked_mul(60)?
        .checked_add(minutes)
}

/// `412` → `6h52`.
pub fn format_duration(minutes: u32) -> String {
    format!("{}h{:02}", minutes / 60, minutes % 60)
}

/// The line for a record, with its `- ` list marker. Values that are `None`
/// are left out.
pub fn format_health_log_line(line: &HealthLogLine) -> String {
    let mut text = format!("- {}", line.date.format("%Y-%m-%d"));
    match &line.record {
        HealthRecord::Sleep(sleep) => {
            text.push_str(&format!(
                " sleep {}–{} asleep {}",
                sleep.start.format("%H:%M"),
                sleep.end.format("%H:%M"),
                format_duration(sleep.asleep)
            ));
            for (name, value) in [
                ("deep", sleep.deep),
                ("rem", sleep.rem),
                ("core", sleep.core),
                ("awake", sleep.awake),
            ] {
                if let Some(value) = value {
                    text.push_str(&format!(" {name} {}", format_duration(value)));
                }
            }
        }
        HealthRecord::Workout(workout) => {
            text.push_str(&format!(
                " workout {} {} {}min",
                workout.activity,
                workout.start.format("%H:%M"),
                workout.minutes
            ));
            if let Some(energy) = workout.energy_kcal {
                text.push_str(&format!(" {energy}kcal"));
            }
        }
        HealthRecord::Vitals(vitals) => {
            text.push_str(" vitals");
            for (name, value) in [
                ("rhr", vitals.resting_heart_rate),
                ("hrv", vitals.heart_rate_variability),
                ("steps", vitals.steps),
            ] {
                if let Some(value) = value {
                    text.push_str(&format!(" {name} {value}"));
                }
            }
            if let Some(active) = vitals.active_kcal {
                text.push_str(&format!(" active {active}kcal"));
            }
        }
        HealthRecord::Energy(energy) => {
            text.push_str(&format!(
                " energy {} {}",
                energy.time.format("%H:%M"),
                energy.level
            ));
        }
    }
    if let Some(marker) = &line.marker {
        text.push_str(&format!(" {MARKER_OPEN}{marker}{MARKER_CLOSE}"));
    }
    text
}

/// The title line a new log file starts with: `# Health log 2026-12`.
pub fn health_log_title(month: NaiveDate) -> String {
    format!("# Health log {}", month.format("%Y-%m"))
}

/// The seed a health log write creates its file from (V59 §11.3): the
/// title line of `health/log/YYYY-MM.md`, or `None` for any other path. The
/// desk hands it to `apply` for an `append` with `create_from_template`, as
/// it hands a daily note its template.
pub fn health_log_seed(path: &str) -> Option<String> {
    let name = path.strip_prefix(HEALTH_LOG_DIR)?.strip_prefix('/')?;
    let month = name.strip_suffix(".md")?;
    let day = NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").ok()?;
    (month.len() == 7).then(|| format!("{}\n", health_log_title(day)))
}

/// The vault-relative log file for the month of `day`.
pub fn health_log_path(day: NaiveDate) -> String {
    format!("{HEALTH_LOG_DIR}/{}.md", day.format("%Y-%m"))
}

/// The log line for an energy reading answered at `at`: its calendar day and
/// minute, with no marker.
pub fn energy_log_line(at: NaiveDateTime, level: u8) -> String {
    format_health_log_line(&HealthLogLine {
        date: at.date(),
        record: HealthRecord::Energy(Energy {
            time: NaiveTime::from_hms_opt(at.hour(), at.minute(), 0).unwrap_or(NaiveTime::MIN),
            level,
        }),
        marker: None,
    })
}

/// When each energy reading in a log was answered, in file order.
pub fn energy_readings(log: &str) -> Vec<NaiveDateTime> {
    log.lines()
        .filter_map(parse_health_log_line)
        .filter_map(|line| match line.record {
            HealthRecord::Energy(energy) => Some(line.date.and_time(energy.time)),
            _ => None,
        })
        .collect()
}

/// The energy slot that is open and unanswered at `now`, as the day and time
/// it was asked for (V63 §5.3). A slot at `T` is open from `T` until the
/// earlier of `T + 2h` and the next slot; it is answered by a reading from
/// `T - 30min` up to its close. Slots carry over midnight, so a 23:00 slot is
/// still open at 00:30.
pub fn open_energy_slot(
    times: &[NaiveTime],
    readings: &[NaiveDateTime],
    now: NaiveDateTime,
) -> Option<NaiveDateTime> {
    let mut times = times.to_vec();
    times.sort();
    times.dedup();
    let starts: Vec<NaiveDateTime> = [-1, 0, 1]
        .into_iter()
        .map(|offset| now.date() + Duration::days(offset))
        .flat_map(|day| times.iter().map(move |time| day.and_time(*time)))
        .collect();
    starts.iter().enumerate().find_map(|(index, start)| {
        let mut close = *start + Duration::hours(ENERGY_SLOT_HOURS);
        if let Some(next) = starts.get(index + 1) {
            close = close.min(*next);
        }
        let opens_from = *start - Duration::minutes(ENERGY_EARLY_MINUTES);
        let open = *start <= now && now < close;
        let answered = readings
            .iter()
            .any(|reading| opens_from <= *reading && *reading < close);
        (open && !answered).then_some(*start)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn keys_fold_punctuation_into_single_dashes() {
        assert_eq!(health_key("Caffeine after 14:00"), "caffeine-after-14-00");
        assert_eq!(health_key("  **Brain fog**!"), "brain-fog");
        assert_eq!(health_key("Café"), "café");
        assert_eq!(health_key("—"), "");
    }

    #[test]
    fn the_rollover_keeps_a_late_check_in_on_its_evening() {
        let at = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        assert_eq!(check_in_day(at("2026-12-12 03:59")), day("2026-12-11"));
        assert_eq!(check_in_day(at("2026-12-12 04:00")), day("2026-12-12"));
    }

    #[test]
    fn a_built_section_reads_back_the_same() {
        let entry = HealthEntry {
            check_in: Some(CheckIn::Symptoms(vec!["headache".into()])),
            had: Some(vec![]),
            took: Some(vec!["vitamin-d3".into()]),
            note: Some("slept\nbadly".into()),
            answered: NaiveDateTime::parse_from_str("2026-12-11 21:42", ANSWERED_FORMAT).ok(),
            other: vec!["- Asked: why".into()],
        };
        let note = place_health_section(None, None, health_section_lines(&entry)).unwrap();
        let mut expected = entry;
        expected.note = Some("slept badly".into());
        assert_eq!(parse_health_section(&note), Some(expected));
    }
}
