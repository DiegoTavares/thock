//! The fixtures of `fixtures/computers/v1` (spec
//! `thock/specs/v65-vault-owner.md` §13 step 1), and a model of one owner and
//! one editing computer that runs them. The model decides nothing itself: it
//! only keeps files, queues messages and carries out what the crate says.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thock_sync_core::{
    AppliedLog, AppliedRecord, ChangeOutcome, ChangeResult, ComputerChangeRecord, DeleteChange,
    DeleteDecision, EditingComputer, EditorAction, EditorNotice, Heading, LocalFile, Operation,
    Placement, Position, PutChange, PutDecision, Row, SmallWriteRecord, Stamp, Write, already_here,
    apply, check_value, content_hash, continues, decide_delete, decide_put, is_second_version_path,
    parse_write, replay, second_version_name, second_version_names, small_write_between,
};

const SENDER: &str = "work-laptop";

type Files = BTreeMap<String, String>;

fn hash(text: &str) -> String {
    content_hash(text.as_bytes())
}

fn start_time() -> DateTime<Utc> {
    "2026-12-30T14:05:00Z".parse().expect("a valid time")
}

fn read_fixture<T: DeserializeOwned>(name: &str) -> T {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/computers/v1")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{name}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn write_from(value: &serde_json::Value) -> Write {
    parse_write(&value.to_string()).unwrap_or_else(|error| panic!("{value}: {error}"))
}

// --- the model ---

#[derive(Clone, Default)]
struct Owner {
    files: Files,
    index: BTreeMap<String, (Option<String>, u64)>,
    head: u64,
    checks: BTreeMap<u64, String>,
    log: AppliedLog,
}

impl Owner {
    fn new(files: Files, first_check: &str) -> Self {
        let mut owner = Self {
            files,
            ..Self::default()
        };
        owner.rebuild_index(first_check);
        owner
    }

    fn rebuild_index(&mut self, first_check: &str) {
        self.index.clear();
        self.head = 0;
        self.checks = BTreeMap::from([(0, first_check.to_string())]);
        self.scan();
    }

    /// Gives every difference between the folder and the index a number.
    fn scan(&mut self) -> Vec<Row> {
        let paths: BTreeSet<String> = self
            .files
            .keys()
            .chain(self.index.keys())
            .cloned()
            .collect();
        let mut rows = Vec::new();
        for path in paths {
            let now = self.files.get(&path).map(|text| hash(text));
            if self.index.get(&path).map(|(hash, _)| hash) == Some(&now) {
                continue;
            }
            let previous = self.checks.get(&self.head).cloned().unwrap_or_default();
            self.head += 1;
            self.checks.insert(
                self.head,
                check_value(&previous, &path, now.as_deref(), self.head),
            );
            self.index.insert(path.clone(), (now.clone(), self.head));
            rows.push(Row {
                path,
                hash: now,
                number: self.head,
            });
        }
        rows
    }

    fn rows_after(&self, number: u64) -> Vec<Row> {
        let mut rows: Vec<Row> = self
            .index
            .iter()
            .filter(|(_, (_, own))| *own > number)
            .map(|(path, (hash, number))| Row {
                path: path.clone(),
                hash: hash.clone(),
                number: *number,
            })
            .collect();
        rows.sort_by_key(|row| row.number);
        rows
    }

    fn number_of(&self, path: &str) -> u64 {
        self.index.get(path).map_or(0, |(_, number)| *number)
    }

    fn small_write(&mut self, write: &Write, at: DateTime<Utc>) {
        let before = self.files.get(&write.path);
        let after = apply(before.map(String::as_str), write, None).text;
        if before == Some(&after) {
            return;
        }
        self.log.push(AppliedRecord::SmallWrite(SmallWriteRecord {
            at,
            path: write.path.clone(),
            before: before.map(|text| hash(text)),
            after: hash(&after),
            write: write.clone(),
        }));
        self.files.insert(write.path.clone(), after);
    }

    fn already_here(&self, change: &PutChange) -> Option<PutDecision> {
        let current = self.files.get(&change.path).map(|text| hash(text));
        already_here(change, SENDER, current.as_deref(), &self.log, |path| {
            self.files.get(path).map(|text| hash(text))
        })
    }

    /// Decides and carries out a `put`. With `crash`, stops between writing
    /// the log and changing the file.
    fn put(
        &mut self,
        change: &PutChange,
        content: &str,
        is_text: bool,
        crash: bool,
        at: DateTime<Utc>,
    ) -> PutDecision {
        assert_eq!(hash(content), change.content_hash);
        let current = self.files.get(&change.path).map(|text| hash(text));
        let decision = decide_put(
            change,
            SENDER,
            is_text,
            current.as_deref(),
            &self.log,
            |path| self.files.get(path).map(|text| hash(text)),
        );
        if let Some(record) = decision.record(change, SENDER, at) {
            self.log.push(record);
        }
        let write = match &decision {
            PutDecision::Noop { .. } | PutDecision::NoFreeName => None,
            PutDecision::Apply | PutDecision::Create => {
                Some((change.path.clone(), content.to_string()))
            }
            PutDecision::UpdateSecondVersion { path } | PutDecision::NewSecondVersion { path } => {
                Some((path.clone(), content.to_string()))
            }
            PutDecision::Replay { writes } => {
                let replayed = replay(&change.path, content, writes, at);
                for record in replayed.records {
                    self.log.push(record);
                }
                Some((change.path.clone(), replayed.text))
            }
        };
        if !crash && let Some((path, text)) = write {
            self.files.insert(path, text);
        }
        decision
    }

    fn delete(&mut self, change: &DeleteChange, crash: bool, at: DateTime<Utc>) -> DeleteDecision {
        let current = self.files.get(&change.path).map(|text| hash(text));
        let decision = decide_delete(change, SENDER, current.as_deref(), &self.log);
        if let Some(record) = decision.record(change, SENDER, at) {
            self.log.push(record);
        }
        if decision == DeleteDecision::Remove && !crash {
            self.files.remove(&change.path);
        }
        decision
    }
}

enum ToOwner {
    /// The content is `None` when the file had moved on before it was read.
    Put(PutChange, Option<String>),
    Delete(DeleteChange),
}

enum ToComputer {
    Row(Row, String),
    CaughtUp,
    Result(String, ChangeResult),
    SendContent(String, String),
}

struct World {
    owner: Owner,
    backup: Option<Owner>,
    /// Every text the owner ever held, which is what it can send.
    contents: BTreeMap<String, String>,
    files: Files,
    unsaved: BTreeMap<String, String>,
    computer: EditingComputer,
    to_owner: VecDeque<ToOwner>,
    to_computer: VecDeque<ToComputer>,
    connected: bool,
    crash_next: bool,
    /// The next change is carried out and answered `busy`.
    busy_next: bool,
    /// The same, and the owner's record doesn't have it yet either.
    unrecorded_next: bool,
    now: DateTime<Utc>,
    stamps: u64,
    notices: Vec<EditorNotice>,
    puts: usize,
}

impl World {
    fn new(owner: Owner, files: Files, computer: EditingComputer) -> Self {
        let mut world = Self {
            owner,
            backup: None,
            contents: BTreeMap::new(),
            files,
            unsaved: BTreeMap::new(),
            computer,
            to_owner: VecDeque::new(),
            to_computer: VecDeque::new(),
            connected: false,
            crash_next: false,
            busy_next: false,
            unrecorded_next: false,
            now: start_time(),
            stamps: 0,
            notices: Vec::new(),
            puts: 0,
        };
        world.publish();
        world
    }

    fn local(&self, path: &str) -> LocalFile {
        LocalFile {
            hash: self.files.get(path).map(|text| hash(text)),
            unsaved: self.unsaved.contains_key(path),
            unreadable: false,
        }
    }

    fn locals(&self) -> BTreeMap<String, LocalFile> {
        self.files
            .keys()
            .chain(self.unsaved.keys())
            .map(|path| (path.clone(), self.local(path)))
            .collect()
    }

    /// Runs one event of the editing computer and carries out its actions.
    fn on_computer<T>(
        &mut self,
        event: impl FnOnce(&mut EditingComputer, &mut dyn FnMut() -> Stamp) -> T,
        actions: impl FnOnce(T) -> Vec<EditorAction>,
    ) {
        let stamps = &mut self.stamps;
        let now = self.now;
        let mut new_stamp = || {
            *stamps += 1;
            Stamp {
                id: format!("change-{stamps}"),
                made_at: now,
            }
        };
        let result = event(&mut self.computer, &mut new_stamp);
        for action in actions(result) {
            self.carry_out(action);
        }
    }

    fn may_replace(&self, path: &str) {
        let state = self.computer.paths().get(path).expect("a known path");
        let local = self.local(path);
        assert_eq!(local.hash.as_deref(), state.base(), "{path}: not its base");
        assert!(!local.unsaved, "{path}: unsaved text");
        assert!(state.sent().is_none(), "{path}: unanswered change");
        if local.hash.is_some() {
            assert!(!self.computer.is_reconciling(), "{path}: reconciling");
        }
    }

