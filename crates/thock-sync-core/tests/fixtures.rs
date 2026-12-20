//! The language-neutral fixtures of spec §9.2, and the generator that writes
//! them. `cargo test -p thock_sync_core` verifies the files on disk; running
//! with `THOCK_SYNC_CORE_WRITE_FIXTURES=1` regenerates the `gen-*` files after
//! asserting every hand-stated expectation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use thock_sync_core::{
    Anchor, Applied, Bedtime, CheckIn, CheckInItem, Context, DailyNotes, DecisionClass, Due,
    Energy, Group, Heading, HealthEntry, HealthLogLine, HealthPlacementError, HealthRecord,
    Medication, MirrorLine, MirrorMark, Operation, Outcome, Place, Placement, ReminderConfig,
    ReminderState, Schedule, Sleep, Task, Vitals, When, Workout, Write, add_id, apply, attach,
    bedtime_on, check_in_day, close, content_hash, cut_text, decision_class, drop_token,
    effect_present, energy_log_line, energy_readings, format_health_log_line, front_matter_date,
    group, heading_key, health_key, health_log_seed, health_section_lines,
    health_section_operation, health_section_versions, is_automatic, is_reminder_path,
    is_syncable_image_path, is_syncable_path, key_check, line_date, line_hash, line_tags,
    mirror_text, normalize_tag, open, open_energy_slot, parse_check_in, parse_health_log_line,
    parse_health_section, parse_line, parse_medications, parse_note, parse_note_tags,
    parse_triage_log_line, parse_write, place_health_section, place_token, reminder_text, reopen,
    rewrite, seal_with_nonce, section_hash, snoozed_due, strip_reminder, tag_matches,
    trailing_comments_start, trailing_metadata_start,
};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1")
}