    fn carry_out(&mut self, action: EditorAction) {
        match action {
            EditorAction::ReplaceFile {
                path,
                expected,
                hash: wanted,
            } => {
                self.may_replace(&path);
                assert_eq!(self.local(&path).hash, expected);
                let text = self.contents.get(&wanted).expect("the owner had it");
                self.files.insert(path.clone(), text.clone());
                self.computer.taken(&path, Some(&wanted));
            }
            EditorAction::DeleteLocalFile { path, expected } => {
                self.may_replace(&path);
                assert_eq!(self.local(&path).hash, Some(expected));
                self.files.remove(&path);
                self.computer.taken(&path, None);
            }
            EditorAction::SendPut(change) => {
                assert!(self.connected);
                self.puts += 1;
                let content = self
                    .files
                    .get(&change.path)
                    .filter(|text| hash(text) == change.content_hash)
                    .cloned();
                self.to_owner.push_back(ToOwner::Put(change, content));
            }
            EditorAction::SendDelete(change) => {
                assert!(self.connected);
                self.to_owner.push_back(ToOwner::Delete(change));
            }
            EditorAction::Notify(notice) => self.notices.push(notice),
        }
    }

    /// The owner looks at its folder and sends what changed.
    fn publish(&mut self) {
        for text in self.owner.files.values() {
            self.contents.insert(hash(text), text.clone());
        }
        for row in self.owner.scan() {
            if self.connected {
                self.send_row(row);
            }
        }
    }

    fn send_row(&mut self, row: Row) {
        let check = self
            .owner
            .checks
            .get(&row.number)
            .cloned()
            .unwrap_or_default();
        self.to_computer.push_back(ToComputer::Row(row, check));
    }

    fn connect(&mut self) {
        if self.connected {
            return;
        }
        self.connected = true;
        let position = self.computer.position();
        let through = position.number;
        let continues = continues(through, &position.check, |number| {
            self.owner.checks.get(&number).cloned()
        });
        self.computer.connection_opened(continues);
        for row in self.owner.rows_after(if continues { through } else { 0 }) {
            self.send_row(row);
        }
        self.to_computer.push_back(ToComputer::CaughtUp);
    }

    fn disconnect(&mut self) {
        self.connected = false;
        self.to_owner.clear();
        self.to_computer.clear();
        self.computer.connection_dropped();
    }

    /// The computer's state goes through its saved form and back.
    fn restart_computer(&mut self) {
        self.disconnect();
        self.unsaved.clear();
        let saved = serde_json::to_string(&self.computer).expect("state saves");
        self.computer = serde_json::from_str(&saved).expect("state loads");
        self.compare_all();
    }

    fn compare_all(&mut self) {
        let locals = self.locals();
        self.on_computer(
            |computer, stamp| computer.compare_all(&locals, stamp),
            |actions| actions,
        );
    }

    fn local_changed(&mut self, path: &str) {
        let local = self.local(path);
        self.on_computer(
            |computer, stamp| computer.local_changed(path, &local, stamp),
            |actions| actions,
        );
    }

    fn deliver_to_owner(&mut self) -> bool {
        let Some(message) = self.to_owner.pop_front() else {
            return false;
        };
        let crash = std::mem::take(&mut self.crash_next);
        let (path, mut result) = match message {
            ToOwner::Put(change, content) => {
                let decision = match (self.owner.already_here(&change), content) {
                    (Some(decision), _) => decision,
                    (None, Some(content)) => {
                        self.owner.put(&change, &content, true, crash, self.now)
                    }
                    (None, None) => {
                        self.to_computer
                            .push_back(ToComputer::SendContent(change.path, change.id));
                        return true;
                    }
                };
                let current = self.owner.files.get(&change.path).map(|text| hash(text));
                let has_moved_on = matches!(decision, PutDecision::Noop { .. })
                    && decision.second_version().is_none()
                    && current.as_ref() != Some(&change.content_hash);
                let result = ChangeResult {
                    id: change.id,
                    outcome: decision.outcome(),
                    second_version: decision.second_version().map(str::to_string),
                    number: 0,
                    sentence: None,
                    row: has_moved_on.then(|| Row {
                        path: change.path.clone(),
                        hash: current,
                        number: self.owner.number_of(&change.path),
                    }),
                };
                (change.path, result)
            }
            ToOwner::Delete(change) => {
                let decision = self.owner.delete(&change, crash, self.now);
                let row = (decision == DeleteDecision::Keep).then(|| Row {
                    path: change.path.clone(),
                    hash: self.owner.files.get(&change.path).map(|text| hash(text)),
                    number: self.owner.number_of(&change.path),
                });
                let result = ChangeResult {
                    id: change.id,
                    outcome: decision.outcome(),
                    second_version: None,
                    number: 0,
                    sentence: None,
                    row,
                };
                (change.path, result)
            }
        };
        if crash {
            self.disconnect();
            self.publish();
            return true;
        }
        let is_unrecorded = std::mem::take(&mut self.unrecorded_next);
        if !is_unrecorded {
            self.publish();
        }
        result.number = self.owner.number_of(&path);
        if std::mem::take(&mut self.busy_next) || is_unrecorded {
            result.outcome = ChangeOutcome::Busy;
            result.second_version = None;
        }
        self.to_computer.push_back(ToComputer::Result(path, result));
        true
    }

    fn deliver_to_computer(&mut self) -> bool {
        let Some(message) = self.to_computer.pop_front() else {
            return false;
        };
        match message {
            ToComputer::Row(row, check) => {
                let local = self.local(&row.path);
                self.on_computer(
                    |computer, stamp| computer.row_arrived(row, check, &local, stamp),
                    |actions| actions,
                );
            }
            ToComputer::CaughtUp => {
                let locals = self.locals();
                self.on_computer(
                    |computer, stamp| computer.caught_up(&locals, stamp),
                    |actions| actions,
                );
            }
            ToComputer::Result(path, result) => {
                let local = self.local(&path);
                self.on_computer(
                    |computer, stamp| computer.result_arrived(&path, result, &local, stamp),
                    |actions| actions,
                );
            }
            ToComputer::SendContent(path, id) => {
                let local = self.local(&path);
                self.on_computer(
                    |computer, stamp| computer.content_gone(&path, &id, &local, stamp),
                    |actions| actions,
                );
            }
        }
        let locals = self.locals();
        self.on_computer(
            |computer, stamp| computer.finish_reconciling(&locals, stamp),
            Option::unwrap_or_default,
        );
        true
    }

    fn settle(&mut self) {
        for _ in 0..1000 {
            if self.deliver_to_owner() || self.deliver_to_computer() {
                continue;
            }
            self.compare_all();
            if self.to_owner.is_empty() && self.to_computer.is_empty() {
                return;
            }
        }
        panic!("the two computers never settle");
    }

    fn second_versions(&self) -> Vec<&String> {
        self.owner
            .files
            .keys()
            .filter(|path| is_second_version_path(path))
            .collect()
    }
}

// --- the owner's rules ---

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LogLine {
    SmallWrite {
        #[serde(default)]
        path: Option<String>,
        before: Option<String>,
        after: String,
        write: serde_json::Value,
    },
    ComputerChange {
        id: String,
        base: Option<String>,
        content: Option<String>,
        outcome: ChangeOutcome,
        #[serde(default)]
        second_version: Option<String>,
    },
}

#[derive(Deserialize)]
struct RuleChange {
    id: String,
    base: Option<String>,
    content: Option<String>,
    #[serde(default)]
    not_text: bool,
}

#[derive(Deserialize)]
struct RuleCase {
    name: String,
    rule: String,
    path: String,
    files: Files,
    #[serde(default)]
    log: Vec<LogLine>,
    change: RuleChange,
    decision: String,
    outcome: ChangeOutcome,
    #[serde(default)]
    second_version: Option<String>,
    after: Files,
}

impl RuleCase {
    fn owner(&self) -> Owner {
        let mut owner = Owner::new(self.files.clone(), "00");
        for line in &self.log {
            owner.log.push(match line {
                LogLine::SmallWrite {
                    path,
                    before,
                    after,
                    write,
                } => AppliedRecord::SmallWrite(SmallWriteRecord {
                    at: start_time(),
                    path: path.clone().unwrap_or_else(|| self.path.clone()),
                    before: before.as_deref().map(hash),
                    after: hash(after),
                    write: write_from(write),
                }),
                LogLine::ComputerChange {
                    id,
                    base,
                    content,
                    outcome,
                    second_version,
                } => AppliedRecord::ComputerChange(ComputerChangeRecord {
                    at: start_time(),
                    id: id.clone(),
                    path: self.path.clone(),
                    sender: SENDER.to_string(),
                    base_hash: base.as_deref().map(hash),
                    content_hash: content.as_deref().map(hash),
                    outcome: *outcome,
                    second_version: second_version.clone(),
                }),
            });
        }
        owner
    }