fn writing() -> bool {
    std::env::var_os("THOCK_SYNC_CORE_WRITE_FIXTURES").is_some()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Case {
    name: String,
    before: Option<String>,
    seed: Option<String>,
    write: Option<serde_json::Value>,
    after: String,
    outcome: Outcome,
    effect_present_before: bool,
    effect_present_after: bool,
}

const AREAS: [&str; 12] = [
    "append",
    "create",
    "replace_line",
    "remove_line",
    "replace_section",
    "move_block",
    "remove_block",
    "put_file",
    "move_file",
    "headings",
    "line_endings",
    "roundtrip",
];

/// The probe a `roundtrip` case applies: a write with nothing to add, which
/// must hand the bytes back untouched.
fn roundtrip_probe() -> Write {
    Write::new(
        "roundtrip",
        "note.md",
        Operation::Append {
            heading: None,
            lines: Vec::new(),
            placement: Placement::End,
            blank_line_before: false,
            create_from_template: false,
            after: None,
        },
    )
}

fn run_case(area: &str, file: &Path, case: &Case) {
    let label = format!("{area}/{}", file.display());
    let write = match &case.write {
        Some(value) => parse_write(&value.to_string())
            .unwrap_or_else(|error| panic!("{label}: write doesn't parse: {error}")),
        None => roundtrip_probe(),
    };
    let before = case.before.as_deref();
    if let Some(text) = before {
        assert_eq!(
            effect_present(text, &write),
            case.effect_present_before,
            "{label}: effect_present(before)"
        );
    }
    let applied = apply(before, &write, case.seed.as_deref());
    assert_eq!(applied.text, case.after, "{label}: after");
    assert_eq!(applied.outcome, case.outcome, "{label}: outcome");
    assert_eq!(
        effect_present(&applied.text, &write),
        case.effect_present_after,
        "{label}: effect_present(after)"
    );
    let again = apply(Some(&applied.text), &write, case.seed.as_deref());
    assert_eq!(
        again.text, applied.text,
        "{label}: second application changed the text"
    );
    assert_eq!(
        again.outcome,
        Outcome::Noop,
        "{label}: second application wasn't a noop"
    );
    if case.write.is_none() {
        assert_eq!(
            applied.text,
            case.before.clone().unwrap_or_default(),
            "{label}: roundtrip"
        );
    }
}

#[test]
fn every_fixture_passes() {
    if writing() {
        return;
    }
    let mut total = 0;
    for area in AREAS {
        let dir = fixtures_root().join(area);
        let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .collect();
        entries.sort();
        assert!(!entries.is_empty(), "no fixtures under {}", dir.display());
        for path in entries {
            let text = fs::read_to_string(&path).expect("fixture readable");
            let case: Case = serde_json::from_str(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            run_case(area, &path, &case);
            total += 1;
        }
    }
    assert!(total > 100, "only {total} fixtures");
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum HashVector {
    Line {
        line: String,
        line_hash: String,
    },
    Heading {
        text: String,
        heading_key: String,
    },
    Section {
        body: Vec<String>,
        section_hash: String,
    },
}

#[test]
fn hash_vectors_match() {
    if writing() {
        return;
    }
    let text = fs::read_to_string(fixtures_root().join("hashes.json")).expect("hashes.json");
    let vectors: Vec<HashVector> = serde_json::from_str(&text).expect("hashes.json parses");
    assert!(vectors.len() >= 30);
    for vector in vectors {
        match vector {
            HashVector::Line {
                line,
                line_hash: expected,
            } => {
                assert_eq!(line_hash(&line), expected, "line_hash({line:?})");
            }
            HashVector::Heading {
                text,
                heading_key: expected,
            } => {
                assert_eq!(heading_key(&text), expected, "heading_key({text:?})");
            }
            HashVector::Section {
                body,
                section_hash: expected,
            } => {
                let note = format!("## S\n{}\n", body.join("\n"));
                assert_eq!(
                    section_hash(&note, &Heading::new("S")),
                    Some(expected),
                    "section_hash({body:?})"
                );
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum EnvelopeVector {
    Sealed {
        key: String,
        nonce: String,
        context: serde_json::Value,
        plaintext: String,
        envelope: String,
        content_hash: String,
    },
    KeyCheck {
        key: String,
        key_check: String,
    },
}

fn context_from_value(value: &serde_json::Value) -> Context {
    match value.get("kind").and_then(|kind| kind.as_str()) {
        Some("file") => Context::File {
            path: value["path"].as_str().unwrap_or_default().to_string(),
            blob_id: value["blob_id"].as_str().unwrap_or_default().to_string(),
        },
        Some("write") => Context::Write {
            client_id: value["client_id"].as_str().unwrap_or_default().to_string(),
        },
        other => panic!("unknown context kind {other:?}"),
    }
}

fn hex32(text: &str) -> [u8; 32] {
    let bytes = hex::decode(text).expect("hex key");
    bytes.try_into().expect("32 bytes")
}

#[test]
fn envelope_vectors_match() {
    if writing() {
        return;
    }
    let text = fs::read_to_string(fixtures_root().join("envelope.json")).expect("envelope.json");
    let vectors: Vec<EnvelopeVector> = serde_json::from_str(&text).expect("envelope.json parses");
    let standard = base64::engine::general_purpose::STANDARD;
    let mut sealed = 0;
    let mut checks = 0;
    for vector in vectors {
        match vector {
            EnvelopeVector::Sealed {
                key,
                nonce,
                context,
                plaintext,
                envelope,
                content_hash: expected_hash,
            } => {
                let key = hex32(&key);
                let nonce: [u8; 12] = hex::decode(nonce)
                    .expect("hex nonce")
                    .try_into()
                    .expect("12 bytes");
                let plaintext = standard.decode(plaintext).expect("base64 plaintext");
                let envelope = standard.decode(envelope).expect("base64 envelope");
                let context = context_from_value(&context);
                assert_eq!(
                    seal_with_nonce(&key, &nonce, context.clone(), &plaintext),
                    envelope,
                    "seal {context:?}"
                );
                assert_eq!(
                    open(&key, context.clone(), &envelope),
                    Ok(plaintext),
                    "open {context:?}"
                );
                assert_eq!(content_hash(&envelope), expected_hash);
                let moved = match &context {
                    Context::File { path, .. } => Context::File {
                        path: format!("{path}.moved"),
                        blob_id: "00000000000000000000000000000000".into(),
                    },
                    Context::Write { client_id } => Context::Write {
                        client_id: format!("{client_id}-other"),
                    },
                };
                assert!(open(&key, moved, &envelope).is_err());
                sealed += 1;
            }
            EnvelopeVector::KeyCheck {
                key,
                key_check: expected,
            } => {
                assert_eq!(key_check(&hex32(&key)), expected);
                checks += 1;
            }
        }
    }
    assert!(sealed >= 3 && checks >= 1);
}

#[derive(Debug, Deserialize)]
struct PathVectors {
    syncable: Vec<String>,
    refused: Vec<String>,
    /// The picture rule (V39 §6.1): folder and extension.
    images: Option<ImageVectors>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ImageVectors {
    folder: String,
    syncable: Vec<String>,
    refused: Vec<String>,
}

#[test]
fn path_vectors_match() {
    let text = fs::read_to_string(fixtures_root().join("paths.json")).expect("paths.json");
    let vectors: PathVectors = serde_json::from_str(&text).expect("paths.json parses");
    assert!(!vectors.syncable.is_empty() && !vectors.refused.is_empty());
    for path in &vectors.syncable {
        assert!(is_syncable_path(path), "{path:?} should sync");
    }
    for path in &vectors.refused {
        assert!(!is_syncable_path(path), "{path:?} should be refused");
    }
    let images = vectors.images.expect("paths.json has image vectors");
    assert!(!images.syncable.is_empty() && !images.refused.is_empty());
    for path in &images.syncable {
        assert!(
            is_syncable_image_path(path, &images.folder),
            "{path:?} should sync as a picture"
        );
        assert!(!is_syncable_path(path), "{path:?} is not text");
    }
    for path in &images.refused {
        assert!(
            !is_syncable_image_path(path, &images.folder),
            "{path:?} should be refused as a picture"
        );
    }
}

// ---------------------------------------------------------------------------
// Reminder vectors (V45 §11): `reminders.json`, `daily_paths.json`,
// `reminder_edits.json` and the `reminder_index/` cases. All hand-written.

fn read_json<T: serde::de::DeserializeOwned>(relative: &str) -> T {
    let path = fixtures_root().join(relative);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{relative}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{relative}: {error}"))
}

fn vector_date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap_or_else(|_| panic!("date {text:?}"))
}

fn vector_due(text: &str) -> Due {
    Due::parse(text).unwrap_or_else(|| panic!("due {text:?}"))
}

fn vector_time(text: &str) -> NaiveTime {
    NaiveTime::parse_from_str(text, "%H:%M").unwrap_or_else(|_| panic!("time {text:?}"))
}

fn when_text(when: When) -> String {
    match when {
        When::Date(date) => Due::new(date, None).to_string(),
        When::DateTime(date, time) => Due::new(date, Some(time)).to_string(),
        When::Time(time) => time.format("%H:%M").to_string(),
    }
}

fn state_text(state: ReminderState) -> &'static str {
    match state {
        ReminderState::Open => "open",
        ReminderState::Closed => "closed",
        ReminderState::Dropped => "dropped",
    }
}

fn group_text(group: Group) -> &'static str {
    match group {
        Group::Overdue => "overdue",
        Group::Today => "today",
        Group::Upcoming => "upcoming",
        Group::Done => "done",
    }
}

fn note_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

#[derive(Debug, Deserialize)]
struct DailyVector {
    dir: String,
    filename: String,
}

impl DailyVector {
    fn notes(&self) -> DailyNotes {
        DailyNotes {
            dir: self.dir.clone(),
            filename: self.filename.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ReminderVectors {
    scope: Vec<ScopeVector>,
    cases: Vec<ReminderCase>,
    mirrors: Vec<MirrorVector>,
    texts: Vec<CutVector>,
    mirror_texts: Vec<MirrorTextVector>,
    rows: Vec<RowVector>,
    snoozes: Vec<SnoozeVector>,
}

#[derive(Debug, Deserialize)]
struct MirrorTextVector {
    text: String,
    mirror: String,
}

/// A line as rows outside the editor see it: up to its trailing comments, up
/// to its trailing metadata (what a person edits), and stripped for a label.
#[derive(Debug, Deserialize)]
struct RowVector {
    line: String,
    comments: String,
    edited: String,
    strip: String,
}

/// *In 1 hour* at a local wall-clock `now`. `zone` is for runners whose
/// clock is an instant; the answer is the same wall-clock time in any zone.
#[derive(Debug, Deserialize)]
struct SnoozeVector {
    now: String,
    minutes: u32,
    #[allow(dead_code)]
    zone: String,
    due: String,
}

#[derive(Debug, Deserialize)]
struct ScopeVector {
    templates: Vec<String>,
    counted: Vec<String>,
    ignored: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ReminderCase {
    name: String,
    path: String,
    daily: DailyVector,
    day_headings: Option<Vec<String>>,
    note: String,
    reminders: Vec<ExpectedLine>,
}

#[derive(Debug, Deserialize)]
struct ExpectedLine {
    line: usize,
    id: Option<String>,
    token: Option<String>,
    when: Option<String>,
    struck: bool,
    task: Option<String>,
    due: Option<String>,
    state: String,
    mirror: bool,
    text: String,
}

#[derive(Debug, Deserialize)]
struct MirrorVector {
    line: String,
    mirror: Option<ExpectedMirror>,
}

#[derive(Debug, Deserialize)]
struct ExpectedMirror {
    checked: bool,
    time: Option<String>,
    text: String,
    mark: Option<serde_json::Value>,
    carried: Option<String>,
    note: String,
    id: String,
}

#[derive(Debug, Deserialize)]
struct CutVector {
    text: String,
    max: usize,
    cut: String,
}

#[test]
fn reminder_vectors_match() {
    let vectors: ReminderVectors = read_json("reminders.json");
    for scope in &vectors.scope {
        let templates: Vec<&str> = scope.templates.iter().map(String::as_str).collect();
        for path in &scope.counted {
            assert!(is_reminder_path(path, &templates), "{path:?} counts");
        }
        for path in &scope.ignored {
            assert!(!is_reminder_path(path, &templates), "{path:?} is ignored");
        }
    }

    assert!(vectors.cases.len() >= 30);
    for case in &vectors.cases {
        let label = &case.name;
        let config = ReminderConfig {
            daily: case.daily.notes(),
            day_headings: case
                .day_headings
                .clone()
                .unwrap_or_else(|| ReminderConfig::default().day_headings),
        };
        let lines = note_lines(&case.note);
        let found = parse_note(&case.note, &case.path, &config);
        assert_eq!(
            found.iter().map(|found| found.line).collect::<Vec<_>>(),
            case.reminders
                .iter()
                .map(|expected| expected.line)
                .collect::<Vec<_>>(),
            "{label}: lines"
        );
        for (appearance, expected) in found.iter().zip(&case.reminders) {
            let line = lines[appearance.line];
            let reminder = &appearance.reminder;
            assert_eq!(reminder.id, expected.id, "{label}: id");
            assert_eq!(
                reminder
                    .token
                    .as_ref()
                    .map(|token| line[token.range.clone()].to_string()),
                expected.token,
                "{label}: token"
            );
            assert_eq!(
                reminder.token.as_ref().map(|token| when_text(token.when)),
                expected.when,
                "{label}: when"
            );
            assert_eq!(
                reminder.token.as_ref().is_some_and(|token| token.struck),
                expected.struck,
                "{label}: struck"
            );
            let task = reminder.task.map(|task| match task {
                Task::Open => "open".to_string(),
                Task::Done => "done".to_string(),
            });
            assert_eq!(task, expected.task, "{label}: task");
            assert_eq!(
                reminder.due.map(|due| due.to_string()),
                expected.due,
                "{label}: due"
            );
            assert_eq!(
                state_text(reminder.state()),
                expected.state,
                "{label}: state"
            );
            assert_eq!(appearance.mirror, expected.mirror, "{label}: mirror");
            assert_eq!(reminder_text(line), expected.text, "{label}: text");
            if !case.note.contains('\n') {
                let day = config.daily.day_of(&case.path);
                assert_eq!(
                    parse_line(line, day).as_ref(),
                    Some(reminder),
                    "{label}: parse_line agrees"
                );
            }
        }
    }

    for vector in &vectors.mirrors {
        let parsed = MirrorLine::parse(&vector.line);
        let Some(expected) = &vector.mirror else {
            assert_eq!(parsed, None, "{:?} is not a mirror line", vector.line);
            continue;
        };
        let parsed = parsed.unwrap_or_else(|| panic!("{:?} is a mirror line", vector.line));
        let mark = match &expected.mark {
            None => None,
            Some(serde_json::Value::String(kind)) if kind == "dropped" => Some(MirrorMark::Dropped),
            Some(serde_json::Value::String(kind)) if kind == "removed" => Some(MirrorMark::Removed),
            Some(value) => Some(MirrorMark::Moved(vector_date(
                value["moved"].as_str().expect("moved date"),
            ))),
        };
        assert_eq!(
            parsed,
            MirrorLine {
                checked: expected.checked,
                time: expected.time.as_deref().map(vector_time),
                text: expected.text.clone(),
                mark,
                carried: expected.carried.as_deref().map(vector_due),
                note: expected.note.clone(),
                id: expected.id.clone(),
            },
            "{:?}",
            vector.line
        );
        assert_eq!(parsed.to_string(), vector.line, "mirror lines round-trip");
    }

    for vector in &vectors.texts {
        assert_eq!(cut_text(&vector.text, vector.max), vector.cut, "{vector:?}");
    }

    for vector in &vectors.mirror_texts {
        let mirror = mirror_text(&vector.text);
        assert_eq!(mirror, vector.mirror, "{vector:?}");
        let line = format!("- [ ] {mirror} · [[backlog]] <!--rem:2f6b08e19a5c-->");
        assert!(
            parse_line(&line, None).is_some_and(|reminder| reminder.token.is_none()),
            "{vector:?}: no token on a mirror line (§7.1)"
        );
    }

    for vector in &vectors.rows {
        let line = &vector.line;
        assert_eq!(
            &line[..trailing_comments_start(line)],
            vector.comments,
            "{vector:?}: comments"
        );
        assert_eq!(
            &line[..trailing_metadata_start(line)],
            vector.edited,
            "{vector:?}: edited"
        );
        assert_eq!(strip_reminder(line), vector.strip, "{vector:?}: strip");
    }

    for vector in &vectors.snoozes {
        let now = NaiveDateTime::parse_from_str(&vector.now, "%Y-%m-%dT%H:%M:%S")
            .unwrap_or_else(|_| panic!("now {:?}", vector.now));
        assert_eq!(
            snoozed_due(now, vector.minutes).to_string(),
            vector.due,
            "{vector:?}"
        );
    }
}

#[derive(Debug, Deserialize)]
struct TriageLogVector {
    line: String,
    soon: String,
    someday: String,
    parsed: Option<TriageLogParts>,
    class: Option<String>,
    #[serde(default)]
    automatic: bool,
}

#[derive(Debug, PartialEq, Deserialize)]
struct TriageLogParts {
    day: String,
    title: String,
    destination: String,
    digest: String,
}

#[test]
fn triage_log_vectors_match() {
    let vectors: Vec<TriageLogVector> = read_json("triage_log.json");
    assert!(vectors.len() >= 10);
    for vector in vectors {
        let parsed = parse_triage_log_line(&vector.line);
        assert_eq!(
            parsed.as_ref().map(|line| TriageLogParts {
                day: line.day.clone(),
                title: line.title.clone(),
                destination: line.destination.clone(),
                digest: line.digest.clone(),
            }),
            vector.parsed,
            "{vector:?}"
        );
        assert_eq!(
            parsed
                .as_ref()
                .is_some_and(|line| is_automatic(&line.destination)),
            vector.automatic,
            "{vector:?}"
        );
        let class = parsed
            .map(|line| decision_class(&line.destination, &vector.soon, &vector.someday))
            .map(DecisionClass::name);
        assert_eq!(class, vector.class.as_deref(), "{vector:?}");
    }
}

#[derive(Debug, Deserialize)]
struct DailyPathVector {
    daily: DailyVector,
    path: String,
    day: Option<String>,
}

#[test]
fn daily_path_vectors_match() {
    let vectors: Vec<DailyPathVector> = read_json("daily_paths.json");
    assert!(vectors.len() >= 20);
    for vector in vectors {
        assert_eq!(
            vector.daily.notes().day_of(&vector.path),
            vector.day.as_deref().map(vector_date),
            "{vector:?}"
        );
    }
}

#[derive(Debug, Deserialize)]
struct EditVector {
    name: String,
    path: String,
    daily: DailyVector,
    line: String,
    edit: serde_json::Value,
    after: Option<String>,
    /// An id written before a comment the line leaves open is part of the
    /// line's identity, the one place §4.3's rule gives way.
    #[serde(default)]
    identity_changes: bool,
}

#[test]
fn reminder_edit_vectors_match() {
    let vectors: Vec<EditVector> = read_json("reminder_edits.json");
    assert!(vectors.len() >= 50);
    for vector in vectors {
        let day = vector.daily.notes().day_of(&vector.path);
        let edit = &vector.edit;
        let due = || vector_due(edit["due"].as_str().expect("due"));
        let id = || edit["id"].as_str().expect("id");
        let after = match edit["kind"].as_str() {
            Some("close") => close(&vector.line),
            Some("reopen") => reopen(&vector.line),
            Some("rewrite") => rewrite(&vector.line, due(), day),
            Some("drop") => drop_token(&vector.line),
            Some("attach") => attach(&vector.line, due(), id(), day),
            Some("add_id") => add_id(&vector.line, id()),
            Some("place") => place_token(&vector.line, due(), day),
            other => panic!("{}: unknown edit {other:?}", vector.name),
        };
        assert_eq!(after, vector.after, "{}", vector.name);
        if let Some(after) = after
            .as_ref()
            .filter(|_| edit["kind"] == "add_id" && !vector.identity_changes)
        {
            assert_eq!(
                line_hash(after),
                line_hash(&vector.line),
                "{}: an id never changes a line's identity (§4.3)",
                vector.name
            );
        }
    }
}

#[derive(Debug, Deserialize)]
struct IndexCase {
    name: String,
    now: String,
    index: String,
    headings: IndexHeadings,
    daily: DailyVector,
    date_only_at: String,
    files: BTreeMap<String, String>,
    reminders: Vec<IndexedReminder>,
}

#[derive(Debug, Deserialize)]
struct IndexHeadings {
    open: Vec<String>,
    done: Vec<String>,
    day: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct IndexedReminder {
    id: String,
    section: String,
    entry: String,
    stamp: Option<IndexStamp>,
    home: String,
    line: Option<usize>,
    text: Option<String>,
    due: Option<String>,
    rings_at: Option<String>,
    state: String,
    group: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IndexStamp {
    kind: String,
    date: String,
}

/// The index fixture is data for the desk's and the phone's own readers. This
/// checks the facts it states against the grammar, so a wrong case can't ship.
#[test]
fn reminder_index_cases_agree_with_the_grammar() {
    let dir = fixtures_root().join("reminder_index");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("reminder_index readable")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    assert!(paths.len() >= 2);
    for path in paths {
        let case: IndexCase = serde_json::from_str(&fs::read_to_string(&path).expect("readable"))
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let label = &case.name;
        let config = ReminderConfig {
            daily: case.daily.notes(),
            day_headings: case.headings.day.clone(),
        };
        let now = NaiveDateTime::parse_from_str(&case.now, "%Y-%m-%dT%H:%M").expect("now");
        let date_only_at = vector_time(&case.date_only_at);
        let index_text = &case.files[&case.index];
        let index_lines = note_lines(index_text);
        let entries: Vec<_> = parse_note(index_text, &case.index, &config)
            .into_iter()
            .filter(|appearance| {
                appearance.reminder.id.is_some()
                    && ["- ", "* ", "+ "]
                        .iter()
                        .any(|marker| index_lines[appearance.line].starts_with(marker))
            })
            .collect();
        assert_eq!(
            entries
                .iter()
                .filter_map(|entry| entry.reminder.id.clone())
                .collect::<Vec<_>>(),
            case.reminders
                .iter()
                .map(|expected| expected.id.clone())
                .collect::<Vec<_>>(),
            "{label}: one reminder per index entry, in file order"
        );
        for (entry, expected) in entries.iter().zip(&case.reminders) {
            let label = format!("{label} {}", expected.id);
            let entry_line = index_lines[entry.line];
            let section = index_lines[..entry.line]
                .iter()
                .rev()
                .find(|line| line.starts_with("## "))
                .map(|line| heading_key(line.trim_start_matches('#')))
                .expect("entry under a heading");
            let names = if expected.section == "open" {
                &case.headings.open
            } else {
                &case.headings.done
            };
            assert!(
                names.iter().any(|name| heading_key(name) == section),
                "{label}: section"
            );
            let link = strip_list(entry_line)
                .strip_prefix("[[")
                .and_then(|rest| rest.split_once("]]"))
                .map(|(target, _)| target.split('|').next().unwrap_or(target));
            match link {
                Some(target) => {
                    assert_eq!(expected.entry, "link", "{label}: entry");
                    assert_eq!(format!("{target}.md"), expected.home, "{label}: home");
                }
                None => {
                    assert_eq!(expected.entry, "loose", "{label}: entry");
                    assert_eq!(expected.home, case.index, "{label}: home");
                    assert_eq!(Some(entry.line), expected.line, "{label}: loose line");
                }
            }
            let stamps = [
                ("done", "✅ "),
                ("dropped", "dropped "),
                ("removed", "removed "),
            ];
            for (kind, prefix) in stamps {
                let stated = expected
                    .stamp
                    .as_ref()
                    .filter(|stamp| stamp.kind == kind)
                    .map(|stamp| format!("{prefix}{} <!--rem:", stamp.date));
                match stated {
                    Some(stamp) => assert!(entry_line.contains(&stamp), "{label}: stamp"),
                    None => assert!(
                        !entry_line.contains(&format!(" {prefix}2")),
                        "{label}: no {kind} stamp"
                    ),
                }
            }

            let home_text = case.files.get(&expected.home);
            let homes: Vec<_> = home_text
                .map(|text| parse_note(text, &expected.home, &config))
                .unwrap_or_default()
                .into_iter()
                .filter(|appearance| {
                    !appearance.mirror && appearance.reminder.id.as_deref() == Some(&expected.id)
                })
                .collect();
            let home = homes
                .iter()
                .find(|appearance| appearance.reminder.token.is_some())
                .or_else(|| homes.first());
            let Some(home) = home else {
                let state = match &expected.stamp {
                    Some(stamp) if stamp.kind == "removed" => "removed",
                    _ => "missing",
                };
                assert_eq!(expected.state, state, "{label}: state with no home line");
                assert_eq!(expected.line, None, "{label}");
                assert_eq!(expected.text, None, "{label}");
                assert_eq!(expected.due, None, "{label}");
                assert_eq!(expected.rings_at, None, "{label}");
                let group = (state == "removed").then(|| "done".to_string());
                assert_eq!(expected.group, group, "{label}: group");
                continue;
            };
            let home_lines = note_lines(home_text.expect("home text"));
            let reminder = &home.reminder;
            assert_eq!(Some(home.line), expected.line, "{label}: home line");
            assert_eq!(
                Some(reminder_text(home_lines[home.line])),
                expected.text,
                "{label}: text"
            );
            assert_eq!(
                reminder.due.map(|due| due.to_string()),
                expected.due,
                "{label}: due"
            );
            assert_eq!(
                reminder
                    .due
                    .map(|due| due.at(date_only_at).format("%Y-%m-%dT%H:%M").to_string()),
                expected.rings_at,
                "{label}: rings at"
            );
            assert_eq!(
                state_text(reminder.state()),
                expected.state,
                "{label}: state"
            );
            assert_eq!(
                group(reminder.state(), reminder.due, now.date()).map(group_text),
                expected.group.as_deref(),
                "{label}: group"
            );
        }
    }
}

fn strip_list(line: &str) -> &str {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .unwrap_or(trimmed)
}

// ---------------------------------------------------------------------------
// The generator.

struct Note {
    id: &'static str,
    area: &'static str,
    text: String,
    /// The section the matrix writes into and the line it edits there.
    heading: &'static str,
    target_line: &'static str,
    /// A line with the same normalised text as `target_line` once edited.
    edited_line: &'static str,
    /// What the kept-both path edits: a line that is not in the note.
    absent_line: &'static str,
}

const DAILY_TEMPLATE: &str = "# Thursday, October 2, 2026\n\n_A page for today. Write a little or a lot; it's yours._\n\n___\n\n## Journal\n\n_What happened, what you noticed, how it went._\n\n___\n\n## Day planner\n\n_Timed lines land on the planner beside you, like `- [ ] 09:00 - 10:00 Deep work`._\n\n___\n\n## Personal\n\n_The people, the errands, the small good things._\n";

const WEEKLY_TEMPLATE: &str = "# Week 40, 2026\n\n_Seven days, one page. Set a direction at the start, look back at the end._\n\n___\n\n## Goals\n\n_Two or three things that would make this a good week._\n\n- [ ] Ship the sync spec\n- [ ] Call Mum\n\n___\n\n## Notes\n\n_Anything worth keeping that doesn't belong to a single day._\n\n___\n\n## Week review\n\n_How did it go? The **Week Review** ritual appends its take below yours._\n";

const EXAMPLE_DAY: &str = "# Thursday, October 2, 2026\n\n> 👋 **This first day is an example.** It shows what a daily note can hold:\n> sections, lists, checkboxes, a few emojis. Change it, delete it, keep the\n> bits you like. It's your page now.\n>\n> Tomorrow's note starts from `templates/daily.md`, and that template is\n> meant to be customized: open it (or ask your agent) and make it yours.\n\n___\n\n## Journal\n\n_What happened, what you noticed, how it went._\n\nSlept badly, but the morning walk fixed it 🌤️. Coffee with **Ana**, who is\nthinking about changing jobs. I said I'd send her that article.\n\nNoticed I keep saying yes to things on Thursdays. Worth watching.\n\n___\n\n## Day planner\n\n_Timed lines land on the planner beside you, like `- [ ] 09:00 - 10:00 Deep work`._\n\n- [x] 08:00 - 08:30 Morning walk 🚶\n- [ ] 09:30 - 11:00 Deep work: the budget spreadsheet 📊\n- [ ] 12:30 Lunch with Ana 🥗\n- [ ] 15:00 - 15:30 Call the dentist ☎️\n- [ ] Buy a birthday card for Dad 🎂\n- [ ] Read 20 pages 📖\n\n___\n\n## Personal\n\n_The people, the errands, the small good things._\n\n- Groceries: eggs, spinach, lemons 🍋\n- Idea 💡: a weekly no-plans Sunday\n- Grateful for: the neighbour who watered the plants\n\n> \"The days are long, but the years are short.\"\n\n___\n\n## How this page works\n\n- `- [ ]` makes a checkbox. Put a time in front and it appears on the planner to the right.\n- `## ` starts a section, `___` draws a line, `**bold**` and `_italic_` do what they say, and `> ` quotes.\n- Double brackets link to another note: [[welcome]].\n- Your agent adds its part *below* yours and never rewrites what you wrote. Try **Wrap Today** in the left rail tonight.\n";

const FRONT_MATTER: &str = "---\ntags: [daily, phone]\n# a YAML comment, not a heading\nmood: 7\n---\n# Friday\n\n## Journal\n\n**08:10** · Up early.\n\n## Day planner\n\n- [ ] 09:00 - 10:00 Standup\n- [ ] Write the report\n";

const FENCED: &str = "# Notes\n\n## Snippets\n\n```md\n## not a heading\n- [ ] not a task either\n```\n\n~~~\n### also fenced\n~~~\n\n- [ ] Review the snippet\n\n## Tasks\n\n- [ ] Ship it\n";

const RICH: &str = "# Rich\n\n## Table\n\n| Name | Due |\n| --- | --- |\n| Report | Friday |\n\n<!-- a comment the phone never touches -->\n\n## Lists\n\n- Parent\n  - Child one\n  - Child two\n    - Grandchild\n- [ ] 14:00 Sibling task <!--gcal:aaaaaaaaaaaa-->\n\n## Personal\n\nProse.\n";

const CRLF: &str = "# Monday\r\n\r\n## Journal\r\n\r\nRainy.\r\n\r\n## Day planner\r\n\r\n- [ ] 09:00 - 09:30 Standup\r\n- [ ] Groceries\r\n";

const NO_FINAL_NEWLINE: &str =
    "# Tuesday\n\n## Day planner\n\n- [ ] Call the bank\n- [ ] Water the plants";

const DUPLICATES: &str = "# Wednesday\n\n## Day planner\n\n- [ ] Call Ana\n- [ ] Walk\n- [ ] Call Ana\n- [x] Walk\n- [ ] Email Bea\n";

const AGENT_HEADINGS: &str = "# Thursday\n\n## Journal\n\nQuiet day.\n\n## Day planner\n\n- [ ] 09:30 - 11:00 Deep work\n\n### Calendar\n\n- [ ] 12:30 - 13:30 Lunch with Ana <!--gcal:bbbbbbbbbbbb-->\n\n# Daily Closure\n\nThe agent's summary of the day.\n\n# AI Week Review\n\nNot really here on a daily note, but the rule must still hold.\n";

fn notes() -> Vec<Note> {
    vec![
        Note {
            id: "daily-template",
            area: "",
            text: DAILY_TEMPLATE.into(),
            heading: "Day planner",
            target_line: "_Timed lines land on the planner beside you, like `- [ ] 09:00 - 10:00 Deep work`._",
            edited_line: "_Timed lines land on the planner beside you, like `- [ ] 09:00 - 10:00 Deep work`._ <!--seen-->",
            absent_line: "- [ ] A task that was never here",
        },
        Note {
            id: "weekly-template",
            area: "",
            text: WEEKLY_TEMPLATE.into(),
            heading: "Goals",
            target_line: "- [ ] Ship the sync spec",
            edited_line: "- [x] Ship the sync spec",
            absent_line: "- [x] A goal the desk removed",
        },
        Note {
            id: "example-day",
            area: "",
            text: EXAMPLE_DAY.into(),
            heading: "Day planner",
            target_line: "- [ ] 09:30 - 11:00 Deep work: the budget spreadsheet 📊",
            edited_line: "- [x] 09:30 - 11:00 Deep work: the budget spreadsheet 📊",
            absent_line: "- [ ] 16:00 Something the desk deleted",
        },
        Note {
            id: "front-matter",
            area: "headings",
            text: FRONT_MATTER.into(),
            heading: "Day planner",
            target_line: "- [ ] Write the report",
            edited_line: "- [ ] 16:00 - 17:00 Write the report",
            absent_line: "- [ ] Gone",
        },
        Note {
            id: "fenced",
            area: "headings",
            text: FENCED.into(),
            heading: "Snippets",
            target_line: "- [ ] Review the snippet",
            edited_line: "- [x] Review the snippet",
            absent_line: "- [ ] not a task either",
        },
        Note {
            id: "rich",
            area: "",
            text: RICH.into(),
            heading: "Lists",
            target_line: "- [ ] 14:00 Sibling task <!--gcal:aaaaaaaaaaaa-->",
            edited_line: "- [x] 14:00 Sibling task <!--gcal:aaaaaaaaaaaa-->",
            absent_line: "- [ ] Cousin task",
        },
        Note {
            id: "crlf",
            area: "line_endings",
            text: CRLF.into(),
            heading: "Day planner",
            target_line: "- [ ] Groceries",
            edited_line: "- [x] Groceries",
            absent_line: "- [ ] Laundry",
        },
        Note {
            id: "no-final-newline",
            area: "line_endings",
            text: NO_FINAL_NEWLINE.into(),
            heading: "Day planner",
            target_line: "- [ ] Water the plants",
            edited_line: "- [x] Water the plants",
            absent_line: "- [ ] Feed the cat",
        },
        Note {
            id: "duplicates",
            area: "",
            text: DUPLICATES.into(),
            heading: "Day planner",
            target_line: "- [ ] Email Bea",
            edited_line: "- [x] Email Bea",
            absent_line: "- [ ] Call Bea",
        },
        Note {
            id: "agent-headings",
            area: "headings",
            text: AGENT_HEADINGS.into(),
            heading: "Day planner",
            target_line: "- [ ] 09:30 - 11:00 Deep work",
            edited_line: "- [x] 09:30 - 11:00 Deep work",
            absent_line: "- [ ] 17:00 Gym",
        },
    ]
}

fn make_write(note: &Note, kind: &str, operation: Operation) -> Write {
    let mut write = Write::new(
        format!("fixture-{}-{kind}", note.id),
        "daily/2026-10-02.md",
        operation,
    );
    write.made_at = "2026-10-02T13:58:02Z".into();
    write.device_id = "c41a2f8e9b7d1c35".into();
    write
}

fn heading_of(note: &Note) -> Option<Heading> {
    Some(Heading::new(note.heading))
}

fn append_op(
    heading: Option<Heading>,
    lines: &[&str],
    placement: Placement,
    blank: bool,
    template: bool,
) -> Operation {
    Operation::Append {
        heading,
        lines: lines.iter().map(|line| line.to_string()).collect(),
        placement,
        blank_line_before: blank,
        create_from_template: template,
        after: None,
    }
}

fn body_of(note: &Note, heading: &str) -> Vec<String> {
    // A fence- and front-matter-aware walk, independent of the crate, so the
    // generator's idea of a body is not the implementation's.
    let lines: Vec<&str> = note
        .text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let lines = if note.text.ends_with('\n') {
        &lines[..lines.len().saturating_sub(1)]
    } else {
        &lines[..]
    };
    let mut in_section = false;
    let mut level = 0usize;
    let mut fence: Option<char> = None;
    let mut front_matter = lines.first() == Some(&"---");
    let mut body: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if front_matter {
            if index > 0 && (*line == "---" || *line == "...") {
                front_matter = false;
            }
            if in_section {
                body.push(line.to_string());
            }
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(open) = fence {
            if trimmed.starts_with(&open.to_string().repeat(3)) {
                fence = None;
            }
            if in_section {
                body.push(line.to_string());
            }
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = trimmed.chars().next();
            if in_section {
                body.push(line.to_string());
            }
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        let is_heading = hashes > 0 && hashes <= 6 && line[hashes..].starts_with(' ');
        if is_heading {
            if in_section && hashes <= level {
                break;
            }
            if !in_section && heading_key(&line[hashes..]) == heading_key(heading) {
                in_section = true;
                level = hashes;
                continue;
            }
        }
        if in_section {
            body.push(line.to_string());
        }
    }
    while body.last().is_some_and(|line| line.trim().is_empty()) {
        body.pop();
    }
    if body
        .last()
        .is_some_and(|line| line.trim() == "___" || line.trim() == "---")
    {
        body.pop();
        while body.last().is_some_and(|line| line.trim().is_empty()) {
            body.pop();
        }
    }
    body
}

/// A case whose `after` is recorded from the implementation, with the
/// outcome and presence flags stated up front so the generator catches a
/// rule that drifts.
struct Spec {
    area: &'static str,
    name: String,
    before: Option<String>,
    seed: Option<String>,
    write: Option<Write>,
    outcome: Outcome,
    present_before: bool,
    present_after: bool,
    /// When stated, the exact text the application must produce.
    expected: Option<String>,
}

fn matrix(note: &Note) -> Vec<Spec> {
    let text = note.text.clone();
    let heading = heading_of(note);
    let body = body_of(note, note.heading);
    let target_hash = line_hash(note.target_line);
    let absent_hash = line_hash(note.absent_line);
    let body_hash = {
        let joined = body.join("\n");
        let mut hex = hex::encode(sha2::Sha256::digest(joined.as_bytes()));
        hex.truncate(16);
        assert_eq!(
            section_hash(&note.text, &Heading::new(note.heading)),
            Some(hex.clone()),
            "{}: the generator and the crate disagree on the body of {}",
            note.id,
            note.heading
        );
        hex
    };
    let area_or = |default: &'static str| {
        if note.area.is_empty() {
            default
        } else {
            note.area
        }
    };
    let mut specs = Vec::new();
    let mut push = |area: &'static str,
                    state: &str,
                    kind: &str,
                    before: Option<String>,
                    seed: Option<String>,
                    write: Write,
                    outcome: Outcome,
                    before_present: bool,
                    after_present: bool| {
        specs.push(Spec {
            area,
            name: format!("{}-{kind}-{state}", note.id),
            before,
            seed,
            write: Some(write),
            outcome,
            present_before: before_present,
            present_after: after_present,
            expected: None,
        });
    };

    // append
    let a = area_or("append");
    push(
        a,
        "present",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                heading.clone(),
                &[note.target_line],
                Placement::End,
                false,
                false,
            ),
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(
        a,
        "end",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                heading.clone(),
                &["- [ ] Captured on the phone"],
                Placement::End,
                false,
                false,
            ),
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        a,
        "before-children",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                heading.clone(),
                &["- [ ] Above the subsections"],
                Placement::BeforeChildren,
                false,
                false,
            ),
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        a,
        "prose",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                Some(Heading::new("Journal")),
                &["**21:14** · A thought typed on the phone."],
                Placement::End,
                true,
                false,
            ),
        ),
        if body_of(note, "Journal").is_empty() && !text.contains("## Journal") {
            Outcome::SectionAdded
        } else {
            Outcome::Applied
        },
        false,
        true,
    );
    push(
        a,
        "end-of-file",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                None,
                &["Appended at the very end."],
                Placement::End,
                true,
                false,
            ),
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        a,
        "section-missing",
        "append",
        Some(text.clone()),
        None,
        make_write(
            note,
            "append",
            append_op(
                Some(Heading {
                    text: "Asked on the go".into(),
                    level: 1,
                    ordinal: 0,
                }),
                &["The agent's answer, kept."],
                Placement::End,
                false,
                false,
            ),
        ),
        Outcome::SectionAdded,
        false,
        true,
    );
    push(
        a,
        "file-missing-seeded",
        "append",
        None,
        Some(DAILY_TEMPLATE.into()),
        make_write(
            note,
            "append",
            append_op(
                heading.clone(),
                &["- [ ] First line of a new day"],
                Placement::End,
                false,
                true,
            ),
        ),
        Outcome::Created,
        false,
        true,
    );
    push(
        a,
        "file-missing-bare",
        "append",
        None,
        None,
        make_write(
            note,
            "append",
            append_op(
                heading.clone(),
                &["- [ ] First line, no template"],
                Placement::End,
                false,
                false,
            ),
        ),
        Outcome::Created,
        false,
        true,
    );

    // create
    let c = area_or("create");
    push(
        c,
        "file-missing",
        "create",
        None,
        None,
        make_write(
            note,
            "create",
            Operation::Create {
                content: text.clone(),
            },
        ),
        Outcome::Created,
        false,
        true,
    );
    push(
        c,
        "same",
        "create",
        Some(text.clone()),
        None,
        make_write(
            note,
            "create",
            Operation::Create {
                content: text.clone(),
            },
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(c, "different", "create", Some(text.clone()), None,
        make_write(note, "create", Operation::Create { content: "---\nsource: thock-ios\ncapture: 4d1f9a02c7b3\n---\n\n# A capture\n\nIts text.\n".into() }),
        Outcome::Applied, false, true);

    // replace_line
    let r = area_or("replace_line");
    push(
        r,
        "present",
        "replace_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_line",
            Operation::ReplaceLine {
                heading: heading.clone(),
                line_hash: target_hash.clone(),
                ordinal: 0,
                new_line: note.target_line.into(),
            },
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(
        r,
        "found",
        "replace_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_line",
            Operation::ReplaceLine {
                heading: heading.clone(),
                line_hash: target_hash.clone(),
                ordinal: 0,
                new_line: note.edited_line.into(),
            },
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        r,
        "changed",
        "replace_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_line",
            Operation::ReplaceLine {
                heading: heading.clone(),
                line_hash: absent_hash.clone(),
                ordinal: 0,
                new_line: note.absent_line.into(),
            },
        ),
        Outcome::KeptBoth,
        false,
        true,
    );
    push(
        r,
        "section-missing",
        "replace_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_line",
            Operation::ReplaceLine {
                heading: Some(Heading::new("Errands")),
                line_hash: absent_hash.clone(),
                ordinal: 0,
                new_line: note.absent_line.into(),
            },
        ),
        Outcome::SectionAdded,
        false,
        true,
    );
    push(
        r,
        "file-missing",
        "replace_line",
        None,
        None,
        make_write(
            note,
            "replace_line",
            Operation::ReplaceLine {
                heading: heading.clone(),
                line_hash: target_hash.clone(),
                ordinal: 0,
                new_line: note.edited_line.into(),
            },
        ),
        Outcome::Created,
        false,
        true,
    );

    // remove_line
    let m = area_or("remove_line");
    push(
        m,
        "found",
        "remove_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "remove_line",
            Operation::RemoveLine {
                heading: heading.clone(),
                line_hash: target_hash.clone(),
                ordinal: 0,
            },
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        m,
        "missing",
        "remove_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "remove_line",
            Operation::RemoveLine {
                heading: heading.clone(),
                line_hash: absent_hash,
                ordinal: 0,
            },
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(
        m,
        "section-missing",
        "remove_line",
        Some(text.clone()),
        None,
        make_write(
            note,
            "remove_line",
            Operation::RemoveLine {
                heading: Some(Heading::new("Errands")),
                line_hash: target_hash.clone(),
                ordinal: 0,
            },
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(
        m,
        "file-missing",
        "remove_line",
        None,
        None,
        make_write(
            note,
            "remove_line",
            Operation::RemoveLine {
                heading: heading,
                line_hash: target_hash,
                ordinal: 0,
            },
        ),
        Outcome::Created,
        false,
        true,
    );

    // replace_section
    let s = area_or("replace_section");
    let mut edited_body = body.clone();
    edited_body.push("- [ ] A line added while editing the section".into());
    let edited_body_strs: Vec<&str> = edited_body.iter().map(String::as_str).collect();
    let section_heading = Heading::new(note.heading);
    push(
        s,
        "fresh",
        "replace_section",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_section",
            Operation::ReplaceSection {
                heading: section_heading.clone(),
                base_hash: body_hash,
                lines: edited_body.clone(),
            },
        ),
        Outcome::Applied,
        false,
        true,
    );
    push(
        s,
        "present",
        "replace_section",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_section",
            Operation::ReplaceSection {
                heading: section_heading.clone(),
                base_hash: "0000000000000000".into(),
                lines: body,
            },
        ),
        Outcome::Noop,
        true,
        true,
    );
    push(
        s,
        "stale",
        "replace_section",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_section",
            Operation::ReplaceSection {
                heading: section_heading.clone(),
                base_hash: "0000000000000000".into(),
                lines: edited_body_strs
                    .iter()
                    .map(|line| line.to_string())
                    .collect(),
            },
        ),
        Outcome::KeptBoth,
        false,
        true,
    );
    push(
        s,
        "section-missing",
        "replace_section",
        Some(text.clone()),
        None,
        make_write(
            note,
            "replace_section",
            Operation::ReplaceSection {
                heading: Heading::new("Errands"),
                base_hash: line_hash_of_empty(),
                lines: vec!["- [ ] Post the letter".into()],
            },
        ),
        Outcome::SectionAdded,
        false,
        true,
    );
    push(
        s,
        "file-missing",
        "replace_section",
        None,
        None,
        make_write(
            note,
            "replace_section",
            Operation::ReplaceSection {
                heading: section_heading,
                base_hash: line_hash_of_empty(),
                lines: vec!["- [ ] Only line".into()],
            },
        ),
        Outcome::Created,
        false,
        true,
    );

    // roundtrip
    specs.push(Spec {
        area: "roundtrip",
        name: format!("{}-untouched", note.id),
        before: Some(text.clone()),
        seed: None,
        write: None,
        outcome: Outcome::Noop,
        present_before: true,
        present_after: true,
        expected: Some(text),
    });
    specs
}

/// `section_hash` of an empty body.
fn line_hash_of_empty() -> String {
    let mut hex = hex::encode(sha2::Sha256::digest(b""));
    hex.truncate(16);
    hex
}

/// The daily note the V59 check-in write cases start from.
const HEALTH_DAY: &str = "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: headache\n- Answered: 2026-12-11 21:42\n\n# Daily Closure\n";
const HEALTH_SLEEP: &str = "- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->";
const HEALTH_VITALS: &str = "- 2026-12-11 vitals rhr 52 steps 8421 <!--hk:vitals:2026-12-11-->";
const HEALTH_ENERGY: &str = "- 2026-12-20 energy 10:04 3";

fn owned_lines(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| text.to_string()).collect()
}

/// The check-in's heading as a write names it: level 2, `ordinal` among the
/// headings a write naming `Health` matches.
fn health_heading(ordinal: usize) -> Heading {
    Heading {
        text: "Health".into(),
        level: 2,
        ordinal,
    }
}

/// Cases whose exact output is stated by hand, from the spec's own examples
/// and the corners the rules exist for.
fn hand_cases() -> Vec<Spec> {
    fn w(id: &str, path: &str, operation: Operation) -> Write {
        let mut write = Write::new(format!("hand-{id}"), path, operation);
        write.made_at = "2026-10-02T13:58:02Z".into();
        write.device_id = "c41a2f8e9b7d1c35".into();
        write
    }
    #[allow(clippy::too_many_arguments)]
    fn spec(
        area: &'static str,
        name: &str,
        before: Option<&str>,
        seed: Option<&str>,
        write: Write,
        outcome: Outcome,
        present_before: bool,
        after: &str,
    ) -> Spec {
        Spec {
            area,
            name: name.into(),
            before: before.map(str::to_string),
            seed: seed.map(str::to_string),
            write: Some(write),
            outcome,
            present_before,
            present_after: true,
            expected: Some(after.into()),
        }
    }
    let planner = || Some(Heading::new("Day planner"));
    const BACKLOG: &str = "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n";
    fn category(text: &str) -> Heading {
        Heading {
            text: text.into(),
            level: 3,
            ordinal: 0,
        }
    }
    let mut cases = vec![
        spec(
            "replace_line",
            "spec-example-tick-after-retime",
            Some("## Day planner\n- [ ] 09:30 - 11:00 Deep work\n"),
            None,
            w(
                "tick",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("Deep work"),
                    ordinal: 0,
                    new_line: "- [x] Deep work".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [x] Deep work\n",
        ),
        spec(
            "replace_line",
            "tick-finds-a-line-the-desk-retimed",
            Some("## Day planner\n- [ ] 10:00 - 11:30 Deep work\n"),
            None,
            w(
                "tick2",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("- [ ] 09:30 - 11:00 Deep work"),
                    ordinal: 0,
                    new_line: "- [x] 09:30 - 11:00 Deep work".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [x] 09:30 - 11:00 Deep work\n",
        ),
        spec(
            "replace_line",
            "same-line-edited-at-both-ends-keeps-both",
            Some("## Day planner\n- [ ] Call the dentist at 15:00\n"),
            None,
            w(
                "both",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("Call the dentist"),
                    ordinal: 0,
                    new_line: "- [ ] Call the dentist, ask about Friday".into(),
                },
            ),
            Outcome::KeptBoth,
            false,
            "## Day planner\n- [ ] Call the dentist at 15:00\n- [ ] Call the dentist, ask about Friday <!--thock:also-->\n",
        ),
        spec(
            "replace_line",
            "ordinal-picks-the-second-duplicate",
            Some("## Day planner\n- [ ] Call Ana\n- [ ] Walk\n- [ ] Call Ana\n"),
            None,
            w(
                "dup",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("Call Ana"),
                    ordinal: 1,
                    new_line: "- [x] Call Ana".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Call Ana\n- [ ] Walk\n- [x] Call Ana\n",
        ),
        spec(
            "replace_line",
            "tick-the-second-of-two-identical-lines",
            Some("## Day planner\n- [x] Buy milk\n- [ ] Buy milk\n"),
            None,
            w(
                "dup-tick",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("Buy milk"),
                    ordinal: 1,
                    new_line: "- [x] Buy milk".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [x] Buy milk\n- [x] Buy milk\n",
        ),
        spec(
            "append",
            "end-of-file-is-below-a-closing-rule",
            Some("# Title\n\n## Journal\nfoo\n\n___\n"),
            None,
            w(
                "eof-rule",
                "daily/2026-10-02.md",
                Operation::Append {
                    heading: None,
                    lines: vec!["tail".into()],
                    placement: Placement::End,
                    blank_line_before: false,
                    create_from_template: false,
                    after: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Title\n\n## Journal\nfoo\n\n___\ntail\n",
        ),
        spec(
            "append",
            "anchored-task-lands-after-the-last-task-not-the-notes",
            Some(
                "## Day planner\n- [ ] Walk\n  - around the park\n\nAn idea from the phone.\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n",
            ),
            None,
            w(
                "anchor",
                "daily/2026-10-02.md",
                Operation::Append {
                    heading: planner(),
                    lines: vec!["- [ ] Buy a card".into()],
                    placement: Placement::BeforeChildren,
                    blank_line_before: false,
                    create_from_template: false,
                    after: Some(Anchor {
                        line_hash: line_hash("Walk"),
                        ordinal: 0,
                    }),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n  - around the park\n- [ ] Buy a card\n\nAn idea from the phone.\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n",
        ),
        spec(
            "append",
            "missing-anchor-falls-back-to-the-placement",
            Some(
                "## Day planner\n- [ ] Walk\n  - around the park\n\nAn idea from the phone.\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n",
            ),
            None,
            w(
                "anchor-gone",
                "daily/2026-10-02.md",
                Operation::Append {
                    heading: planner(),
                    lines: vec!["- [ ] Buy a card".into()],
                    placement: Placement::BeforeChildren,
                    blank_line_before: false,
                    create_from_template: false,
                    after: Some(Anchor {
                        line_hash: line_hash("Swim"),
                        ordinal: 0,
                    }),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n  - around the park\n\nAn idea from the phone.\n- [ ] Buy a card\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n",
        ),
        spec(
            "append",
            "before-children-of-the-title-stays-above-the-sections",
            Some("# Friday\n\nA line above the sections.\n\n## Journal\nfoo\n"),
            None,
            w(
                "preamble",
                "daily/2026-10-02.md",
                Operation::Append {
                    heading: Some(Heading {
                        text: "Friday".into(),
                        level: 1,
                        ordinal: 0,
                    }),
                    lines: vec!["Another line.".into()],
                    placement: Placement::BeforeChildren,
                    blank_line_before: true,
                    create_from_template: false,
                    after: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Friday\n\nA line above the sections.\n\nAnother line.\n\n## Journal\nfoo\n",
        ),
        spec(
            "replace_line",
            "ordinal-out-of-range-uses-the-first",
            Some("## Day planner\n- [ ] Call Ana\n- [ ] Call Ana\n"),
            None,
            w(
                "dup2",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("Call Ana"),
                    ordinal: 5,
                    new_line: "- [x] Call Ana".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [x] Call Ana\n- [ ] Call Ana\n",
        ),
        spec(
            "append",
            "append-stays-above-the-closing-rule",
            Some("## Day planner\n\n- [ ] Walk\n\n___\n\n## Personal\n"),
            None,
            w(
                "rule",
                "daily/2026-10-02.md",
                append_op(
                    planner(),
                    &["- [ ] Buy a card"],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## Day planner\n\n- [ ] Walk\n- [ ] Buy a card\n\n___\n\n## Personal\n",
        ),
        spec(
            "append",
            "append-end-lands-below-the-calendar-child",
            Some(
                "## Day planner\n- [ ] Walk\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n\n## Personal\n",
            ),
            None,
            w(
                "end",
                "daily/2026-10-02.md",
                append_op(
                    planner(),
                    &["- [ ] Buy a card"],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n- [ ] Buy a card\n\n## Personal\n",
        ),
        spec(
            "append",
            "append-before-children-stays-with-the-planner",
            Some(
                "## Day planner\n- [ ] Walk\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n\n## Personal\n",
            ),
            None,
            w(
                "own",
                "daily/2026-10-02.md",
                append_op(
                    planner(),
                    &["- [ ] Buy a card"],
                    Placement::BeforeChildren,
                    false,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n- [ ] Buy a card\n\n### Calendar\n- [ ] 12:30 Lunch <!--gcal:a-->\n\n## Personal\n",
        ),
        spec(
            "append",
            "journal-paragraph-gets-a-blank-line",
            Some("## Journal\n\nSlept badly.\n\n## Day planner\n"),
            None,
            w(
                "journal",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading::new("Journal")),
                    &["**21:14** · Late thought."],
                    Placement::End,
                    true,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## Journal\n\nSlept badly.\n\n**21:14** · Late thought.\n\n## Day planner\n",
        ),
        spec(
            "append",
            "first-paragraph-sits-right-under-the-heading",
            Some("## Journal\n\n## Day planner\n"),
            None,
            w(
                "journal2",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading::new("Journal")),
                    &["**08:10** · First."],
                    Placement::End,
                    true,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## Journal\n**08:10** · First.\n\n## Day planner\n",
        ),
        spec(
            "append",
            "append-of-already-present-lines-is-a-noop",
            Some("## Day planner\n- [ ] Walk\n"),
            None,
            w(
                "noop",
                "daily/2026-10-02.md",
                append_op(planner(), &["- [ ] Walk"], Placement::End, false, false),
            ),
            Outcome::Noop,
            true,
            "## Day planner\n- [ ] Walk\n",
        ),
        spec(
            "append",
            "append-to-end-of-file",
            Some("# Title\n\ntext\n"),
            None,
            w(
                "eof",
                "note.md",
                append_op(None, &["more"], Placement::End, true, false),
            ),
            Outcome::Applied,
            false,
            "# Title\n\ntext\n\nmore\n",
        ),
        spec(
            "append",
            "template-seeds-a-missing-note",
            None,
            Some("# Day\n\n## Journal\n\n___\n\n## Day planner\n"),
            w(
                "seed",
                "daily/2026-10-03.md",
                append_op(planner(), &["- [ ] Dentist"], Placement::End, false, true),
            ),
            Outcome::Created,
            false,
            "# Day\n\n## Journal\n\n___\n\n## Day planner\n- [ ] Dentist\n",
        ),
        spec(
            "append",
            "an-empty-append-only-seeds-a-missing-note",
            None,
            Some("# Day\n\n# Plan\n\n## First\n- [ ] \n\n## Wins\n_Tell me._"),
            w(
                "seed-only",
                "daily/2026-10-03.md",
                append_op(None, &[], Placement::End, false, true),
            ),
            Outcome::Created,
            false,
            "# Day\n\n# Plan\n\n## First\n- [ ] \n\n## Wins\n_Tell me._",
        ),
        spec(
            "append",
            "an-empty-append-leaves-an-existing-note-alone",
            Some("# Day\n\n## Day planner\n- [x] Walk\n"),
            Some("# Day\n\n## Day planner\n"),
            w(
                "seed-only-existing",
                "daily/2026-10-03.md",
                append_op(None, &[], Placement::End, false, true),
            ),
            Outcome::Noop,
            true,
            "# Day\n\n## Day planner\n- [x] Walk\n",
        ),
        spec(
            "replace_line",
            "a-line-with-no-words-is-never-the-target",
            Some("## Day planner\n\n- [ ] \n- [ ] Walk\n"),
            None,
            w(
                "wordless",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: planner(),
                    line_hash: line_hash("- [ ] "),
                    ordinal: 0,
                    new_line: "- [ ] Dentist".into(),
                },
            ),
            Outcome::KeptBoth,
            false,
            "## Day planner\n\n- [ ] \n- [ ] Walk\n- [ ] Dentist <!--thock:also-->\n",
        ),
        spec(
            "append",
            "no-template-makes-a-bare-note",
            None,
            None,
            w(
                "bare",
                "daily/2026-10-03.md",
                append_op(planner(), &["- [ ] Dentist"], Placement::End, false, true),
            ),
            Outcome::Created,
            false,
            "## Day planner\n- [ ] Dentist\n\n",
        ),
        spec(
            "headings",
            "missing-section-goes-before-the-agent-heading",
            Some("# Day\n\n## Personal\n\n- Groceries\n\n# Daily Closure\n\nSummary.\n"),
            None,
            w(
                "agent",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading::new("Asked on the go")),
                    &["An answer."],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::SectionAdded,
            false,
            "# Day\n\n## Personal\n\n- Groceries\n\n## Asked on the go\nAn answer.\n\n# Daily Closure\n\nSummary.\n",
        ),
        spec(
            "headings",
            "missing-section-goes-at-the-end-without-agent-headings",
            Some("# Day\n\n## Journal\nfoo\n"),
            None,
            w(
                "tail",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading::new("Personal")),
                    &["- x"],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::SectionAdded,
            false,
            "# Day\n\n## Journal\nfoo\n\n## Personal\n- x\n",
        ),
        spec(
            "headings",
            "decorated-heading-matches-by-key",
            Some("## 📅 **Day planner**:\n- [ ] Walk\n"),
            None,
            w(
                "key",
                "daily/2026-10-02.md",
                append_op(planner(), &["- [ ] Card"], Placement::End, false, false),
            ),
            Outcome::Applied,
            false,
            "## 📅 **Day planner**:\n- [ ] Walk\n- [ ] Card\n",
        ),
        spec(
            "headings",
            "exact-match-beats-key-match",
            Some("## Day-planner\n- a\n## Day planner\n- b\n"),
            None,
            w(
                "exact",
                "daily/2026-10-02.md",
                append_op(planner(), &["- c"], Placement::End, false, false),
            ),
            Outcome::Applied,
            false,
            "## Day-planner\n- a\n## Day planner\n- b\n- c\n",
        ),
        spec(
            "headings",
            "level-is-ignored-when-matching",
            Some("# Day planner\n- a\n"),
            None,
            w(
                "level",
                "daily/2026-10-02.md",
                append_op(planner(), &["- b"], Placement::End, false, false),
            ),
            Outcome::Applied,
            false,
            "# Day planner\n- a\n- b\n",
        ),
        spec(
            "headings",
            "heading-in-a-fence-is-not-a-heading",
            Some("# Notes\n```\n## Day planner\n```\n"),
            None,
            w(
                "fence",
                "daily/2026-10-02.md",
                append_op(planner(), &["- a"], Placement::End, false, false),
            ),
            Outcome::SectionAdded,
            false,
            "# Notes\n```\n## Day planner\n```\n\n## Day planner\n- a\n",
        ),
        spec(
            "headings",
            "yaml-comment-in-front-matter-is-not-a-heading",
            Some("---\n# Day planner\n---\n# Note\n"),
            None,
            w(
                "yaml",
                "daily/2026-10-02.md",
                append_op(planner(), &["- a"], Placement::End, false, false),
            ),
            Outcome::SectionAdded,
            false,
            "---\n# Day planner\n---\n# Note\n\n## Day planner\n- a\n",
        ),
        spec(
            "headings",
            "created-heading-uses-the-requested-level",
            Some("# Note\n"),
            None,
            w(
                "lvl1",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading {
                        text: "Asked on the go".into(),
                        level: 1,
                        ordinal: 0,
                    }),
                    &["Answer."],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::SectionAdded,
            false,
            "# Note\n\n# Asked on the go\nAnswer.\n",
        ),
        spec(
            "remove_line",
            "remove-is-one-line",
            Some("## Day planner\n- [ ] Walk\n- [ ] Card\n\n## Personal\n"),
            None,
            w(
                "rm",
                "daily/2026-10-02.md",
                Operation::RemoveLine {
                    heading: planner(),
                    line_hash: line_hash("Card"),
                    ordinal: 0,
                },
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n\n## Personal\n",
        ),
        spec(
            "remove_line",
            "remove-of-a-missing-line-is-a-noop",
            Some("## Day planner\n- [ ] Walk\n"),
            None,
            w(
                "rm2",
                "daily/2026-10-02.md",
                Operation::RemoveLine {
                    heading: planner(),
                    line_hash: line_hash("Card"),
                    ordinal: 0,
                },
            ),
            Outcome::Noop,
            true,
            "## Day planner\n- [ ] Walk\n",
        ),
        spec(
            "move_block",
            "move-to-the-top-of-its-group",
            Some(BACKLOG),
            None,
            w(
                "mv1",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(Heading::new("Soon")),
                    line_hash: line_hash("Call the dentist"),
                    ordinal: 0,
                    to: Some(Heading::new("Soon")),
                    place: Place::Top,
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Call the dentist\n- [ ] Renew passport\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "move-after-an-anchor-carries-the-children",
            Some(BACKLOG),
            None,
            w(
                "mv2",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Fix the gate"),
                    ordinal: 0,
                    to: Some(Heading::new("Soon")),
                    place: Place::After {
                        line_hash: line_hash("Renew passport"),
                        ordinal: 0,
                    },
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "move-into-another-category",
            Some(BACKLOG),
            None,
            w(
                "mv3",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(Heading::new("Soon")),
                    line_hash: line_hash("Call the dentist"),
                    ordinal: 0,
                    to: Some(category("Thock")),
                    place: Place::End,
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n- [ ] Call the dentist\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "move-to-someday-lands-loose",
            Some(BACKLOG),
            None,
            w(
                "mv4",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(Heading::new("Soon")),
                    line_hash: line_hash("Renew passport"),
                    ordinal: 0,
                    to: Some(Heading::new("Someday")),
                    place: Place::End,
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n- [ ] Renew passport\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "move-to-someday-recreates-its-category",
            Some(BACKLOG),
            None,
            w(
                "mv5",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Buy a smoke alarm"),
                    ordinal: 0,
                    to: Some(category("Home")),
                    place: Place::End,
                    new_line: None,
                    create_under: Some(Heading::new("Someday")),
                },
            ),
            Outcome::SectionAdded,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n### Home\n- [ ] Buy a smoke alarm\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "move-creates-a-missing-category",
            Some(BACKLOG),
            None,
            w(
                "mv6",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Buy a smoke alarm"),
                    ordinal: 0,
                    to: Some(category("Garden")),
                    place: Place::End,
                    new_line: None,
                    create_under: Some(Heading::new("Someday")),
                },
            ),
            Outcome::SectionAdded,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n### Garden\n- [ ] Buy a smoke alarm\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "tick-lands-in-completed-with-the-stamp",
            Some(BACKLOG),
            None,
            w(
                "mv7",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Fix the gate"),
                    ordinal: 0,
                    to: Some(Heading::new("Completed")),
                    place: Place::End,
                    new_line: Some("- [x] Fix the gate ✅ 2026-10-06".into()),
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n- [x] Fix the gate ✅ 2026-10-06\n  - the hinge first\n\n  - then the latch\n",
        ),
        spec(
            "move_block",
            "a-missing-source-is-a-noop",
            Some(BACKLOG),
            None,
            w(
                "mv8",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(Heading::new("Soon")),
                    line_hash: line_hash("Not here"),
                    ordinal: 0,
                    to: Some(Heading::new("Someday")),
                    place: Place::End,
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Noop,
            false,
            BACKLOG,
        ),
        spec(
            "move_block",
            "a-missing-anchor-lands-at-the-end",
            Some(BACKLOG),
            None,
            w(
                "mv9",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(Heading::new("Soon")),
                    line_hash: line_hash("Call the dentist"),
                    ordinal: 0,
                    to: Some(category("Thock")),
                    place: Place::After {
                        line_hash: line_hash("Nowhere"),
                        ordinal: 0,
                    },
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n- [ ] Call the dentist\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "move_block",
            "dropping-where-it-is-changes-nothing",
            Some(BACKLOG),
            None,
            w(
                "mv10",
                "backlog.md",
                Operation::MoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Buy a smoke alarm"),
                    ordinal: 0,
                    to: Some(category("Home")),
                    place: Place::After {
                        line_hash: line_hash("Fix the gate"),
                        ordinal: 0,
                    },
                    new_line: None,
                    create_under: None,
                },
            ),
            Outcome::Noop,
            true,
            BACKLOG,
        ),
        spec(
            "remove_block",
            "remove-takes-the-children",
            Some(BACKLOG),
            None,
            w(
                "rb1",
                "backlog.md",
                Operation::RemoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Fix the gate"),
                    ordinal: 0,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n- [ ] Week widget\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "remove_block",
            "removing-the-only-task-leaves-one-blank-line",
            Some(BACKLOG),
            None,
            w(
                "rb2",
                "backlog.md",
                Operation::RemoveBlock {
                    heading: Some(category("Thock")),
                    line_hash: line_hash("Week widget"),
                    ordinal: 0,
                },
            ),
            Outcome::Applied,
            false,
            "# Backlog\n\n## Soon\n\n- [ ] Renew passport\n- [ ] Call the dentist\n\n### Home\n\n- [ ] Fix the gate\n  - the hinge first\n\n  - then the latch\n- [ ] Buy a smoke alarm\n\n## Someday\n\n- [ ] Learn woodworking\n\n### Thock\n\n## Completed\n\n- [x] Book the car ✅ 2026-10-01\n",
        ),
        spec(
            "remove_block",
            "remove-of-a-missing-block-is-a-noop",
            Some(BACKLOG),
            None,
            w(
                "rb3",
                "backlog.md",
                Operation::RemoveBlock {
                    heading: Some(category("Home")),
                    line_hash: line_hash("Not here"),
                    ordinal: 0,
                },
            ),
            Outcome::Noop,
            true,
            BACKLOG,
        ),
        spec(
            "replace_section",
            "fresh-base-replaces-the-body",
            Some("## Goals\n- a\n- b\n\n## Notes\n"),
            None,
            w(
                "rs",
                "weekly/2026-W40.md",
                Operation::ReplaceSection {
                    heading: Heading::new("Goals"),
                    base_hash: section_hash("## Goals\n- a\n- b\n", &Heading::new("Goals"))
                        .unwrap_or_default(),
                    lines: vec!["- a".into(), "- c".into()],
                },
            ),
            Outcome::Applied,
            false,
            "## Goals\n- a\n- c\n\n## Notes\n",
        ),
        spec(
            "replace_section",
            "stale-base-keeps-both",
            Some("## Goals\n- a\n- b\n\n## Notes\n"),
            None,
            w(
                "rs2",
                "weekly/2026-W40.md",
                Operation::ReplaceSection {
                    heading: Heading::new("Goals"),
                    base_hash: "0000000000000000".into(),
                    lines: vec!["- a".into(), "- d".into()],
                },
            ),
            Outcome::KeptBoth,
            false,
            "## Goals\n- a\n- b\n\n- a <!--thock:also-->\n- d\n\n## Notes\n",
        ),
        spec(
            "replace_section",
            "body-excludes-the-closing-rule",
            Some("## Goals\n\n- a\n\n___\n\n## Notes\n"),
            None,
            w(
                "rs3",
                "weekly/2026-W40.md",
                Operation::ReplaceSection {
                    heading: Heading::new("Goals"),
                    base_hash: section_hash(
                        "## Goals\n\n- a\n\n___\n\n## Notes\n",
                        &Heading::new("Goals"),
                    )
                    .unwrap_or_default(),
                    lines: vec!["- b".into()],
                },
            ),
            Outcome::Applied,
            false,
            "## Goals\n- b\n\n___\n\n## Notes\n",
        ),
        spec(
            "create",
            "create-if-missing",
            None,
            None,
            w(
                "c1",
                "inbox/2026-10-02-1358-idea.md",
                Operation::Create {
                    content: "---\nsource: thock-ios\n---\n\n# Idea\n".into(),
                },
            ),
            Outcome::Created,
            false,
            "---\nsource: thock-ios\n---\n\n# Idea\n",
        ),
        spec(
            "create",
            "create-on-a-different-file-appends",
            Some("Already here.\n"),
            None,
            w(
                "c2",
                "inbox/2026-10-02-1358-idea.md",
                Operation::Create {
                    content: "# Idea\nIts text.\n".into(),
                },
            ),
            Outcome::Applied,
            false,
            "Already here.\n\n# Idea\nIts text.\n",
        ),
        spec(
            "create",
            "create-on-the-same-content-is-a-noop",
            Some("# Idea\r\n"),
            None,
            w(
                "c3",
                "inbox/2026-10-02-1358-idea.md",
                Operation::Create {
                    content: "# Idea\n".into(),
                },
            ),
            Outcome::Noop,
            true,
            "# Idea\r\n",
        ),
        spec(
            "line_endings",
            "crlf-is-preserved-and-used",
            Some("## Day planner\r\n- [ ] Walk\r\n"),
            None,
            w(
                "crlf",
                "daily/2026-10-02.md",
                append_op(planner(), &["- [ ] Card"], Placement::End, false, false),
            ),
            Outcome::Applied,
            false,
            "## Day planner\r\n- [ ] Walk\r\n- [ ] Card\r\n",
        ),
        spec(
            "line_endings",
            "missing-final-newline-stays-missing",
            Some("## Day planner\n- [ ] Walk"),
            None,
            w(
                "nofinal",
                "daily/2026-10-02.md",
                append_op(planner(), &["- [ ] Card"], Placement::End, false, false),
            ),
            Outcome::Applied,
            false,
            "## Day planner\n- [ ] Walk\n- [ ] Card",
        ),
        spec(
            "line_endings",
            "mixed-endings-follow-the-majority",
            Some("## A\r\n- x\r\n- y\n"),
            None,
            w(
                "mixed",
                "daily/2026-10-02.md",
                append_op(
                    Some(Heading::new("A")),
                    &["- z"],
                    Placement::End,
                    false,
                    false,
                ),
            ),
            Outcome::Applied,
            false,
            "## A\r\n- x\r\n- y\n- z\r\n",
        ),
        spec(
            "line_endings",
            "replace-keeps-the-lines-ending",
            Some("## A\r\n- [ ] x\r\n"),
            None,
            w(
                "rep",
                "daily/2026-10-02.md",
                Operation::ReplaceLine {
                    heading: Some(Heading::new("A")),
                    line_hash: line_hash("x"),
                    ordinal: 0,
                    new_line: "- [x] x".into(),
                },
            ),
            Outcome::Applied,
            false,
            "## A\r\n- [x] x\r\n",
        ),
        // V59 §11.2: the phone's check-in writes, as health_section_operation
        // builds them.
        spec(
            "replace_section",
            "health-check-in-replaces-the-section-against-a-current-base",
            Some(HEALTH_DAY),
            None,
            w(
                "health-rs1",
                "daily/2026-12-11.md",
                Operation::ReplaceSection {
                    heading: health_heading(0),
                    base_hash: section_hash(HEALTH_DAY, &health_heading(0)).unwrap_or_default(),
                    lines: owned_lines(&[
                        "",
                        "- Check-in: nothing unusual",
                        "- Had: nothing",
                        "- Answered: 2026-12-11 22:10",
                    ]),
                },
            ),
            Outcome::Applied,
            false,
            "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: nothing unusual\n- Had: nothing\n- Answered: 2026-12-11 22:10\n\n# Daily Closure\n",
        ),
        spec(
            "replace_section",
            "health-check-in-against-a-stale-base-keeps-both",
            Some(HEALTH_DAY),
            None,
            w(
                "health-rs2",
                "daily/2026-12-11.md",
                Operation::ReplaceSection {
                    heading: health_heading(0),
                    // The phone's copy held an older section.
                    base_hash: "0000000000000000".into(),
                    lines: owned_lines(&[
                        "",
                        "- Check-in: nothing unusual",
                        "- Had: nothing",
                        "- Answered: 2026-12-11 22:10",
                    ]),
                },
            ),
            Outcome::KeptBoth,
            false,
            // V34 rule 8's blank line plus the body's own leading blank line:
            // two, until the next answer replaces the section whole.
            "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: headache\n- Answered: 2026-12-11 21:42\n\n\n- Check-in: nothing unusual <!--thock:also-->\n- Had: nothing\n- Answered: 2026-12-11 22:10\n\n# Daily Closure\n",
        ),
        spec(
            "append",
            "health-check-in-adds-the-section-to-an-existing-note",
            Some("# 2026-12-11\n\n## Journal\n\n- Long day.\n\n# Daily Closure\n\n## Done\n- x\n"),
            None,
            w(
                "health-ap1",
                "daily/2026-12-11.md",
                append_op(
                    Some(Heading::new("Health")),
                    &["", "- Check-in: headache", "- Answered: 2026-12-11 21:42"],
                    Placement::End,
                    false,
                    true,
                ),
            ),
            Outcome::SectionAdded,
            false,
            "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: headache\n- Answered: 2026-12-11 21:42\n\n# Daily Closure\n\n## Done\n- x\n",
        ),
        spec(
            "append",
            "health-check-in-creates-the-note-from-its-template",
            None,
            Some("# 2026-12-11\n\n## Journal\n\n___\n"),
            w(
                "health-ap2",
                "daily/2026-12-11.md",
                append_op(
                    Some(Heading::new("Health")),
                    &["", "- Check-in: headache", "- Answered: 2026-12-11 21:42"],
                    Placement::End,
                    false,
                    true,
                ),
            ),
            Outcome::Created,
            false,
            "# 2026-12-11\n\n## Journal\n\n___\n\n## Health\n\n- Check-in: headache\n- Answered: 2026-12-11 21:42\n",
        ),
        spec(
            "append",
            "health-check-in-anchored-fallback-lands-before-the-closure",
            Some("# 2026-12-11\n\n## Journal\n\n### Health\n\nMy own prose.\n\n# Daily Closure\n"),
            None,
            w(
                "health-ap3",
                "daily/2026-12-11.md",
                Operation::Append {
                    heading: None,
                    lines: owned_lines(&[
                        "",
                        "## Health",
                        "",
                        "- Check-in: nausea",
                        "- Answered: 2026-12-11 21:30",
                    ]),
                    placement: Placement::End,
                    blank_line_before: false,
                    create_from_template: false,
                    after: Some(Anchor {
                        line_hash: line_hash("My own prose."),
                        ordinal: 0,
                    }),
                },
            ),
            Outcome::Applied,
            false,
            "# 2026-12-11\n\n## Journal\n\n### Health\n\nMy own prose.\n\n## Health\n\n- Check-in: nausea\n- Answered: 2026-12-11 21:30\n\n# Daily Closure\n",
        ),
        // A phone that hadn't seen the desk's answer built a section-creating
        // append; on the desk it lands at the end of the existing section, and
        // the parse reads two answers.
        spec(
            "append",
            "health-check-in-meets-a-section-the-phone-has-not-seen",
            Some(
                "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: headache\n- Had: alcohol\n- Answered: 2026-12-11 21:10\n\n# Daily Closure\n\n## Done\n- x\n",
            ),
            None,
            w(
                "health-ap4",
                "daily/2026-12-11.md",
                append_op(
                    Some(Heading::new("Health")),
                    &[
                        "",
                        "- Check-in: nothing unusual",
                        "- Had: nothing",
                        "- Answered: 2026-12-11 21:42",
                    ],
                    Placement::End,
                    false,
                    true,
                ),
            ),
            Outcome::Applied,
            false,
            "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: headache\n- Had: alcohol\n- Answered: 2026-12-11 21:10\n\n- Check-in: nothing unusual\n- Had: nothing\n- Answered: 2026-12-11 21:42\n\n# Daily Closure\n\n## Done\n- x\n",
        ),
        // V59 §11.3: the phone's health log writes. The seed is
        // health_log_seed(path), which the desk hands to apply().
        spec(
            "append",
            "health-log-creates-the-file-with-its-title",
            None,
            Some("# Health log 2026-12\n"),
            w(
                "health-log1",
                "health/log/2026-12.md",
                append_op(None, &[HEALTH_SLEEP], Placement::End, false, true),
            ),
            Outcome::Created,
            false,
            "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n",
        ),
        spec(
            "append",
            "health-log-appends-to-the-existing-file",
            Some(
                "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n",
            ),
            None,
            w(
                "health-log2",
                "health/log/2026-12.md",
                append_op(None, &[HEALTH_VITALS], Placement::End, false, true),
            ),
            Outcome::Applied,
            false,
            "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n- 2026-12-11 vitals rhr 52 steps 8421 <!--hk:vitals:2026-12-11-->\n",
        ),
        spec(
            "append",
            "health-log-repeated-line-is-a-noop",
            Some(
                "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n- 2026-12-11 vitals rhr 52 steps 8421 <!--hk:vitals:2026-12-11-->\n",
            ),
            None,
            w(
                "health-log3",
                "health/log/2026-12.md",
                append_op(None, &[HEALTH_VITALS], Placement::End, false, true),
            ),
            Outcome::Noop,
            true,
            "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n- 2026-12-11 vitals rhr 52 steps 8421 <!--hk:vitals:2026-12-11-->\n",
        ),
        // V63 §5.2: an energy reading, from either device.
        spec(
            "append",
            "health-log-energy-appends-to-the-existing-file",
            Some(
                "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n",
            ),
            None,
            w(
                "health-energy1",
                "health/log/2026-12.md",
                append_op(None, &[HEALTH_ENERGY], Placement::End, false, true),
            ),
            Outcome::Applied,
            false,
            "# Health log 2026-12\n- 2026-12-11 sleep 23:10–06:45 asleep 6h52 <!--hk:sleep:2026-12-11-->\n- 2026-12-20 energy 10:04 3\n",
        ),
        spec(
            "append",
            "health-log-energy-creates-the-file-with-its-title",
            None,
            Some("# Health log 2026-12\n"),
            w(
                "health-energy2",
                "health/log/2026-12.md",
                append_op(None, &[HEALTH_ENERGY], Placement::End, false, true),
            ),
            Outcome::Created,
            false,
            "# Health log 2026-12\n- 2026-12-20 energy 10:04 3\n",
        ),
    ];
    // A move whose source is gone leaves the note alone, so its effect is
    // not there to find afterwards either.
    if let Some(case) = cases
        .iter_mut()
        .find(|case| case.name == "a-missing-source-is-a-noop")
    {
        case.present_after = false;
    }
    cases
}

fn write_case(spec: &Spec) -> Case {
    let write = spec.write.clone().unwrap_or_else(roundtrip_probe);
    let before = spec.before.as_deref();
    if let Some(text) = before {
        assert_eq!(
            effect_present(text, &write),
            spec.present_before,
            "{}: present before",
            spec.name
        );
    }
    let Applied { text, outcome } = apply(before, &write, spec.seed.as_deref());
    if let Some(expected) = &spec.expected {
        assert_eq!(&text, expected, "{}: text", spec.name);
    }
    assert_eq!(outcome, spec.outcome, "{}: outcome", spec.name);
    assert_eq!(
        effect_present(&text, &write),
        spec.present_after,
        "{}: present after",
        spec.name
    );
    Case {
        name: spec.name.replace('-', " "),
        before: spec.before.clone(),
        seed: spec.seed.clone(),
        write: spec
            .write
            .as_ref()
            .map(|write| serde_json::from_str(&write.to_json()).expect("write json")),
        after: text,
        outcome,
        effect_present_before: spec.present_before,
        effect_present_after: spec.present_after,
    }
}

fn pretty(value: &impl Serialize) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("serialisable");
    text.push('\n');
    text
}

#[test]
fn generate_fixtures() {
    if !writing() {
        return;
    }
    let root = fixtures_root();
    for area in AREAS {
        let dir = root.join(area);
        fs::create_dir_all(&dir).expect("mkdir");
        for entry in fs::read_dir(&dir).expect("readable").flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("gen-") || name.starts_with("hand-") {
                fs::remove_file(entry.path()).expect("remove stale fixture");
            }
        }
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for note in notes() {
        for spec in matrix(&note) {
            let case = write_case(&spec);
            let path = root.join(spec.area).join(format!("gen-{}.json", spec.name));
            fs::write(&path, pretty(&case)).expect("write fixture");
            *counts.entry(spec.area).or_default() += 1;
        }
    }
    for spec in hand_cases() {
        let case = write_case(&spec);
        let path = root
            .join(spec.area)
            .join(format!("hand-{}.json", spec.name));
        fs::write(&path, pretty(&case)).expect("write fixture");
        *counts.entry(spec.area).or_default() += 1;
    }
    eprintln!("fixtures written: {counts:?}");

    let mut hashes = Vec::new();
    for line in [
        "- [ ] 09:30 - 11:00 Deep work",
        "- [x] 09:30 - 11:00 Deep work",
        "- [ ] 09:30–11:00 Deep work",
        "- [ ] 09:30 — 11:00 Deep work",
        "- [ ] 09:30 to 11:00 Deep work",
        "- [ ] 9:30 Deep work",
        "- [ ] 23:00 - 24:00 Deep work",
        "  - [ ] Deep work",
        "* [X] Deep  work  ",
        "+ Deep work",
        "1. Deep work",
        "12) Deep work",
        "Deep work",
        "- [ ] Deep work <!--gcal:aaaaaaaaaaaa-->",
        "- [ ] Deep work <!--gcal:aaaaaaaaaaaa--> <!--thock:also-->",
        "- [ ] 09:30abc glued time",
        "- [ ] 25:00 not a time",
        "- Groceries: eggs, spinach, lemons 🍋",
        "**21:14** · Slept badly, but the walk fixed it",
        "- [ ] Café com Ana às 12:30",
        "- [ ] 日次計画を見直す",
        "- [ ]",
        "<!-- only a comment -->",
        "",
        "1234567890. ten digits is not a marker",
        "| Report | Friday |",
        "> \"The days are long, but the years are short.\"",
    ] {
        hashes.push(HashVector::Line {
            line: line.into(),
            line_hash: line_hash(line),
        });
    }
    for text in [
        "Day planner",
        "📅 **Day planner**:",
        "Day-planner",
        "[Day planner](plan.md)",
        "[[Day planner]]",
        "[[plan|Day planner]]",
        "![img](x.png)",
        "`code [x](y)` and [a](b)",
        "Journal ##",
        "日次計画",
        "Тайлан",
        "***",
        "   Asked on the go   ",
    ] {
        hashes.push(HashVector::Heading {
            text: text.into(),
            heading_key: heading_key(text),
        });
    }
    for body in [vec![], vec!["- a", "- b"], vec!["x", "", "y"]] {
        let note = format!("## S\n{}\n", body.join("\n"));
        hashes.push(HashVector::Section {
            body: body.iter().map(|line| line.to_string()).collect(),
            section_hash: section_hash(&note, &Heading::new("S")).expect("section"),
        });
    }
    fs::write(root.join("hashes.json"), pretty(&hashes)).expect("write hashes");

    let standard = base64::engine::general_purpose::STANDARD;
    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = index as u8;
    }
    let nonce: [u8; 12] = [
        0x07, 0, 0, 0, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47,
    ];
    let mut envelopes = Vec::new();
    for (context, plaintext) in [
        (
            Context::File {
                path: "daily/2026-10-02.md".into(),
                blob_id: "5d2c1f0e9a8b7c6d5e4f3a2b1c0d9e8f".into(),
            },
            b"# Thursday\n\n## Journal\n\nSlept badly.\n".to_vec(),
        ),
        (
            Context::File {
                path: "reference/clips/caf\u{e9}.md".into(),
                blob_id: "00000000000000000000000000000001".into(),
            },
            Vec::new(),
        ),
        (
            Context::Write {
                client_id: "0f7e0b1a-3c4d-4e5f-8a9b-0c1d2e3f4a5b".into(),
            },
            br#"{"v":1,"client_id":"0f7e0b1a-3c4d-4e5f-8a9b-0c1d2e3f4a5b","path":"daily/2026-10-02.md","made_at":"2026-10-02T13:58:02Z","device_id":"c41a2f8e9b7d1c35","kind":"append","heading":{"text":"Day planner","level":2,"ordinal":0},"lines":["- [ ] Buy a card"],"placement":"end","blank_line_before":false,"create_from_template":false}"#.to_vec(),
        ),
    ] {
        let envelope = seal_with_nonce(&key, &nonce, context.clone(), &plaintext);
        let context_value = match &context {
            Context::File { path, blob_id } => serde_json::json!({"kind": "file", "path": path, "blob_id": blob_id}),
            Context::Write { client_id } => serde_json::json!({"kind": "write", "client_id": client_id}),
        };
        envelopes.push(EnvelopeVector::Sealed {
            key: hex::encode(key),
            nonce: hex::encode(nonce),
            context: context_value,
            plaintext: standard.encode(&plaintext),
            envelope: standard.encode(&envelope),
            content_hash: content_hash(&envelope),
        });
    }
    envelopes.push(EnvelopeVector::KeyCheck {
        key: hex::encode(key),
        key_check: key_check(&key),
    });
    fs::write(root.join("envelope.json"), pretty(&envelopes)).expect("write envelopes");
}

// ---------------------------------------------------------------------------
// Tag vectors (V59 §5.1): `tags.json`, hand-written.

#[derive(Debug, Deserialize)]
struct TagVectors {
    lines: Vec<LineTagsVector>,
    notes: Vec<TagNoteVector>,
    queries: Vec<TagQueryVector>,
    matches: Vec<TagMatchVector>,
    line_dates: Vec<LineDateVector>,
    front_matter_dates: Vec<FrontMatterDateVector>,
}

#[derive(Debug, Deserialize)]
struct LineTagsVector {
    line: String,
    tags: Vec<ExpectedLineTag>,
}

#[derive(Debug, Deserialize)]
struct ExpectedLineTag {
    tag: String,
    source: String,
}

#[derive(Debug, Deserialize)]
struct TagNoteVector {
    name: String,
    path: String,
    daily: DailyVector,
    note: String,
    lines: Vec<ExpectedTaggedLine>,
}

#[derive(Debug, Deserialize)]
struct ExpectedTaggedLine {
    line: usize,
    tags: Vec<String>,
    heading: Option<String>,
    text: String,
    date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TagQueryVector {
    query: String,
    normalized: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TagMatchVector {
    tag: String,
    query: String,
    matches: bool,
}

#[derive(Debug, Deserialize)]
struct LineDateVector {
    line: String,
    date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FrontMatterDateVector {
    note: String,
    date: Option<String>,
}

#[test]
fn tag_vectors_match() {
    let vectors: TagVectors = read_json("tags.json");
    assert!(vectors.lines.len() >= 50);
    for vector in &vectors.lines {
        let found: Vec<(String, String)> = line_tags(&vector.line)
            .into_iter()
            .map(|found| (found.tag, vector.line[found.range].to_string()))
            .collect();
        let expected: Vec<(String, String)> = vector
            .tags
            .iter()
            .map(|expected| (expected.tag.clone(), expected.source.clone()))
            .collect();
        assert_eq!(found, expected, "{:?}", vector.line);
    }

    for case in &vectors.notes {
        let label = &case.name;
        let found = parse_note_tags(&case.note, &case.path, &case.daily.notes());
        assert_eq!(found.len(), case.lines.len(), "{label}: {found:?}");
        for (found, expected) in found.iter().zip(&case.lines) {
            assert_eq!(found.line, expected.line, "{label}: line");
            assert_eq!(found.tags, expected.tags, "{label}: tags");
            assert_eq!(found.heading, expected.heading, "{label}: heading");
            assert_eq!(found.text, expected.text, "{label}: text");
            assert_eq!(
                found.date,
                expected.date.as_deref().map(vector_date),
                "{label}: date"
            );
        }
    }

    for vector in &vectors.queries {
        assert_eq!(
            normalize_tag(&vector.query),
            vector.normalized,
            "{:?}",
            vector.query
        );
    }
    for vector in &vectors.matches {
        assert_eq!(
            tag_matches(&vector.tag, &vector.query),
            vector.matches,
            "{vector:?}"
        );
    }
    for vector in &vectors.line_dates {
        assert_eq!(
            line_date(&vector.line),
            vector.date.as_deref().map(vector_date),
            "{vector:?}"
        );
    }
    for vector in &vectors.front_matter_dates {
        assert_eq!(
            front_matter_date(&vector.note),
            vector.date.as_deref().map(vector_date),
            "{vector:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Health vectors (V59 §6.1–§6.4): `health.json`, hand-written.

#[derive(Debug, Deserialize)]
struct HealthVectors {
    keys: Vec<(String, String)>,
    check_in: Vec<CheckInVector>,
    medications: Vec<MedicationsVector>,
    expected: Vec<ExpectedVector>,
    rollover: Vec<RolloverVector>,
    bedtime: Vec<BedtimeVector>,
    sections: Vec<HealthSectionVector>,
    build: Vec<HealthBuildVector>,
    log_lines: Vec<HealthLogVector>,
    energy_slots: Vec<EnergySlotVector>,
}

#[derive(Debug, Deserialize)]
struct EnergySlotVector {
    name: String,
    times: Vec<String>,
    readings: Vec<String>,
    now: String,
    open: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CheckInVector {
    name: String,
    text: String,
    bedtime: String,
    symptoms: Vec<(String, String)>,
    exposures: Vec<(String, String)>,
    energy: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MedicationsVector {
    name: String,
    text: String,
    medications: Vec<MedicationVector>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct MedicationVector {
    name: String,
    key: String,
    dose: Option<String>,
    schedule: ScheduleVector,
    since: Option<String>,
    until: Option<String>,
    other: Vec<(String, String)>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(untagged)]
enum ScheduleVector {
    Named(String),
    Days(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct ExpectedVector {
    name: String,
    text: String,
    day: String,
    active: Vec<String>,
    expected: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RolloverVector {
    now: String,
    day: String,
}

#[derive(Debug, Deserialize)]
struct BedtimeVector {
    day: String,
    bedtime: String,
    due: String,
}

#[derive(Debug, Deserialize)]
struct HealthSectionVector {
    name: String,
    note: String,
    versions: usize,
    entry: Option<HealthEntryVector>,
}

#[derive(Debug, Deserialize)]
struct HealthEntryVector {
    check_in: Option<CheckInValue>,
    had: Option<Vec<String>>,
    took: Option<Vec<String>>,
    note: Option<String>,
    answered: Option<String>,
    other: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CheckInValue {
    NothingUnusual(String),
    Symptoms(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct HealthBuildVector {
    name: String,
    note: Option<String>,
    seed: Option<String>,
    entry: HealthEntryVector,
    lines: Vec<String>,
    /// `replace_section`, `append`, or `refused` when the section couldn't
    /// be read back where it would land.
    operation: String,
    /// The note after placing; for a refusal, the line the open fence
    /// starts on, counting from 1.
    result: Option<String>,
    refused_line: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct HealthLogVector {
    line: String,
    parsed: Option<HealthLogParsed>,
    formatted: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HealthLogParsed {
    date: String,
    marker: Option<String>,
    sleep: Option<SleepVector>,
    workout: Option<WorkoutVector>,
    vitals: Option<VitalsVector>,
    energy: Option<EnergyVector>,
}

#[derive(Debug, Deserialize)]
struct EnergyVector {
    time: String,
    level: u8,
}

#[derive(Debug, Deserialize)]
struct SleepVector {
    start: String,
    end: String,
    asleep: u32,
    deep: Option<u32>,
    rem: Option<u32>,
    core: Option<u32>,
    awake: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct WorkoutVector {
    activity: String,
    start: String,
    minutes: u32,
    energy_kcal: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct VitalsVector {
    rhr: Option<u32>,
    hrv: Option<u32>,
    steps: Option<u32>,
    active_kcal: Option<u32>,
}

fn vector_minute(text: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .unwrap_or_else(|_| panic!("date and time {text:?}"))
}

fn health_entry(vector: &HealthEntryVector) -> HealthEntry {
    HealthEntry {
        check_in: vector.check_in.as_ref().map(|value| match value {
            CheckInValue::NothingUnusual(text) => {
                assert_eq!(text, "nothing unusual");
                CheckIn::NothingUnusual
            }
            CheckInValue::Symptoms(keys) => CheckIn::Symptoms(keys.clone()),
        }),
        had: vector.had.clone(),
        took: vector.took.clone(),
        note: vector.note.clone(),
        answered: vector.answered.as_deref().map(vector_minute),
        other: vector.other.clone(),
    }
}

fn schedule_vector(schedule: &Schedule) -> ScheduleVector {
    match schedule {
        Schedule::Daily => ScheduleVector::Named("daily".into()),
        Schedule::AsNeeded => ScheduleVector::Named("as needed".into()),
        Schedule::Days(days) => ScheduleVector::Days(
            days.iter()
                .map(|day| day.to_string().to_lowercase())
                .collect(),
        ),
    }
}

fn medication_vector(medication: &Medication) -> MedicationVector {
    MedicationVector {
        name: medication.name.clone(),
        key: medication.key.clone(),
        dose: medication.dose.clone(),
        schedule: schedule_vector(&medication.schedule),
        since: medication.since.map(|day| day.to_string()),
        until: medication.until.map(|day| day.to_string()),
        other: medication.other.clone(),
    }
}

fn health_record(parsed: &HealthLogParsed) -> HealthRecord {
    match (
        &parsed.sleep,
        &parsed.workout,
        &parsed.vitals,
        &parsed.energy,
    ) {
        (Some(sleep), None, None, None) => HealthRecord::Sleep(Sleep {
            start: vector_time(&sleep.start),
            end: vector_time(&sleep.end),
            asleep: sleep.asleep,
            deep: sleep.deep,
            rem: sleep.rem,
            core: sleep.core,
            awake: sleep.awake,
        }),
        (None, Some(workout), None, None) => HealthRecord::Workout(Workout {
            activity: workout.activity.clone(),
            start: vector_time(&workout.start),
            minutes: workout.minutes,
            energy_kcal: workout.energy_kcal,
        }),
        (None, None, Some(vitals), None) => HealthRecord::Vitals(Vitals {
            resting_heart_rate: vitals.rhr,
            heart_rate_variability: vitals.hrv,
            steps: vitals.steps,
            active_kcal: vitals.active_kcal,
        }),
        (None, None, None, Some(energy)) => HealthRecord::Energy(Energy {
            time: vector_time(&energy.time),
            level: energy.level,
        }),
        _ => panic!("a parsed log line names exactly one record: {parsed:?}"),
    }
}

#[test]
fn health_vectors_match() {
    let vectors: HealthVectors = read_json("health.json");
    for (label, key) in &vectors.keys {
        assert_eq!(&health_key(label), key, "{label:?}");
    }
    for vector in &vectors.check_in {
        let definition = parse_check_in(&vector.text);
        let bedtime = match definition.bedtime {
            Bedtime::Off => "off".to_string(),
            Bedtime::At(time) => time.format("%H:%M").to_string(),
        };
        assert_eq!(bedtime, vector.bedtime, "{}", vector.name);
        let pairs = |items: &[CheckInItem]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|item| (item.label.clone(), item.key.clone()))
                .collect()
        };
        assert_eq!(
            pairs(&definition.symptoms),
            vector.symptoms,
            "{}",
            vector.name
        );
        assert_eq!(
            pairs(&definition.exposures),
            vector.exposures,
            "{}",
            vector.name
        );
        let energy: Vec<String> = definition
            .energy
            .iter()
            .map(|time| time.format("%H:%M").to_string())
            .collect();
        assert_eq!(energy, vector.energy, "{}", vector.name);
    }
    for vector in &vectors.medications {
        let found: Vec<MedicationVector> = parse_medications(&vector.text)
            .iter()
            .map(medication_vector)
            .collect();
        assert_eq!(found, vector.medications, "{}", vector.name);
    }
    for vector in &vectors.expected {
        let day = vector_date(&vector.day);
        let medications = parse_medications(&vector.text);
        let keys = |keep: &dyn Fn(&Medication) -> bool| -> Vec<String> {
            medications
                .iter()
                .filter(|medication| keep(medication))
                .map(|medication| medication.key.clone())
                .collect()
        };
        assert_eq!(
            keys(&|medication| medication.is_active(day)),
            vector.active,
            "{}",
            vector.name
        );
        assert_eq!(
            keys(&|medication| medication.is_expected(day)),
            vector.expected,
            "{}",
            vector.name
        );
    }
    for vector in &vectors.rollover {
        assert_eq!(
            check_in_day(vector_minute(&vector.now)),
            vector_date(&vector.day),
            "{vector:?}"
        );
    }
    for vector in &vectors.bedtime {
        assert_eq!(
            bedtime_on(vector_date(&vector.day), vector_time(&vector.bedtime)),
            vector_minute(&vector.due),
            "{vector:?}"
        );
    }
    for vector in &vectors.sections {
        assert_eq!(
            health_section_versions(&vector.note).map_or(0, |versions| versions.len()),
            vector.versions,
            "{}",
            vector.name
        );
        assert_eq!(
            parse_health_section(&vector.note),
            vector.entry.as_ref().map(health_entry),
            "{}",
            vector.name
        );
    }
    for vector in &vectors.build {
        let entry = health_entry(&vector.entry);
        let lines = health_section_lines(&entry);
        assert_eq!(lines, vector.lines, "{}", vector.name);
        let operation = health_section_operation(vector.note.as_deref(), lines.clone());
        let placed = place_health_section(vector.note.as_deref(), vector.seed.as_deref(), lines);
        if vector.operation == "refused" {
            let expected =
                HealthPlacementError::Unreachable(vector.refused_line.unwrap_or_default());
            assert_eq!(operation, Err(expected.clone()), "{}", vector.name);
            assert_eq!(placed, Err(expected), "{}", vector.name);
            continue;
        }
        let kind = operation.map(|operation| operation.kind());
        assert_eq!(kind, Ok(vector.operation.as_str()), "{}", vector.name);
        let result = placed.unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(Some(&result), vector.result.as_ref(), "{}", vector.name);
        let mut read_back = entry.clone();
        if let Some(CheckIn::Symptoms(keys)) = &read_back.check_in
            && keys.is_empty()
        {
            read_back.check_in = Some(CheckIn::NothingUnusual);
        }
        read_back.note = read_back
            .note
            .map(|note| note.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|note| !note.is_empty());
        assert_eq!(
            parse_health_section(&result),
            Some(read_back),
            "{}: the built section reads back as its entry",
            vector.name
        );
        let again = place_health_section(Some(&result), None, health_section_lines(&entry))
            .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(
            again, result,
            "{}: placing it again changes nothing",
            vector.name
        );
    }
    for vector in &vectors.log_lines {
        let parsed = parse_health_log_line(&vector.line);
        let expected = vector.parsed.as_ref().map(|parsed| HealthLogLine {
            date: vector_date(&parsed.date),
            record: health_record(parsed),
            marker: parsed.marker.clone(),
        });
        assert_eq!(parsed, expected, "{:?}", vector.line);
        assert_eq!(
            parsed.as_ref().map(format_health_log_line),
            vector.formatted,
            "{:?}",
            vector.line
        );
        if let Some(formatted) = &vector.formatted {
            assert_eq!(
                parse_health_log_line(formatted),
                parsed,
                "{formatted:?} reads back"
            );
        }
    }
    for vector in &vectors.energy_slots {
        let times: Vec<NaiveTime> = vector.times.iter().map(|time| vector_time(time)).collect();
        let readings: Vec<NaiveDateTime> = vector
            .readings
            .iter()
            .map(|reading| vector_minute(reading))
            .collect();
        assert_eq!(
            open_energy_slot(&times, &readings, vector_minute(&vector.now)),
            vector.open.as_deref().map(vector_minute),
            "{}",
            vector.name
        );
    }
}

/// The V59 write cases (`hand-health-*`) are what the shared builder and
/// seed produce, so the phone's port can't drift from them.
#[test]
fn health_write_cases_agree_with_the_builder() {
    let case = |relative: &str| -> serde_json::Value { read_json(relative) };
    let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
    let lines_of = |value: &serde_json::Value| -> Vec<String> {
        value["write"]["lines"]
            .as_array()
            .map(|lines| lines.iter().filter_map(|line| text(line)).collect())
            .unwrap_or_default()
    };

    for (relative, kind) in [
        (
            "replace_section/hand-health-check-in-replaces-the-section-against-a-current-base.json",
            "replace_section",
        ),
        (
            "append/hand-health-check-in-adds-the-section-to-an-existing-note.json",
            "append",
        ),
        (
            "append/hand-health-check-in-creates-the-note-from-its-template.json",
            "append",
        ),
    ] {
        let case = case(relative);
        let before = text(&case["before"]);
        let operation = health_section_operation(before.as_deref(), lines_of(&case))
            .unwrap_or_else(|error| panic!("{relative}: {error}"));
        let written: Write = serde_json::from_value(case["write"].clone()).expect(relative);
        assert_eq!(operation, written.operation, "{relative}");
        assert_eq!(operation.kind(), kind, "{relative}");
    }

    // The anchored fallback: the builder's write, given the section's body.
    let fallback =
        case("append/hand-health-check-in-anchored-fallback-lands-before-the-closure.json");
    let body: Vec<String> = lines_of(&fallback).into_iter().skip(2).collect();
    let operation =
        health_section_operation(text(&fallback["before"]).as_deref(), body).expect("placed");
    let written: Write = serde_json::from_value(fallback["write"].clone()).expect("write");
    assert_eq!(operation, written.operation);

    // After a stale write, the parser takes the later answer.
    let stale = case("replace_section/hand-health-check-in-against-a-stale-base-keeps-both.json");
    let after = text(&stale["after"]).expect("after");
    let entry = parse_health_section(&after).expect("a section");
    assert_eq!(entry.check_in, Some(CheckIn::NothingUnusual));
    assert_eq!(
        health_section_versions(&after).map(|versions| versions.len()),
        Some(2)
    );

    // A phone append on top of the desk's answer: the later Answered wins,
    // and the next write replaces both answers.
    let met = case("append/hand-health-check-in-meets-a-section-the-phone-has-not-seen.json");
    let after = text(&met["after"]).expect("after");
    let entry = parse_health_section(&after).expect("a section");
    assert_eq!(entry.check_in, Some(CheckIn::NothingUnusual));
    assert_eq!(entry.had, Some(Vec::new()));
    assert!(entry.other.is_empty(), "{:?}", entry.other);
    assert_eq!(
        entry.answered.map(|answered| answered.to_string()),
        Some("2026-12-11 21:42:00".to_string())
    );
    assert_eq!(
        health_section_versions(&after).map(|versions| versions.len()),
        Some(2)
    );
    let replaced =
        place_health_section(Some(&after), None, health_section_lines(&entry)).expect("placed");
    assert_eq!(
        replaced,
        "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: nothing unusual\n- Had: nothing\n- Answered: 2026-12-11 21:42\n\n# Daily Closure\n\n## Done\n- x\n"
    );

    // The log file's seed is the core's rule.
    let created = case("append/hand-health-log-creates-the-file-with-its-title.json");
    assert_eq!(
        text(&created["seed"]),
        health_log_seed("health/log/2026-12.md")
    );
    assert_eq!(health_log_seed("health/log/2026-13.md"), None);
    assert_eq!(health_log_seed("health/2026-12.md"), None);
    for relative in [
        "append/hand-health-log-creates-the-file-with-its-title.json",
        "append/hand-health-log-appends-to-the-existing-file.json",
        "append/hand-health-log-repeated-line-is-a-noop.json",
        "append/hand-health-log-energy-appends-to-the-existing-file.json",
        "append/hand-health-log-energy-creates-the-file-with-its-title.json",
    ] {
        for line in lines_of(&case(relative)) {
            assert!(parse_health_log_line(&line).is_some(), "{relative}: {line}");
        }
    }

    // V63 §5.2: the energy write's line is the core's, and reads back as a
    // reading at that minute.
    let answered = vector_minute("2026-12-20 10:04");
    for relative in [
        "append/hand-health-log-energy-appends-to-the-existing-file.json",
        "append/hand-health-log-energy-creates-the-file-with-its-title.json",
    ] {
        let energy = case(relative);
        assert_eq!(lines_of(&energy), vec![energy_log_line(answered, 3)]);
        let after = text(&energy["after"]).expect("after");
        assert_eq!(energy_readings(&after), vec![answered], "{relative}");
    }
    assert_eq!(
        text(&case("append/hand-health-log-energy-creates-the-file-with-its-title.json")["seed"]),
        health_log_seed("health/log/2026-12.md")
    );
}