    /// Applies the change, and says the decision, the answer and the second
    /// version named in it.
    fn run(&self, owner: &mut Owner, crash: bool) -> (&'static str, ChangeOutcome, Option<String>) {
        let at = start_time();
        let Some(content) = &self.change.content else {
            let change = DeleteChange {
                id: self.change.id.clone(),
                path: self.path.clone(),
                base_hash: hash(self.change.base.as_deref().expect("a delete has a base")),
            };
            let decision = owner.delete(&change, crash, at);
            let name = match decision {
                DeleteDecision::Remove => "remove",
                DeleteDecision::Noop => "noop",
                DeleteDecision::Keep => "keep",
            };
            return (name, decision.outcome(), None);
        };
        let change = PutChange {
            id: self.change.id.clone(),
            path: self.path.clone(),
            base_hash: self.change.base.as_deref().map(hash),
            content_hash: hash(content),
            made_at: at,
        };
        let decision = owner.put(&change, content, !self.change.not_text, crash, at);
        let name = match &decision {
            PutDecision::Noop { .. } => "noop",
            PutDecision::Apply => "apply",
            PutDecision::UpdateSecondVersion { .. } => "update_second_version",
            PutDecision::Create => "create",
            PutDecision::Replay { .. } => "replay",
            PutDecision::NewSecondVersion { .. } => "new_second_version",
            PutDecision::NoFreeName => "no_free_name",
        };
        let second_version = decision.second_version().map(str::to_string);
        (name, decision.outcome(), second_version)
    }
}

#[test]
fn every_rule_of_the_owner() {
    let cases: Vec<RuleCase> = read_fixture("rules.json");
    let covered: BTreeSet<&str> = cases.iter().map(|case| case.rule.as_str()).collect();
    assert_eq!(
        covered,
        BTreeSet::from([
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "delete-applied",
            "delete-changed",
            "delete-missing",
        ])
    );
    for case in &cases {
        let name = &case.name;
        let expected = (
            case.decision.as_str(),
            case.outcome,
            case.second_version.clone(),
        );

        let mut owner = case.owner();
        assert_eq!(case.run(&mut owner, false), expected, "{name}");
        assert_eq!(owner.files, case.after, "{name}");

        let log = owner.log.clone();
        let (decision, outcome, second_version) = case.run(&mut owner, false);
        let nothing_done = if case.decision == "keep" {
            "keep"
        } else {
            "noop"
        };
        assert_eq!(decision, nothing_done, "{name}, twice");
        assert_eq!(second_version, case.second_version, "{name}, twice");
        if case.change.content.is_some() {
            assert_eq!(outcome, case.outcome, "{name}, twice: the same answer");
        } else {
            assert_eq!(outcome, ChangeOutcome::Noop, "{name}, twice");
        }
        assert_eq!(owner.files, case.after, "{name}, twice");
        assert_eq!(owner.log, log, "{name}: a noop is not recorded");

        let mut owner = case.owner();
        case.run(&mut owner, true);
        assert_eq!(owner.files, case.files, "{name}: crashed before the file");
        let (decision, outcome, second_version) = case.run(&mut owner, false);
        // Only a file that was in place all along leaves nothing to do.
        if case.files != case.after {
            assert_eq!(decision, case.decision, "{name}, after a crash");
        }
        assert_eq!(outcome, case.outcome, "{name}, after a crash");
        assert_eq!(second_version, case.second_version, "{name}, after a crash");
        assert_eq!(owner.files, case.after, "{name}, after a crash");
        case.run(&mut owner, false);
        assert_eq!(owner.files, case.after, "{name}, after a crash and twice");
    }
}

// --- sequences ---

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Step {
    ComputerWrites {
        path: String,
        text: String,
    },
    ComputerDeletes {
        path: String,
    },
    ComputerTypes {
        path: String,
        text: String,
    },
    ComputerSaves {
        path: String,
    },
    ComputerRestarts,
    OwnerWrites {
        path: String,
        text: String,
    },
    OwnerDeletes {
        path: String,
    },
    SmallWrite {
        write: serde_json::Value,
    },
    DeliverToOwner,
    DeliverToComputer,
    Settle,
    Disconnect,
    Connect,
    OwnerCrashesOnNextChange,
    OwnerIsBusyAfterNextChange,
    OwnerCannotRecordNextChange,
    Backup,
    Restore {
        with_index: bool,
    },
    RebuildIndex,
    Clock {
        at: DateTime<Utc>,
    },
    Expect {
        owner: Option<Files>,
        computer: Option<Files>,
        waiting: Option<Vec<String>>,
    },
}

#[derive(Deserialize)]
struct Sequence {
    name: String,
    owner: Files,
    /// The computer's folder at the start; the owner's when missing.
    computer: Option<Files>,
    /// The index the bases come from: what a former owner offered.
    offered: Option<Files>,
    steps: Vec<Step>,
    after_owner: Files,
    after_computer: Files,
    second_versions: usize,
    /// Whether the person was told of a second version. Missing: whether
    /// there is one at the end.
    notice: Option<bool>,
    puts: Option<usize>,
}

fn run_sequence(sequence: Sequence) {
    let name = sequence.name;
    let owner = Owner::new(sequence.owner.clone(), "first");
    let mut world = match (sequence.computer, sequence.offered) {
        (Some(files), None) => World::new(owner, files, EditingComputer::default()),
        (Some(files), Some(offered)) => {
            let index = offered
                .into_iter()
                .map(|(path, text)| (path, Some(hash(&text))));
            let position = Position {
                number: owner.head,
                check: owner.checks.get(&owner.head).cloned().unwrap_or_default(),
            };
            World::new(
                owner,
                files,
                EditingComputer::from_offered_index(index, position),
            )
        }
        (None, _) => {
            let mut world = World::new(owner, Files::new(), EditingComputer::default());
            world.connect();
            world.settle();
            assert_eq!(world.files, sequence.owner, "{name}: joined");
            world
        }
    };
    let puts_before = world.puts;

    for (number, step) in sequence.steps.into_iter().enumerate() {
        let place = format!("{name}, step {}", number + 1);
        match step {
            Step::ComputerWrites { path, text } => {
                world.files.insert(path.clone(), text);
                world.local_changed(&path);
            }
            Step::ComputerDeletes { path } => {
                world.files.remove(&path);
                world.local_changed(&path);
            }
            Step::ComputerTypes { path, text } => {
                world.unsaved.insert(path.clone(), text);
                world.local_changed(&path);
            }
            Step::ComputerSaves { path } => {
                let text = world.unsaved.remove(&path).expect("unsaved text");
                world.files.insert(path.clone(), text);
                world.local_changed(&path);
            }
            Step::ComputerRestarts => world.restart_computer(),
            Step::OwnerWrites { path, text } => {
                world.owner.files.insert(path, text);
                world.publish();
            }
            Step::OwnerDeletes { path } => {
                world.owner.files.remove(&path);
                world.publish();
            }
            Step::SmallWrite { write } => {
                world.owner.small_write(&write_from(&write), world.now);
                world.publish();
            }
            Step::DeliverToOwner => assert!(world.deliver_to_owner(), "{place}: nothing sent"),
            Step::DeliverToComputer => {
                assert!(world.deliver_to_computer(), "{place}: nothing sent")
            }
            Step::Settle => world.settle(),
            Step::Disconnect => world.disconnect(),
            Step::Connect => world.connect(),
            Step::OwnerCrashesOnNextChange => world.crash_next = true,
            Step::OwnerIsBusyAfterNextChange => world.busy_next = true,
            Step::OwnerCannotRecordNextChange => world.unrecorded_next = true,
            Step::Backup => world.backup = Some(world.owner.clone()),
            Step::Restore { with_index } => {
                world.disconnect();
                world.owner = world.backup.clone().expect("a backup");
                if !with_index {
                    world.owner.rebuild_index("rebuilt");
                }
            }
            Step::RebuildIndex => {
                world.disconnect();
                world.owner.rebuild_index("rebuilt");
            }
            Step::Clock { at } => world.now = at,
            Step::Expect {
                owner,
                computer,
                waiting,
            } => {
                if let Some(owner) = owner {
                    assert_eq!(world.owner.files, owner, "{place}: the owner's files");
                }
                if let Some(computer) = computer {
                    assert_eq!(world.files, computer, "{place}: the computer's files");
                }
                if let Some(waiting) = waiting {
                    let changed: Vec<String> = world
                        .computer
                        .paths()
                        .iter()
                        .filter(|(path, state)| state.is_changed_here(&world.local(path)))
                        .map(|(path, _)| path.clone())
                        .collect();
                    assert_eq!(changed, waiting, "{place}: changed here");
                }
            }
        }
    }

    assert_eq!(
        world.owner.files, sequence.after_owner,
        "{name}: the owner's files"
    );
    assert_eq!(
        world.files, sequence.after_computer,
        "{name}: the computer's files"
    );
    assert_eq!(
        world.second_versions().len(),
        sequence.second_versions,
        "{name}: second versions"
    );
    if let Some(puts) = sequence.puts {
        assert_eq!(world.puts - puts_before, puts, "{name}: puts sent");
    }
    let told = world
        .notices
        .iter()
        .any(|notice| matches!(notice, EditorNotice::KeptBoth { .. }));
    let expected = sequence.notice.unwrap_or(sequence.second_versions > 0);
    assert_eq!(told, expected, "{name}: the notice");
}

#[test]
fn sequences_of_two_computers_and_a_phone() {
    for sequence in read_fixture::<Vec<Sequence>>("sequences.json") {
        run_sequence(sequence);
    }
}

#[test]
fn reconciling_with_an_owner_whose_record_does_not_continue() {
    for sequence in read_fixture::<Vec<Sequence>>("reconciling.json") {
        run_sequence(sequence);
    }
}

// --- names, check values, the log ---

#[derive(Deserialize)]
struct Names {
    names: Vec<NameCase>,
    second_versions: Vec<String>,
    ordinary: Vec<String>,
}

#[derive(Deserialize)]
struct NameCase {
    path: String,
    device: String,
    made_at: DateTime<Utc>,
    expected: Vec<String>,
}

#[test]
fn second_version_names_and_how_to_recognise_them() {
    let fixture: Names = read_fixture("names.json");
    for case in fixture.names {
        let names: Vec<String> = second_version_names(&case.path, &case.device, case.made_at)
            .take(case.expected.len())
            .collect();
        assert_eq!(names, case.expected);
        for name in names {
            assert!(is_second_version_path(&name), "{name}");
        }
    }
    for path in fixture.second_versions {
        assert!(is_second_version_path(&path), "{path}");
    }
    for path in fixture.ordinary {
        assert!(!is_second_version_path(&path), "{path}");
    }
}

#[test]
fn a_long_name_is_cut_to_what_file_systems_accept() {
    let path = format!("notes/{}.md", "é".repeat(126));
    let name = second_version_names(&path, SENDER, start_time())
        .nth(1)
        .expect("a name");
    let file_name = name.strip_prefix("notes/").expect("the same folder");
    assert!(file_name.len() <= 255, "{}", file_name.len());
    assert!(file_name.starts_with("éé"));
    assert!(is_second_version_path(&name));

    let long_extensions = [
        format!("a.{}", "x".repeat(240)),
        format!("1. {}", "日".repeat(80)),
        format!("{}.{}", "a".repeat(222), "x".repeat(32)),
    ];
    for path in long_extensions {
        assert!(path.len() <= 255);
        for device in [SENDER, "é".repeat(40).as_str()] {
            let names: Vec<String> = second_version_names(&path, device, start_time()).collect();
            assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
            for name in names {
                assert!(name.len() <= 255, "{name}");
                assert!(is_second_version_path(&name), "{name}");
            }
        }
    }
}

#[test]
fn a_put_without_a_free_name_is_refused() {
    let change = a_put("1", "base", "mine");
    let mut asked = 0;
    let decision = decide_put(
        &change,
        SENDER,
        true,
        Some(&hash("theirs")),
        &AppliedLog::default(),
        |_| {
            asked += 1;
            Some("unknown".to_string())
        },
    );
    assert_eq!(decision, PutDecision::NoFreeName);
    assert_eq!(decision.outcome(), ChangeOutcome::Refused);
    assert_eq!(decision.record(&change, SENDER, start_time()), None);
    assert_eq!(asked, 1000);
}

#[derive(Deserialize)]
struct Checks {
    first: String,
    changes: Vec<CheckedChange>,
    continues: Vec<ContinuesCase>,
}

#[derive(Deserialize)]
struct CheckedChange {
    number: u64,
    path: String,
    hash: Option<String>,
    check: String,
}

#[derive(Deserialize)]
struct ContinuesCase {
    name: String,
    have_through: u64,
    check: String,
    continues: bool,
}

#[test]
fn check_values_and_whether_a_record_continues() {
    let fixture: Checks = read_fixture("check_values.json");
    let mut held = BTreeMap::from([(0, fixture.first.clone())]);
    let mut previous = fixture.first;
    for change in fixture.changes {
        let check = check_value(
            &previous,
            &change.path,
            change.hash.as_deref(),
            change.number,
        );
        assert_eq!(check, change.check, "change {}", change.number);
        held.insert(change.number, check.clone());
        previous = check;
    }
    for case in fixture.continues {
        assert_eq!(
            continues(case.have_through, &case.check, |number| held
                .get(&number)
                .cloned()),
            case.continues,
            "{}",
            case.name
        );
    }
}

fn append(path: &str, line: &str) -> Write {
    Write::new(
        format!("phone-{line}"),
        path,
        Operation::Append {
            heading: None,
            lines: vec![line.to_string()],
            placement: Placement::End,
            blank_line_before: false,
            create_from_template: false,
            after: None,
        },
    )
}

fn small(before: Option<&str>, after: &str, line: &str) -> AppliedRecord {
    AppliedRecord::SmallWrite(SmallWriteRecord {
        at: start_time(),
        path: "note.md".to_string(),
        before: before.map(str::to_string),
        after: after.to_string(),
        write: append("note.md", line),
    })
}

fn chain_lines(log: &AppliedLog, from: Option<&str>, to: &str) -> Option<Vec<String>> {
    log.chain("note.md", from, to).map(|writes| {
        writes
            .iter()
            .map(|write| write.client_id.replace("phone-", ""))
            .collect()
    })
}

#[test]
fn chains_survive_dangling_lines_and_cycles() {
    let log = AppliedLog::new(vec![
        small(None, "a", "1"),
        small(Some("a"), "never-written", "2"),
        small(Some("a"), "b", "3"),
        small(Some("b"), "a", "4"),
        small(Some("b"), "b", "5"),
        small(Some("b"), "c", "6"),
    ]);
    let lines = |lines: &[&str]| Some(lines.iter().map(|line| line.to_string()).collect());
    assert_eq!(chain_lines(&log, None, "c"), lines(&["1", "3", "6"]));
    assert_eq!(chain_lines(&log, Some("a"), "c"), lines(&["3", "6"]));
    assert_eq!(chain_lines(&log, Some("a"), "a"), lines(&[]));
    assert_eq!(chain_lines(&log, Some("c"), "a"), None);
    assert_eq!(chain_lines(&log, Some("a"), "unknown"), None);
    assert_eq!(chain_lines(&log, None, "unknown"), None);
    assert_eq!(log.chain("other.md", Some("a"), "b"), None);
}

#[test]
fn a_file_level_write_breaks_a_chain() {
    let log = AppliedLog::new(vec![AppliedRecord::SmallWrite(SmallWriteRecord {
        at: start_time(),
        path: "note.md".to_string(),
        before: Some("a".to_string()),
        after: "b".to_string(),
        write: Write::new(
            "move",
            "note.md",
            Operation::MoveFile {
                to: "other.md".to_string(),
            },
        ),
    })]);
    assert_eq!(log.chain("note.md", Some("a"), "b"), None);
}

#[test]
fn the_log_reads_back_what_it_writes_and_drops_old_lines() {
    let old = small(None, "a", "old");
    let recent = AppliedRecord::ComputerChange(ComputerChangeRecord {
        at: start_time() + Duration::days(30),
        id: "change-1".to_string(),
        path: "note.md".to_string(),
        sender: SENDER.to_string(),
        base_hash: Some("a".to_string()),
        content_hash: Some("b".to_string()),
        outcome: ChangeOutcome::KeptBoth,
        second_version: Some("note 2.md".to_string()),
    });
    let lines: Vec<String> = [&old, &recent]
        .iter()
        .map(|record| record.to_line().expect("a line"))
        .collect();
    let text = format!(
        "{}\n{}\n{{\"type\":\"from_a_newer_thock\"}}\n{{\"type\":\"small_wr",
        lines[0], lines[1]
    );
    assert!(lines.iter().all(|line| !line.contains('\n')));
    assert!(lines[1].starts_with(r#"{"type":"computer_change","at":"2027-01-29T14:05:00Z""#));
    let (mut log, unreadable) = AppliedLog::parse(&text);
    assert_eq!(log.records(), [old, recent.clone()]);
    assert_eq!(unreadable, 2);
    log.drop_older_than(start_time() + Duration::seconds(1));
    assert_eq!(log.records(), [recent]);
    assert_eq!(log.second_version_paths("note.md"), ["note 2.md"]);
}

// --- the editing computer, event by event ---

fn stamp() -> Stamp {
    Stamp {
        id: "change".to_string(),
        made_at: start_time(),
    }
}

fn on_disk(hash: &str) -> LocalFile {
    LocalFile {
        hash: Some(hash.to_string()),
        ..LocalFile::default()
    }
}

fn row(hash: &str, number: u64) -> Row {
    Row {
        path: "note.md".to_string(),
        hash: Some(hash.to_string()),
        number,
    }
}

fn answer(outcome: ChangeOutcome, number: u64) -> ChangeResult {
    ChangeResult {
        id: "change".to_string(),
        outcome,
        second_version: None,
        number,
        sentence: (outcome == ChangeOutcome::Refused).then(|| "No room.".to_string()),
        row: None,
    }
}

fn files(hash: &str) -> BTreeMap<String, LocalFile> {
    BTreeMap::from([("note.md".to_string(), on_disk(hash))])
}

/// What a handover left: `note.md` with `base`, and nothing seen since.
fn offered(base: &str) -> EditingComputer {
    EditingComputer::from_offered_index(
        [("note.md".to_string(), Some(base.to_string()))],
        Position::default(),
    )
}

/// A connected computer holding `note.md` as the owner has it.
fn in_step(base: &str) -> EditingComputer {
    let mut computer = offered(base);
    computer.connection_opened(true);
    assert!(computer.caught_up(&files(base), stamp).is_empty());
    computer
}

#[test]
fn a_refused_change_waits_until_the_file_changes() {
    let mut computer = in_step("a");
    computer.local_changed("note.md", &on_disk("b"), stamp);
    let refused = answer(ChangeOutcome::Refused, 0);
    assert_eq!(
        computer.result_arrived("note.md", refused, &on_disk("b"), stamp),
        [EditorAction::Notify(EditorNotice::CouldNotBeSent {
            path: "note.md".to_string(),
            sentence: "No room.".to_string(),
        })]
    );
    let state = &computer.paths()["note.md"];
    assert_eq!(state.base(), Some("a"));
    assert!(state.refused().is_some());
    assert!(
        computer
            .local_changed("note.md", &on_disk("b"), stamp)
            .is_empty()
    );
    assert!(
        computer
            .row_arrived(row("c", 9), String::new(), &on_disk("b"), stamp)
            .is_empty()
    );
    let actions = computer.local_changed("note.md", &on_disk("d"), stamp);
    assert!(matches!(actions.as_slice(), [EditorAction::SendPut(put)]
        if put.base_hash.as_deref() == Some("a") && put.content_hash == "d"));
    assert!(computer.paths()["note.md"].refused().is_none());
}

/// The owner would refuse it, and the file would stay different for good.
#[test]
fn a_file_only_the_owner_writes_is_never_sent() {
    let path = ".thock/state/bridge/clients.toml";
    let on_disk = |hash: Option<&str>| LocalFile {
        hash: hash.map(str::to_string),
        ..LocalFile::default()
    };
    let put_back = |expected: Option<&str>, hash: &str| {
        vec![EditorAction::ReplaceFile {
            path: path.to_string(),
            expected: expected.map(str::to_string),
            hash: hash.to_string(),
        }]
    };
    let mut computer = EditingComputer::from_offered_index(
        [(path.to_string(), Some("old".into()))],
        Position {
            number: 1,
            check: "check".to_string(),
        },
    );
    computer.connection_opened(true);
    let unchanged = BTreeMap::from([(path.to_string(), on_disk(Some("old")))]);
    assert!(computer.caught_up(&unchanged, stamp).is_empty());

    // Changed or deleted here: the owner's file comes back.
    for here in [Some("planted"), None] {
        let actions = computer.local_changed(path, &on_disk(here), stamp);
        assert_eq!(actions, put_back(here, "old"));
        // Asked again before that is done.
        let actions = computer.local_changed(path, &on_disk(here), stamp);
        assert_eq!(actions, put_back(here, "old"));
        computer.taken(path, Some("old"));
        let actions = computer.local_changed(path, &on_disk(Some("old")), stamp);
        assert!(actions.is_empty());
    }

    // An owner restored from a backup has an older one, which is as good.
    computer.connection_dropped();
    computer.connection_opened(false);
    let older = Row {
        path: path.to_string(),
        hash: Some("older".to_string()),
        number: 1,
    };
    let local = on_disk(Some("old"));
    computer.row_arrived(older, "other".to_string(), &local, stamp);
    assert!(computer.caught_up(&unchanged, stamp).is_empty());
    let actions = computer.finish_reconciling(&unchanged, stamp);
    assert_eq!(actions, Some(put_back(Some("old"), "older")));
    computer.taken(path, Some("older"));
    let state = &computer.paths()[path];
    assert_eq!((state.base(), state.aside()), (Some("older"), None));

    // Nothing is concluded before the owner's rows are here.
    computer.connection_dropped();
    let planted = on_disk(Some("planted"));
    assert!(computer.local_changed(path, &planted, stamp).is_empty());
    assert_eq!(computer.paths()[path].aside(), None);
}

#[test]
fn a_busy_owner_is_asked_again_on_the_next_round() {
    let mut computer = in_step("a");
    computer.local_changed("note.md", &on_disk("b"), stamp);
    let busy = answer(ChangeOutcome::Busy, 0);
    assert!(
        computer
            .result_arrived("note.md", busy, &on_disk("b"), stamp)
            .is_empty()
    );
    assert_eq!(computer.paths()["note.md"].base(), Some("a"));
    let actions = computer.local_changed("note.md", &on_disk("b"), stamp);
    assert!(matches!(actions.as_slice(), [EditorAction::SendPut(_)]));
}

#[test]
fn what_a_busy_owner_is_asked_again_is_the_same_change() {
    let ids = std::cell::Cell::new(0);
    let new_stamp = || {
        ids.set(ids.get() + 1);
        Stamp {
            id: ids.get().to_string(),
            ..stamp()
        }
    };
    let busy = |id: &str| ChangeResult {
        id: id.to_string(),
        ..answer(ChangeOutcome::Busy, 0)
    };
    let mut computer = in_step("a");
    let first = computer.local_changed("note.md", &on_disk("b"), new_stamp);
    let id = |actions: &[EditorAction]| match actions {
        [EditorAction::SendPut(change)] => change.id.clone(),
        actions => panic!("{actions:?}"),
    };
    let first_id = id(&first);
    computer.result_arrived("note.md", busy(&first_id), &on_disk("b"), new_stamp);
    let saved = serde_json::to_string(&computer).expect("state saves");
    let mut computer: EditingComputer = serde_json::from_str(&saved).expect("state loads");
    computer.connection_opened(true);
    assert_eq!(computer.caught_up(&files("b"), new_stamp), first);

    // Another text is another change.
    computer.result_arrived("note.md", busy(&first_id), &on_disk("b"), new_stamp);
    let other = computer.local_changed("note.md", &on_disk("c"), new_stamp);
    assert_ne!(id(&other), first_id);
    // And so is the first text typed again after another.
    computer.result_arrived("note.md", busy(&id(&other)), &on_disk("c"), new_stamp);
    let undone = computer.local_changed("note.md", &on_disk("a"), new_stamp);
    assert_eq!(undone, []);
    let again = computer.local_changed("note.md", &on_disk("c"), new_stamp);
    assert_ne!(id(&again), id(&other));
}

/// The owner had carried it out, which its row says later. After that the same
/// edit is a new one.
#[test]
fn a_change_an_owner_was_busy_for_is_over_once_its_row_is_here() {
    let ids = std::cell::Cell::new(0);
    let new_stamp = || {
        ids.set(ids.get() + 1);
        Stamp {
            id: ids.get().to_string(),
            ..stamp()
        }
    };
    let mut computer = in_step("a");
    let first = computer.local_changed("note.md", &on_disk("b"), new_stamp);
    let [EditorAction::SendPut(first)] = first.as_slice() else {
        panic!("{first:?}");
    };
    let busy = ChangeResult {
        id: first.id.clone(),
        ..answer(ChangeOutcome::Busy, 0)
    };
    computer.result_arrived("note.md", busy, &on_disk("b"), new_stamp);
    let check = |number: u64| number.to_string();
    computer.row_arrived(row("b", 8), check(8), &on_disk("b"), new_stamp);
    // The phone takes it back.
    let taking = computer.row_arrived(row("a", 9), check(9), &on_disk("b"), new_stamp);
    assert!(matches!(
        taking.as_slice(),
        [EditorAction::ReplaceFile { .. }]
    ));
    computer.taken("note.md", Some("a"));
    // Nobody looked at the file between the two, so only the base moved.
    let second = computer.local_changed("note.md", &on_disk("b"), new_stamp);
    let [EditorAction::SendPut(second)] = second.as_slice() else {
        panic!("{second:?}");
    };
    assert_ne!(second.id, first.id);
}

#[test]
fn a_dropped_connection_sends_the_same_change_again() {
    let mut computer = in_step("a");
    let sent = computer.local_changed("note.md", &on_disk("b"), stamp);
    computer.connection_dropped();
    let saved = serde_json::to_string(&computer).expect("state saves");
    let mut computer: EditingComputer = serde_json::from_str(&saved).expect("state loads");
    assert!(
        computer
            .local_changed("note.md", &on_disk("c"), stamp)
            .is_empty()
    );
    computer.connection_opened(true);
    assert_eq!(computer.caught_up(&files("c"), stamp), sent);
}

#[test]
fn a_row_overtaken_by_a_result_is_not_taken() {
    let mut computer = in_step("a");
    computer.local_changed("note.md", &on_disk("c"), stamp);
    computer.row_arrived(row("b", 1), String::new(), &on_disk("c"), stamp);
    let applied = answer(ChangeOutcome::Applied, 2);
    assert!(
        computer
            .result_arrived("note.md", applied, &on_disk("c"), stamp)
            .is_empty()
    );
    assert!(
        computer
            .row_arrived(row("b", 1), String::new(), &on_disk("c"), stamp)
            .is_empty()
    );
    assert_eq!(computer.paths()["note.md"].aside(), None);
}

#[test]
fn a_position_moves_only_when_every_row_has_arrived() {
    let at = |number: u64| Position {
        number,
        check: format!("check {number}"),
    };
    let mut computer = offered("a");
    computer.connection_opened(true);
    assert!(
        computer
            .row_arrived(row("b", 5), at(5).check, &on_disk("a"), stamp)
            .is_empty(),
        "a file newer than the position would go unnoticed"
    );
    assert_eq!(computer.position(), Position::default());
    let actions = computer.caught_up(&files("a"), stamp);
    assert!(matches!(
        actions.as_slice(),
        [EditorAction::ReplaceFile { .. }]
    ));
    computer.taken("note.md", Some("b"));
    assert_eq!(computer.position(), at(5));
    computer.row_arrived(row("c", 6), at(6).check, &on_disk("b"), stamp);
    assert_eq!(computer.position(), at(6));
    computer.taken("note.md", Some("c"));

    computer.connection_dropped();
    computer.connection_opened(true);
    computer.row_arrived(row("d", 8), at(8).check, &on_disk("c"), stamp);
    computer.connection_dropped();
    assert_eq!(computer.position(), at(6));
    assert!(computer.compare_all(&files("c"), stamp).is_empty());
    computer.connection_opened(true);
    assert_eq!(computer.paths()["note.md"].aside(), None);
    computer.connection_opened(false);
    assert_eq!(computer.position(), Position::default());
}

#[test]
fn a_file_replaced_just_before_a_crash_is_recognised() {
    let mut computer = in_step("a");
    let actions = computer.row_arrived(row("b", 1), String::new(), &on_disk("a"), stamp);
    assert!(matches!(
        actions.as_slice(),
        [EditorAction::ReplaceFile { .. }]
    ));
    assert_eq!(computer.paths()["note.md"].base(), Some("a"));
    assert!(
        computer
            .local_changed("note.md", &on_disk("b"), stamp)
            .is_empty()
    );
    assert_eq!(computer.paths()["note.md"].base(), Some("b"));
}

#[test]
fn nothing_is_decided_about_a_file_that_cannot_be_read() {
    let unreadable = LocalFile {
        unreadable: true,
        ..LocalFile::default()
    };
    let unreadable_files = BTreeMap::from([("note.md".to_string(), unreadable.clone())]);
    let mut computer = in_step("a");
    assert!(
        computer
            .local_changed("note.md", &unreadable, stamp)
            .is_empty(),
        "it would be deleted on the owner"
    );
    assert!(computer.compare_all(&unreadable_files, stamp).is_empty());
    assert!(
        computer
            .row_arrived(row("b", 1), String::new(), &unreadable, stamp)
            .is_empty()
    );
    let actions = computer.local_changed("note.md", &on_disk("a"), stamp);
    assert!(matches!(
        actions.as_slice(),
        [EditorAction::ReplaceFile { .. }]
    ));
}

#[test]
fn reconciling_does_not_wait_for_a_file_that_cannot_be_read() {
    let mut computer = offered("new");
    computer.connection_opened(false);
    computer.row_arrived(row("old", 1), String::new(), &on_disk("new"), stamp);
    let unreadable = LocalFile {
        unreadable: true,
        ..LocalFile::default()
    };
    let files = BTreeMap::from([("note.md".to_string(), unreadable)]);
    assert!(computer.caught_up(&files, stamp).is_empty());
    assert_eq!(computer.finish_reconciling(&files, stamp), Some(Vec::new()));
    // It can be read again, and may still be newer than the owner's.
    let actions = computer.local_changed("note.md", &on_disk("new"), stamp);
    assert!(matches!(actions.as_slice(), [EditorAction::SendPut(_)]));
}

#[test]
fn a_row_for_a_path_that_never_travels_only_moves_the_position() {
    let mut computer = in_step("a");
    for (number, path) in [".thock/sync/state.json", "../out.md", ".git/config"]
        .into_iter()
        .enumerate()
    {
        let row = Row {
            path: path.to_string(),
            hash: Some("b".to_string()),
            number: number as u64 + 1,
        };
        let actions = computer.row_arrived(row, "check".into(), &LocalFile::default(), stamp);
        assert!(actions.is_empty(), "{path}");
        assert!(!computer.paths().contains_key(path));
        assert_eq!(computer.position().number, number as u64 + 1);
    }
}

#[test]
fn a_change_refused_while_reconciling_keeps_its_file_protected() {
    let mut computer = offered("new");
    computer.connection_opened(false);
    computer.row_arrived(row("old", 1), String::new(), &on_disk("new"), stamp);
    assert!(
        computer.finish_reconciling(&files("new"), stamp).is_none(),
        "rows are still arriving"
    );
    let actions = computer.caught_up(&files("new"), stamp);
    assert!(matches!(actions.as_slice(), [EditorAction::SendPut(put)]
        if put.base_hash.as_deref() == Some("new") && put.content_hash == "new"));
    assert_eq!(computer.reconciling_waits_for(), ["note.md"]);
    let refused = answer(ChangeOutcome::Refused, 0);
    computer.result_arrived("note.md", refused, &on_disk("new"), stamp);
    assert_eq!(
        computer.finish_reconciling(&files("new"), stamp),
        Some(Vec::new())
    );

    // Edited, refused again, and put back: the owner still never had it.
    computer.local_changed("note.md", &on_disk("newer"), stamp);
    let refused = answer(ChangeOutcome::Refused, 0);
    computer.result_arrived("note.md", refused, &on_disk("newer"), stamp);
    let actions = computer.local_changed("note.md", &on_disk("new"), stamp);
    assert!(matches!(actions.as_slice(), [EditorAction::SendPut(_)]));
    let kept = answer(ChangeOutcome::KeptBoth, 0);
    let actions = computer.result_arrived("note.md", kept, &on_disk("new"), stamp);
    assert!(matches!(
        actions.as_slice(),
        [EditorAction::Notify(_), EditorAction::ReplaceFile { hash, .. }] if hash == "old"
    ));
}

// --- generated orders ---

/// A small fixed generator, so a failure names the seed that repeats it.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % limit
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

/// Any event in any order, messages that make no sense included: whatever
/// arrives, a file is replaced only where nothing can be lost.
#[test]
fn no_order_of_events_replaces_a_file_that_differs_from_its_base() {
    let hashes = [None, Some("a"), Some("b"), Some("c")];
    let outcomes = [
        ChangeOutcome::Applied,
        ChangeOutcome::Noop,
        ChangeOutcome::Created,
        ChangeOutcome::KeptBoth,
        ChangeOutcome::Refused,
        ChangeOutcome::Busy,
    ];
    let mut replaced = 0;
    let mut deleted = 0;
    for seed in 1..=1000 {
        let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let mut computer = EditingComputer::default();
        let mut local = LocalFile::default();
        let mut id = 0;
        for _ in 0..80 {
            let mut new_stamp = || {
                id += 1;
                Stamp {
                    id: id.to_string(),
                    made_at: start_time(),
                }
            };
            let pick = |random: &mut Random| {
                hashes[random.below(hashes.len() as u64) as usize].map(str::to_string)
            };
            let files = BTreeMap::from([("note.md".to_string(), local.clone())]);
            let actions = match random.below(10) {
                0 => {
                    computer.connection_opened(random.chance(2));
                    Vec::new()
                }
                1 => {
                    computer.connection_dropped();
                    Vec::new()
                }
                2 => computer.caught_up(&files, &mut new_stamp),
                3 | 4 => {
                    let row = Row {
                        path: "note.md".to_string(),
                        hash: pick(&mut random),
                        number: random.below(20),
                    };
                    computer.row_arrived(row, String::new(), &local, &mut new_stamp)
                }
                5 | 6 => {
                    local = LocalFile {
                        hash: pick(&mut random),
                        unsaved: random.chance(4),
                        unreadable: false,
                    };
                    computer.local_changed("note.md", &local, &mut new_stamp)
                }
                7 | 8 => {
                    let sent = computer
                        .paths()
                        .get("note.md")
                        .and_then(|state| state.sent());
                    let result = ChangeResult {
                        id: sent
                            .map(|sent| sent.id.clone())
                            .filter(|_| !random.chance(5))
                            .unwrap_or_else(|| "unknown".to_string()),
                        outcome: outcomes[random.below(6) as usize],
                        second_version: None,
                        number: random.below(20),
                        sentence: None,
                        row: random.chance(4).then(|| Row {
                            path: "note.md".to_string(),
                            hash: pick(&mut random),
                            number: random.below(20),
                        }),
                    };
                    computer.result_arrived("note.md", result, &local, &mut new_stamp)
                }
                _ => computer
                    .finish_reconciling(&files, &mut new_stamp)
                    .unwrap_or_default(),
            };
            for action in actions {
                let (expected, hash) = match action {
                    EditorAction::ReplaceFile { expected, hash, .. } => {
                        replaced += 1;
                        (expected, Some(hash))
                    }
                    EditorAction::DeleteLocalFile { expected, .. } => {
                        deleted += 1;
                        (Some(expected), None)
                    }
                    _ => continue,
                };
                let state = &computer.paths()["note.md"];
                assert_eq!(expected, local.hash, "seed {seed}");
                assert_eq!(state.base(), local.hash.as_deref(), "seed {seed}");
                assert!(!local.unsaved, "seed {seed}");
                assert!(state.sent().is_none(), "seed {seed}");
                assert!(
                    local.hash.is_none() || !computer.is_reconciling(),
                    "seed {seed}"
                );
                // Sometimes the I/O layer finds the file busy and does not.
                if !random.chance(4) {
                    computer.taken("note.md", hash.as_deref());
                    local.hash = hash;
                }
            }
        }
    }
    assert!(replaced > 500 && deleted > 50, "{replaced} {deleted}");
}

/// Two computers and a phone doing anything in any order, with crashes, lost
/// messages, restarts and restored backups. Every edit adds a line of its
/// own, so afterwards each line must still be somewhere on the owner, and
/// both folders must be the same.
#[test]
fn no_order_of_edits_and_failures_loses_a_line() {
    let mut restored = 0;
    let mut most_second_versions = 0;
    for seed in 1..=1000 {
        let mut random = Random(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let first = Files::from([
            ("a.md".to_string(), "first\n".to_string()),
            ("b.md".to_string(), "second\n".to_string()),
        ]);
        let mut world = World::new(
            Owner::new(first, "first"),
            Files::new(),
            EditingComputer::default(),
        );
        world.connect();
        world.settle();
        let mut lines: BTreeSet<String> = BTreeSet::new();
        let restores = random.chance(3);

        for number in 0..60 {
            let line = format!("line {number}");
            let paths = ["a.md", "b.md", "new.md"];
            let mut path = paths[random.below(3) as usize].to_string();
            // Second versions are ordinary notes, edited like any other.
            let beside = world.second_versions();
            if !beside.is_empty() && random.chance(4) {
                path = beside[random.below(beside.len() as u64) as usize].clone();
            }
            match random.below(16) {
                0..=3 => {
                    if let Some(unsaved) = world.unsaved.remove(&path) {
                        world.files.insert(path.clone(), unsaved);
                    }
                    let text = world.files.entry(path.clone()).or_default();
                    text.push_str(&format!("{line}\n"));
                    lines.insert(line);
                    world.local_changed(&path);
                }
                4 => {
                    let mut text = world.files.get(&path).cloned().unwrap_or_default();
                    text.push_str(&format!("{line}\n"));
                    world.unsaved.insert(path.clone(), text);
                    world.local_changed(&path);
                }
                5 => {
                    let text = world.owner.files.entry(path).or_default();
                    text.push_str(&format!("{line}\n"));
                    lines.insert(line);
                    world.publish();
                }
                6 | 7 => {
                    world.owner.small_write(&append(&path, &line), world.now);
                    lines.insert(line);
                    world.publish();
                }
                8 | 9 => {
                    world.deliver_to_owner();
                }
                10 | 11 => {
                    world.deliver_to_computer();
                }
                12 => {
                    world.disconnect();
                    world.now += Duration::minutes(1);
                }
                13 => world.connect(),
                14 => match random.below(3) {
                    0 => world.crash_next = true,
                    1 => world.restart_computer(),
                    _ => world.compare_all(),
                },
                _ if restores && random.chance(3) => {
                    let Some(backup) = world.backup.take() else {
                        world.backup = Some(world.owner.clone());
                        continue;
                    };
                    restored += 1;
                    world.disconnect();
                    world.owner = backup;
                    if random.chance(2) {
                        world.owner.rebuild_index(&format!("rebuilt {number}"));
                    }
                    // What only the lost owner had is gone, and nothing can
                    // bring it back; what either still has must survive.
                    let held: BTreeSet<&str> = world
                        .files
                        .values()
                        .chain(world.owner.files.values())
                        .flat_map(|text| text.lines())
                        .collect();
                    lines.retain(|line| held.contains(line.as_str()));
                }
                _ => world.settle(),
            }
        }

        for (path, text) in std::mem::take(&mut world.unsaved) {
            lines.extend(
                text.lines()
                    .filter(|line| line.starts_with("line"))
                    .map(str::to_string),
            );
            world.files.insert(path, text);
        }
        world.crash_next = false;
        world.connect();
        world.settle();
        world.connect();
        world.settle();
        assert!(!world.computer.is_reconciling(), "seed {seed}");
        assert_eq!(world.files, world.owner.files, "seed {seed}");
        let held: BTreeSet<&str> = world
            .owner
            .files
            .values()
            .flat_map(|text| text.lines())
            .collect();
        for line in &lines {
            assert!(held.contains(line.as_str()), "seed {seed}: {line} is gone");
        }
        most_second_versions = most_second_versions.max(world.second_versions().len());
    }
    assert!(restored > 50, "{restored}");
    assert!(most_second_versions > 2, "{most_second_versions}");
}

/// The same with deletes and with text taken out again, where a line may
/// rightly go: both folders must still end up the same.
#[test]
fn both_folders_end_up_the_same_after_deletes_and_undone_edits() {
    for seed in 1..=1000 {
        let mut random = Random(0xD134_2543_DE82_EF95_u64.wrapping_mul(seed));
        let first = Files::from([("a.md".to_string(), "0\n".to_string())]);
        let mut world = World::new(
            Owner::new(first, "first"),
            Files::new(),
            EditingComputer::default(),
        );
        for _ in 0..50 {
            let text = format!("{}\n", random.below(3));
            let path = "a.md".to_string();
            match random.below(12) {
                0..=2 => {
                    world.files.insert(path.clone(), text);
                    world.local_changed(&path);
                }
                3 => {
                    world.files.remove(&path);
                    world.local_changed(&path);
                }
                4 => {
                    world.owner.files.insert(path, text);
                    world.publish();
                }
                5 => {
                    world.owner.files.remove(&path);
                    world.publish();
                }
                6 => {
                    world
                        .owner
                        .small_write(&append(&path, text.trim()), world.now);
                    world.publish();
                }
                7 => {
                    world.deliver_to_owner();
                }
                8 => {
                    world.deliver_to_computer();
                }
                9 => world.disconnect(),
                10 => world.connect(),
                _ => world.settle(),
            }
        }
        world.connect();
        world.settle();
        assert_eq!(world.files, world.owner.files, "seed {seed}");
    }
}

#[test]
fn a_replay_under_a_heading_keeps_the_section_order() {
    let write = Write::new(
        "phone-1",
        "note.md",
        Operation::Append {
            heading: Some(Heading::new("Captures")),
            lines: vec!["- milk".to_string()],
            placement: Placement::End,
            blank_line_before: false,
            create_from_template: false,
            after: None,
        },
    );
    let content = "## Captures\n\n- bread\n\n## Notes\n\nedited\n";
    let replayed = replay(
        "note.md",
        content,
        std::slice::from_ref(&write),
        start_time(),
    );
    assert_eq!(
        replayed.text,
        "## Captures\n\n- bread\n- milk\n\n## Notes\n\nedited\n"
    );
    assert_eq!(
        replayed.records,
        [AppliedRecord::SmallWrite(SmallWriteRecord {
            at: start_time(),
            path: "note.md".to_string(),
            before: Some(hash(content)),
            after: hash(&replayed.text),
            write,
        })]
    );
}

// --- the owner's jobs as small writes ---

#[test]
fn a_jobs_text_edit_becomes_the_write_that_makes_it() {
    let note =
        "# Day\n\n## Planner\n\n- [ ] 09:00 Walk\n\n___\n\n## Email\n\n- one\n\n## Notes\n\ntext\n";

    let appended = note.replace("- one\n", "- one\n- two\n");
    let write = small_write_between("day.md", None, note, &appended).expect("an append");
    match &write.operation {
        Operation::Append { heading, lines, .. } => {
            assert_eq!(heading.as_ref().map(|it| it.text.as_str()), Some("Email"));
            assert_eq!(lines, &["- two"]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(apply(Some(note), &write, None).text, appended);

    let replaced = note.replace("- [ ] 09:00 Walk", "- [ ] 09:30 Walk\n- [ ] 10:00 Standup");
    let write =
        small_write_between("day.md", Some("planner"), note, &replaced).expect("a replacement");
    assert_eq!(write.operation.kind(), "replace_section");
    assert_eq!(apply(Some(note), &write, None).text, replaced);

    assert_eq!(small_write_between("day.md", None, note, &replaced), None);
    let elsewhere = note.replace("text", "other text");
    assert_eq!(
        small_write_between("day.md", Some("Planner"), note, &elsewhere),
        None
    );
    assert_eq!(small_write_between("day.md", None, note, note), None);
    let windows = note.replace('\n', "\r\n");
    let appended = windows.replace("- one\r\n", "- one\r\n- two\r\n");
    assert!(small_write_between("day.md", None, &windows, &appended).is_some());
}

#[test]
fn the_name_of_a_second_version_names_its_note() {
    let made_at = start_time();
    for path in ["daily/2026-12-30.md", "scan (1).pdf", "README"] {
        let named = second_version_names(path, SENDER, made_at)
            .nth(1)
            .expect("names never end");
        let name = second_version_name(&named).expect("a second version");
        assert_eq!(name.original, path);
        assert_eq!(name.device_name, SENDER);
        assert_eq!(name.made_at, made_at.naive_utc());
    }
    assert_eq!(second_version_name("daily/2026-12-30.md"), None);
}

// --- the owner's writes over another computer's edit ---

const WEEK: &str = "week.md";
const LAPTOP_LINE: &str = "- [ ] 17:00 Pick up the bike\n";

fn a_put(id: &str, base: &str, content: &str) -> PutChange {
    PutChange {
        id: id.to_string(),
        path: WEEK.to_string(),
        base_hash: Some(hash(base)),
        content_hash: hash(content),
        made_at: start_time(),
    }
}

/// An owner of the first text whose jobs then made each of the others.
fn owner_after(texts: &[String], sections: &[&str]) -> Owner {
    let (first, rest) = texts.split_first().expect("a first text");
    let mut owner = Owner::new(
        Files::from([(WEEK.to_string(), first.clone())]),
        "the first check",
    );
    let mut before = first;
    for (after, section) in rest.iter().zip(sections) {
        let write = small_write_between(WEEK, Some(section), before, after).expect("a small write");
        owner.small_write(&write, start_time());
        assert_eq!(&owner.files[WEEK], after);
        before = after;
    }
    owner
}

/// What the owner's note becomes when the laptop's edit of `base` arrives.
/// The records must lead from the content sent to the note: a change that is
/// sent again does nothing, and the laptop's next save, still made from its
/// own text, applies.
fn replayed_over(owner: &mut Owner, base: &str, laptop: &str) -> String {
    let change = a_put("1", base, laptop);
    let decision = owner.put(&change, laptop, true, false, start_time());
    assert!(
        matches!(decision, PutDecision::Replay { .. }),
        "{decision:?}"
    );
    let text = owner.files[WEEK].clone();
    assert!(
        owner
            .log
            .chain(WEEK, Some(&hash(laptop)), &hash(&text))
            .is_some()
    );
    let again = owner.put(&change, laptop, true, false, start_time());
    assert!(matches!(again, PutDecision::Noop { .. }), "{again:?}");
    assert_eq!(again.outcome(), ChangeOutcome::Applied);
    assert_eq!(owner.files[WEEK], text);

    let mut next = owner.clone();
    let more = format!("{laptop}more\n");
    let decision = next.put(&a_put("2", laptop, &more), &more, true, false, start_time());
    assert!(
        matches!(decision, PutDecision::Replay { .. }),
        "{decision:?}"
    );
    assert_eq!(next.files[WEEK], format!("{text}more\n"));
    text
}

fn planner(first_line_changes: bool, day: usize) -> String {
    let minute = if first_line_changes { day } else { 0 };
    format!(
        "# Week\n\n## Planner\n\n- [ ] 09:{minute:02} Standup\n- [ ] 1{day}:00 Review\n\n## Notes\n"
    )
}

#[test]
fn a_week_of_section_updates_replayed_over_an_edit_of_that_section() {
    for (first_line_changes, newest_first_line) in [(true, "09:07"), (false, "09:00")] {
        let week: Vec<String> = (0..=7)
            .map(|day| planner(first_line_changes, day))
            .collect();
        let laptop = week[0].replace("Review\n", &format!("Review\n{LAPTOP_LINE}"));
        let mut owner = owner_after(&week, &["Planner"; 7]);
        let newest =
            format!("- [ ] {newest_first_line} Standup <!--thock:also-->\n- [ ] 17:00 Review\n");
        assert_eq!(
            replayed_over(&mut owner, &week[0], &laptop),
            format!(
                "# Week\n\n## Planner\n\n- [ ] 09:00 Standup\n- [ ] 10:00 Review\n\
                 {LAPTOP_LINE}\n\n{newest}\n## Notes\n"
            )
        );
    }
}

/// Every update fits when the laptop left the section alone.
#[test]
fn a_week_of_section_updates_replayed_over_an_edit_elsewhere_leaves_no_copy() {
    let week: Vec<String> = (0..=7).map(|day| planner(true, day)).collect();
    let mut owner = owner_after(&week, &["Planner"; 7]);
    let laptop = format!("{}thought\n", week[0]);
    assert_eq!(
        replayed_over(&mut owner, &week[0], &laptop),
        format!("{}thought\n", week[7])
    );
}

#[test]
fn an_append_between_two_updates_of_a_section_is_kept() {
    let first = planner(true, 0);
    let updated = planner(true, 1);
    let appended = updated.replace("Review\n", "Review\n- [ ] Call Ana\n");
    let newest = appended.replace("09:01", "09:02");
    let texts = [first.clone(), updated, appended, newest];
    let mut owner = owner_after(&texts, &["Planner"; 3]);
    let laptop = first.replace("Review\n", &format!("Review\n{LAPTOP_LINE}"));
    assert_eq!(
        replayed_over(&mut owner.clone(), &first, &laptop),
        format!(
            "# Week\n\n## Planner\n\n- [ ] 09:00 Standup\n- [ ] 10:00 Review\n{LAPTOP_LINE}\
             - [ ] Call Ana\n\n\n- [ ] 09:02 Standup <!--thock:also-->\n- [ ] 11:00 Review\n\
             - [ ] Call Ana\n\n## Notes\n"
        )
    );
    let laptop = format!("{first}thought\n");
    assert_eq!(
        replayed_over(&mut owner, &first, &laptop),
        format!("{}thought\n", texts[3])
    );
}

#[test]
fn updates_of_two_sections_do_not_stand_for_each_other() {
    let text = |planner: usize, meals: usize| {
        format!("## Planner\n- plan {planner}\n\n## Meals\n- meal {meals}\n\n## Notes\n")
    };
    let texts = [text(0, 0), text(1, 0), text(1, 1), text(2, 1), text(2, 2)];
    let mut owner = owner_after(&texts, &["Planner", "Meals", "Planner", "Meals"]);
    let laptop = "## Planner\n- plan 0\n- mine\n\n## Meals\n- meal 0\n- mine too\n\n## Notes\n";
    assert_eq!(
        replayed_over(&mut owner, &texts[0], laptop),
        "## Planner\n- plan 0\n- mine\n\n- plan 2 <!--thock:also-->\n\n\
         ## Meals\n- meal 0\n- mine too\n\n- meal 2 <!--thock:also-->\n\n## Notes\n"
    );
}

/// The line edited in between makes the second update one that does not stand
/// for the first, so both are applied again. They start with the same line.
#[test]
fn an_update_after_an_edited_line_is_kept() {
    let first = planner(false, 0);
    let updated = planner(false, 1);
    let ticked = updated.replace("- [ ] 11:00", "- [x] 11:00");
    let newest = ticked.replace("Review", "Review with Ana");
    let texts = [first.clone(), updated, ticked, newest];
    let heading = Heading::new("Planner");
    let mut owner = owner_after(&texts[..2], &["Planner"]);
    let tick = Operation::ReplaceLine {
        heading: Some(heading),
        line_hash: thock_sync_core::line_hash("- [ ] 11:00 Review"),
        ordinal: 0,
        new_line: "- [x] 11:00 Review".to_string(),
    };
    owner.small_write(&Write::new("tick", WEEK, tick), start_time());
    assert_eq!(owner.files[WEEK], texts[2]);
    let update =
        small_write_between(WEEK, Some("Planner"), &texts[2], &texts[3]).expect("a small write");
    owner.small_write(&update, start_time());

    let laptop = first.replace(
        "Review
",
        &format!(
            "Review
{LAPTOP_LINE}"
        ),
    );
    let result = replayed_over(&mut owner, &first, &laptop);
    for line in [LAPTOP_LINE.trim_end(), "- [x] 11:00 Review with Ana"] {
        assert!(result.contains(line), "{line} is missing in {result}");
    }
}

/// Two replacements made from the same text are two people's edits. The later
/// one knows nothing of the earlier, so both are kept.
#[test]
fn a_replacement_made_beside_another_does_not_stand_for_it() {
    let text = "## Planner\n- old\n\n## Notes\n";
    let heading = Heading::new("Planner");
    let base_hash = thock_sync_core::section_hash(text, &heading).expect("a section");
    let replace = |line: &str| {
        let operation = Operation::ReplaceSection {
            heading: heading.clone(),
            base_hash: base_hash.clone(),
            lines: vec![line.to_string()],
        };
        Write::new(line, WEEK, operation)
    };
    let mut owner = Owner::new(
        Files::from([(WEEK.to_string(), text.to_string())]),
        "the first check",
    );
    owner.small_write(&replace("- by the phone"), start_time());
    owner.small_write(&replace("- by the desk"), start_time());
    let laptop = text.replace("- old", "- by the laptop");
    let result = replayed_over(&mut owner, text, &laptop);
    for line in ["- by the laptop", "- by the phone", "- by the desk"] {
        assert!(result.contains(line), "{line} is missing in {result}");
    }
}
