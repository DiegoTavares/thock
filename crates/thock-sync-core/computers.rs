//! How a vault that more than one computer edits stays whole (spec
//! `thock/specs/v65-vault-owner.md` §8): what the owner does with a change an
//! editing computer sends, what an editing computer does with the owner's
//! files, and the records both decisions rest on. Hashes here are
//! [`content_hash`] of a file's plain bytes, and `None` is "no file".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::apply::{apply, mark};
use crate::envelope::content_hash;
use crate::markdown::{Document, Section, hash_lines, section_hash};
use crate::write::{Heading, Operation, Placement, Write};
use crate::{only_the_owner_writes, travels};

// --- what travels ---

/// What became of a change an editing computer sent (§7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOutcome {
    Applied,
    Noop,
    Created,
    KeptBoth,
    Refused,
    Busy,
}

/// "Make the file at `path` have this content."
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutChange {
    /// Unique to this change and kept when it is sent again: it is how the
    /// owner tells a repeat from a new edit that leads to the same text.
    pub id: String,
    pub path: String,
    pub base_hash: Option<String>,
    pub content_hash: String,
    /// Names a second version, so a repeat must carry the same value.
    pub made_at: DateTime<Utc>,
}

/// "Remove the file at `path`."
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteChange {
    pub id: String,
    pub path: String,
    pub base_hash: String,
}

/// A file as it is on the owner. `hash` is `None` for a deleted file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub path: String,
    pub hash: Option<String>,
    pub number: u64,
}

/// The owner's answer to a change. It is sent after the row of every file the
/// change touched, so that the computer's position covers what it is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeResult {
    pub id: String,
    pub outcome: ChangeOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_version: Option<String>,
    /// The change number of the row of the change's own path once the change
    /// is decided, 0 when the owner has never had a file there. Never the
    /// number of the second version's row.
    pub number: u64,
    /// Why, for `refused`, and for `busy` when something went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentence: Option<String>,
    /// The file's row, for a delete the owner did not carry out, and for a
    /// repeated put whose file has changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<Row>,
}

// --- the applied log ---

/// One line of `applied.jsonl` (§6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppliedRecord {
    SmallWrite(SmallWriteRecord),
    ComputerChange(ComputerChangeRecord),
}

/// A small write and the two states of the file it stands between.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmallWriteRecord {
    pub at: DateTime<Utc>,
    pub path: String,
    pub before: Option<String>,
    pub after: String,
    pub write: Write,
}

/// A change from an editing computer that changed a file on the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerChangeRecord {
    pub at: DateTime<Utc>,
    pub id: String,
    pub path: String,
    pub sender: String,
    pub base_hash: Option<String>,
    /// `None` for a delete.
    pub content_hash: Option<String>,
    pub outcome: ChangeOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_version: Option<String>,
}

impl AppliedRecord {
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::SmallWrite(record) => record.at,
            Self::ComputerChange(record) => record.at,
        }
    }

    /// The record as its line of the log, without the line break.
    pub fn to_line(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// What the owner recently did with changes that arrived, oldest first. A
/// record says what was about to happen, not that it did: it is written
/// before the file it describes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedLog {
    records: Vec<AppliedRecord>,
}

impl AppliedLog {
    pub fn new(records: Vec<AppliedRecord>) -> Self {
        Self { records }
    }

    /// Reads the log's text, and counts the lines it could not read: one cut
    /// short by a crash, or one of a kind a newer Thock writes. Skipping one
    /// can only break a chain, which costs a second version and no text.
    pub fn parse(text: &str) -> (Self, usize) {
        let mut records = Vec::new();
        let mut unreadable = 0;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            match serde_json::from_str(line) {
                Ok(record) => records.push(record),
                Err(_) => unreadable += 1,
            }
        }
        (Self { records }, unreadable)
    }

    pub fn records(&self) -> &[AppliedRecord] {
        &self.records
    }

    pub fn push(&mut self, record: AppliedRecord) {
        self.records.push(record);
    }

    /// Drops records made before `cutoff`.
    pub fn drop_older_than(&mut self, cutoff: DateTime<Utc>) {
        self.records.retain(|record| record.at() >= cutoff);
    }

    /// The recorded small writes that turn content `from` of the file at
    /// `path` into content `to`, in order; `None` when they do not account
    /// for the whole difference. The fewest writes that do are returned.
    pub fn chain(&self, path: &str, from: Option<&str>, to: &str) -> Option<Vec<Write>> {
        self.chain_after(0, path, from, to)
    }

    /// [`Self::chain`] over the records from position `start` on.
    fn chain_after(
        &self,
        start: usize,
        path: &str,
        from: Option<&str>,
        to: &str,
    ) -> Option<Vec<Write>> {
        if from == Some(to) {
            return Some(Vec::new());
        }
        let mut leading_from: HashMap<Option<&str>, Vec<&SmallWriteRecord>> = HashMap::new();
        for record in self.records.iter().skip(start).rev() {
            // A file-level write's effect is not in its text, so it could
            // not be applied again and must break the chain.
            if let AppliedRecord::SmallWrite(record) = record
                && record.path == path
                && !record.write.operation.is_file_level()
            {
                leading_from
                    .entry(record.before.as_deref())
                    .or_default()
                    .push(record);
            }
        }
        let mut reached_by: HashMap<&str, &SmallWriteRecord> = HashMap::new();
        let mut waiting = VecDeque::from([from]);
        while let Some(hash) = waiting.pop_front() {
            for record in leading_from.get(&hash).into_iter().flatten().copied() {
                let after = record.after.as_str();
                if from == Some(after) || reached_by.contains_key(after) {
                    continue;
                }
                reached_by.insert(after, record);
                if after == to {
                    let mut writes = Vec::new();
                    let mut hash = Some(to);
                    while hash != from {
                        let record = reached_by.get(hash?)?;
                        writes.push(record.write.clone());
                        hash = record.before.as_deref();
                    }
                    writes.reverse();
                    return Some(writes);
                }
                waiting.push_back(Some(after));
            }
        }
        None
    }

    /// Every second version recorded for the file at `path`, newest first.
    /// A record does not mean the file exists or still holds what it did.
    pub fn second_version_paths(&self, path: &str) -> Vec<&str> {
        let mut seen = HashSet::new();
        self.records
            .iter()
            .rev()
            .filter_map(|record| match record {
                AppliedRecord::ComputerChange(record) if record.path == path => {
                    record.second_version.as_deref()
                }
                _ => None,
            })
            .filter(|second_version| seen.insert(*second_version))
            .collect()
    }

    /// The last record of this very change, with its position.
    fn earlier(
        &self,
        sender: &str,
        id: &str,
        path: &str,
        content: Option<&str>,
    ) -> Option<(usize, &ComputerChangeRecord)> {
        self.records
            .iter()
            .enumerate()
            .rev()
            .find_map(|(position, record)| match record {
                AppliedRecord::ComputerChange(record)
                    if record.sender == sender
                        && record.id == id
                        && record.path == path
                        && record.content_hash.as_deref() == content
                        && record.outcome != ChangeOutcome::Noop =>
                {
                    Some((position, record))
                }
                _ => None,
            })
    }
}

// --- the owner's decision ---

/// What the owner does with a [`PutChange`] (§8.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutDecision {
    /// Rules 1 to 3: the content is already here. Nothing is written.
    Noop {
        /// How this same change was answered before, when it was.
        earlier: Option<EarlierAnswer>,
    },
    /// Rule 4: the file at the change's path becomes the content.
    Apply,
    /// Rule 5: the second version at `path` becomes the content.
    UpdateSecondVersion { path: String },
    /// Rule 6: the file, deleted meanwhile, is created with the content.
    Create,
    /// Rule 7: the file becomes the content with `writes` applied again
    /// ([`replay`]).
    Replay { writes: Vec<Write> },
    /// Rule 8: the content goes to a new file at `path`; the file at the
    /// change's own path stays as it is.
    NewSecondVersion { path: String },
    /// Rule 8 with every name for the new file taken. Nothing is written.
    NoFreeName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierAnswer {
    pub outcome: ChangeOutcome,
    pub second_version: Option<String>,
}

impl PutDecision {
    /// What the sender is told. A repeated change gets its first answer.
    pub fn outcome(&self) -> ChangeOutcome {
        match self {
            Self::Noop { earlier } => earlier
                .as_ref()
                .map_or(ChangeOutcome::Noop, |earlier| earlier.outcome),
            Self::Apply | Self::Replay { .. } => ChangeOutcome::Applied,
            Self::Create => ChangeOutcome::Created,
            Self::UpdateSecondVersion { .. } | Self::NewSecondVersion { .. } => {
                ChangeOutcome::KeptBoth
            }
            Self::NoFreeName => ChangeOutcome::Refused,
        }
    }

    /// The second version the sender is told about.
    pub fn second_version(&self) -> Option<&str> {
        match self {
            Self::Noop { earlier } => earlier.as_ref()?.second_version.as_deref(),
            Self::UpdateSecondVersion { path } | Self::NewSecondVersion { path } => Some(path),
            Self::Apply | Self::Create | Self::Replay { .. } | Self::NoFreeName => None,
        }
    }

    /// The record to flush to the log before any file is changed, or `None`
    /// when nothing will be. For a [`PutDecision::Replay`] it comes before
    /// the records of [`Replayed::records`].
    pub fn record(
        &self,
        change: &PutChange,
        sender: &str,
        at: DateTime<Utc>,
    ) -> Option<AppliedRecord> {
        if matches!(self, Self::Noop { .. } | Self::NoFreeName) {
            return None;
        }
        Some(AppliedRecord::ComputerChange(ComputerChangeRecord {
            at,
            id: change.id.clone(),
            path: change.path.clone(),
            sender: sender.to_string(),
            base_hash: change.base_hash.clone(),
            content_hash: Some(change.content_hash.clone()),
            outcome: self.outcome(),
            second_version: self.second_version().map(str::to_string),
        }))
    }
}

/// Rules 1 to 3 of §8.2: whether the content of `change` is already on the
/// owner, which needs no content to answer. Ask before asking the sender for
/// the content, because a sender that repeats a change may no longer have it.
/// The arguments are those of [`decide_put`].
pub fn already_here(
    change: &PutChange,
    sender: &str,
    current: Option<&str>,
    log: &AppliedLog,
    mut hash_on_disk: impl FnMut(&str) -> Option<String>,
) -> Option<PutDecision> {
    let content = change.content_hash.as_str();
    let earlier = log.earlier(sender, &change.id, &change.path, Some(content));
    let earlier_note_answer = earlier
        .filter(|(_, record)| record.second_version.is_none())
        .map(|(_, record)| EarlierAnswer {
            outcome: record.outcome,
            second_version: None,
        });

    if current == Some(content) {
        return Some(PutDecision::Noop {
            earlier: earlier_note_answer,
        });
    }

    if let Some(current) = current {
        // When the sender started from the content sent plus small writes, it
        // took those writes out on purpose. Finding them in the file then
        // proves nothing, unless they were added after this same change.
        let took_writes_out = change.base_hash.as_deref().is_some_and(|base| {
            base != content && log.chain(&change.path, Some(content), base).is_some()
        });
        let added_since = earlier.is_some_and(|(position, _)| {
            log.chain_after(position, &change.path, Some(content), current)
                .is_some()
        });
        if added_since
            || (!took_writes_out && log.chain(&change.path, Some(content), current).is_some())
        {
            return Some(PutDecision::Noop {
                earlier: earlier_note_answer,
            });
        }
    }

    if let Some((_, record)) = earlier
        && let Some(second_version) = &record.second_version
        && hash_on_disk(second_version).as_deref() == Some(content)
    {
        return Some(PutDecision::Noop {
            earlier: Some(EarlierAnswer {
                outcome: record.outcome,
                second_version: Some(second_version.clone()),
            }),
        });
    }
    // A new edit whose text equals a second version is someone tidying: they
    // copied it into the note and delete the second file next. Only a sender
    // that made no edit of its own can be told its text is safe there.
    if change.base_hash.as_deref() == Some(content)
        && second_version_holding(&change.path, content, log, &mut hash_on_disk).is_some()
    {
        return Some(PutDecision::Noop { earlier: None });
    }
    None
}

/// The owner's decision for a `put` (§8.2): the first rule that matches.
///
/// `current` is the hash of the file at the change's path. `content_is_text`
/// says whether the content sent is UTF-8. `hash_on_disk` must hash the file
/// at the given path **as it is on disk now**, never answer from an index or
/// the log. It returns `None` only when nothing is at that path, and for
/// something that can't be hashed, any text that is no hash. It is asked
/// about [`AppliedLog::second_version_paths`] and, until one is free, the
/// [`second_version_names`] of the change.
pub fn decide_put(
    change: &PutChange,
    sender: &str,
    content_is_text: bool,
    current: Option<&str>,
    log: &AppliedLog,
    mut hash_on_disk: impl FnMut(&str) -> Option<String>,
) -> PutDecision {
    if let Some(noop) = already_here(change, sender, current, log, &mut hash_on_disk) {
        return noop;
    }
    let base = change.base_hash.as_deref();
    if current == base {
        return PutDecision::Apply;
    }
    if let Some(base) = base
        && let Some(path) = second_version_holding(&change.path, base, log, &mut hash_on_disk)
    {
        return PutDecision::UpdateSecondVersion { path };
    }
    let Some(current) = current else {
        return PutDecision::Create;
    };
    if content_is_text && let Some(writes) = log.chain(&change.path, base, current) {
        return PutDecision::Replay { writes };
    }
    second_version_names(&change.path, sender, change.made_at)
        .find(|name| hash_on_disk(name).is_none_or(|hash| hash == change.content_hash))
        .map_or(PutDecision::NoFreeName, |path| {
            PutDecision::NewSecondVersion { path }
        })
}

fn second_version_holding(
    path: &str,
    hash: &str,
    log: &AppliedLog,
    hash_on_disk: &mut impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    log.second_version_paths(path)
        .into_iter()
        .find(|second_version| hash_on_disk(second_version).as_deref() == Some(hash))
        .map(str::to_string)
}

/// What the owner does with a [`DeleteChange`] (§8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteDecision {
    Remove,
    /// There is no file.
    Noop,
    /// The file changed here meanwhile. It stays, and its row goes back in
    /// [`ChangeResult::row`].
    Keep,
}

impl DeleteDecision {
    pub fn outcome(self) -> ChangeOutcome {
        match self {
            Self::Remove => ChangeOutcome::Applied,
            Self::Noop | Self::Keep => ChangeOutcome::Noop,
        }
    }

    /// The record to flush to the log before the file is removed.
    pub fn record(
        self,
        change: &DeleteChange,
        sender: &str,
        at: DateTime<Utc>,
    ) -> Option<AppliedRecord> {
        (self == Self::Remove).then(|| {
            AppliedRecord::ComputerChange(ComputerChangeRecord {
                at,
                id: change.id.clone(),
                path: change.path.clone(),
                sender: sender.to_string(),
                base_hash: Some(change.base_hash.clone()),
                content_hash: None,
                outcome: self.outcome(),
                second_version: None,
            })
        })
    }
}

/// The owner's decision for a `delete` (§8.2). `current` is the hash of the
/// file on disk.
pub fn decide_delete(
    change: &DeleteChange,
    sender: &str,
    current: Option<&str>,
    log: &AppliedLog,
) -> DeleteDecision {
    let Some(current) = current else {
        return DeleteDecision::Noop;
    };
    let written_again = log
        .earlier(sender, &change.id, &change.path, None)
        .is_some_and(|(position, _)| {
            log.chain_after(position, &change.path, None, current)
                .is_some()
        });
    if current == change.base_hash && !written_again {
        DeleteDecision::Remove
    } else {
        DeleteDecision::Keep
    }
}

/// The content sent with the owner's small writes applied to it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replayed {
    pub text: String,
    /// One record per write that changed the text, from the content sent to
    /// `text`. Logged after the change's own record and before the file is
    /// written, they let rules 2 and 7 match the sender's next save.
    pub records: Vec<AppliedRecord>,
}

/// Carries out rule 7 on the text of the content sent (§8.4). A replacement
/// that no longer fits its section leaves a marked copy there, so of several
/// replacements of one section, each made on top of the one before, only the
/// newest leaves one.
pub fn replay(path: &str, content: &str, writes: &[Write], at: DateTime<Utc>) -> Replayed {
    let mut text = content.to_string();
    let mut hash = content_hash(content.as_bytes());
    let mut records = Vec::new();
    for (position, write) in writes.iter().enumerate() {
        let later = writes.get(position + 1..).unwrap_or_default();
        if !fits_its_section(&text, write) && is_superseded(write, later) {
            continue;
        }
        let next = apply_again(&text, write);
        let next_hash = content_hash(next.as_bytes());
        if next_hash == hash {
            continue;
        }
        records.push(AppliedRecord::SmallWrite(SmallWriteRecord {
            at,
            path: path.to_string(),
            before: Some(hash),
            after: next_hash.clone(),
            write: write.clone(),
        }));
        text = next;
        hash = next_hash;
    }
    Replayed { text, records }
}

/// [`apply`], but for one thing. It takes a replacement of a section that has
/// changed for done as soon as the section has a marked copy with the same first
/// line, which keeps a write that arrives twice from leaving two copies. The
/// marked line here can be of another write or an older text, so the replacement
/// is done only when all its lines are there.
fn apply_again(text: &str, write: &Write) -> String {
    let next = apply(Some(text), write, None).text;
    let Operation::ReplaceSection { heading, lines, .. } = &write.operation else {
        return next;
    };
    if next != text {
        return next;
    }
    let mut marked = lines.clone();
    let Some(first) = marked.iter_mut().find(|line| !line.trim().is_empty()) else {
        return next;
    };
    *first = mark(first);
    if section_holds(text, heading, lines) || section_holds(text, heading, &marked) {
        return next;
    }
    let copy = Write {
        operation: Operation::Append {
            heading: Some(heading.clone()),
            lines: marked,
            placement: Placement::End,
            blank_line_before: true,
            create_from_template: false,
            after: None,
        },
        ..write.clone()
    };
    apply(Some(text), &copy, None).text
}

/// Whether `lines` follow each other somewhere in the section.
fn section_holds(text: &str, heading: &Heading, lines: &[String]) -> bool {
    let document = Document::split(text);
    let Some(found) = document.resolve(heading) else {
        return false;
    };
    let body = document.body_texts(&document.section(&found));
    let is_blank = |line: &&str| line.is_empty();
    let mut wanted: Vec<&str> = lines.iter().map(|line| line.trim_end()).collect();
    wanted.truncate(
        wanted.len()
            - wanted
                .iter()
                .rev()
                .take_while(|line| is_blank(line))
                .count(),
    );
    let wanted: Vec<&str> = wanted.into_iter().skip_while(is_blank).collect();
    wanted.is_empty()
        || body.windows(wanted.len()).any(|window| {
            window
                .iter()
                .zip(&wanted)
                .all(|(have, want)| have.trim_end() == *want)
        })
}

/// Whether the section `write` replaces is still as it was. `true` for every
/// other write.
fn fits_its_section(text: &str, write: &Write) -> bool {
    let Operation::ReplaceSection {
        heading, base_hash, ..
    } = &write.operation
    else {
        return true;
    };
    section_hash(text, heading).as_ref() == Some(base_hash)
}

/// Whether the next replacement of the section that `write` replaces was made
/// on top of what `write` puts there. It then holds everything of `write` that
/// was meant to stay. Two replacements that started from the same text are two
/// edits, and neither stands for the other.
fn is_superseded(write: &Write, later: &[Write]) -> bool {
    let Operation::ReplaceSection { heading, lines, .. } = &write.operation else {
        return false;
    };
    // The section alone, as it was between the two.
    let alone = Heading {
        ordinal: 0,
        ..heading.clone()
    };
    let mut section = format!("{}\n{}\n", heading.line(), lines.join("\n"));
    for next in later {
        match &next.operation {
            Operation::ReplaceSection {
                heading: other,
                base_hash,
                ..
            } if other == heading => {
                return section_hash(&section, &alone).as_ref() == Some(base_hash);
            }
            Operation::Append {
                heading: Some(other),
                ..
            } if other == heading => {
                let mut next = next.clone();
                if let Operation::Append { heading, .. } = &mut next.operation {
                    *heading = Some(alone.clone());
                }
                section = apply(Some(&section), &next, None).text;
            }
            _ => {}
        }
    }
    false
}

/// The `append` or `replace_section` that turns `before` into `after`, for an
/// edit one of the owner's jobs made as text (§8.4); `None` when neither does
/// exactly that, and the edit is then an ordinary one. `own_section` is the
/// heading of the section the job keeps: only that one is ever replaced,
/// because replaying a replacement can put a copy of the whole section in.
pub fn small_write_between(
    path: &str,
    own_section: Option<&str>,
    before: &str,
    after: &str,
) -> Option<Write> {
    if before == after {
        return None;
    }
    let old = Document::split(before);
    let new = Document::split(after);
    let gives_after = |operation: Operation| {
        let write = Write::new("owner", path, operation);
        (apply(Some(before), &write, None).text == after).then_some(write)
    };
    let texts = |range: std::ops::Range<usize>| -> Option<Vec<String>> {
        let lines = new.lines.get(range)?;
        Some(lines.iter().map(|line| line.text.clone()).collect())
    };

    let headings = old.headings();
    let mut sections: Vec<(Option<Heading>, Section)> = vec![(None, old.whole())];
    for (position, line) in headings.iter().enumerate() {
        let name = line.text.trim().to_lowercase();
        let ordinal = headings
            .iter()
            .take(position)
            .filter(|other| other.text.trim().to_lowercase() == name)
            .count();
        let heading = Heading {
            text: line.text.clone(),
            level: line.level,
            ordinal,
        };
        sections.push((Some(heading), old.section(line)));
    }
    // The innermost section first, so the write names the closest place.
    sections
        .sort_by_key(|(heading, section)| (heading.is_none(), section.body_end - section.start));

    if let Some(added) = new.lines.len().checked_sub(old.lines.len())
        && added > 0
    {
        for (heading, section) in &sections {
            for (placement, at) in [
                (Placement::End, section.body_end),
                (Placement::BeforeChildren, section.own_end),
            ] {
                let Some(mut lines) = texts(at..at + added) else {
                    continue;
                };
                let blank_line_before =
                    lines.len() > 1 && lines.first().is_some_and(|line| line.trim().is_empty());
                if blank_line_before {
                    lines.remove(0);
                }
                let append = gives_after(Operation::Append {
                    heading: heading.clone(),
                    lines,
                    placement,
                    blank_line_before,
                    create_from_template: false,
                    after: None,
                });
                if append.is_some() {
                    return append;
                }
            }
        }
    }

    let found = old.resolve(&Heading::new(own_section?))?;
    let section = old.section(&found);
    let heading = Heading {
        text: found.text,
        level: found.level,
        ordinal: 0,
    };
    let end = new
        .lines
        .len()
        .checked_sub(old.lines.len() - section.body_end)?;
    gives_after(Operation::ReplaceSection {
        heading,
        base_hash: hash_lines(&old.body_texts(&section)),
        lines: texts(section.start..end)?,
    })
}

// --- the second version's name ---

const SECOND_VERSION_MARK: &str = " (second version, ";
const SECOND_VERSION_TIME: &str = "%Y-%m-%d %H.%M";
/// The longest file name the file systems Thock runs on accept.
const MAX_FILE_NAME_BYTES: usize = 255;
const MAX_DEVICE_NAME_CHARS: usize = 40;
/// What follows the last dot of a name and is longer than this is no
/// extension. Kept whole, it could leave no room for the rest of the name.
const MAX_EXTENSION_BYTES: usize = 32;
/// How many names are tried for one second version.
const SECOND_VERSION_NAMES: u64 = 1000;

/// The names a second version of `path` may take, in the order to try them
/// (§8.3): the plain one, then with ` 2`, ` 3`… A name is usable when no file
/// has it, or the file that has it holds the same content.
pub fn second_version_names(
    path: &str,
    device_name: &str,
    made_at: DateTime<Utc>,
) -> impl Iterator<Item = String> {
    let (folder, file_name) = match path.rfind('/') {
        Some(slash) => path.split_at(slash + 1),
        None => ("", path),
    };
    let (stem, extension) = split_extension(file_name);
    let folder = folder.to_string();
    let stem = stem.to_string();
    let extension = extension.to_string();
    let device = reduce_device_name(device_name);
    let time = made_at.format(SECOND_VERSION_TIME).to_string();
    (1..=SECOND_VERSION_NAMES).map(move |copy| {
        let copy = if copy == 1 {
            String::new()
        } else {
            format!(" {copy}")
        };
        let ending = format!("{SECOND_VERSION_MARK}{device}, {time}{copy}){extension}");
        let mut stem_length = MAX_FILE_NAME_BYTES
            .saturating_sub(ending.len())
            .min(stem.len());
        while !stem.is_char_boundary(stem_length) {
            stem_length -= 1;
        }
        let stem = stem.get(..stem_length).unwrap_or_default();
        format!("{folder}{stem}{ending}")
    })
}

/// What the name of a second version says (§8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondVersionName {
    /// The file it is a second version of. Cut short when the full name was
    /// too long for a file name.
    pub original: String,
    pub device_name: String,
    /// When the edit was made, in UTC.
    pub made_at: NaiveDateTime,
}

/// Whether `path` is named like a second version (§8.3).
pub fn is_second_version_path(path: &str) -> bool {
    second_version_name(path).is_some()
}

/// Reads the name of a second version; `None` when `path` is not one.
pub fn second_version_name(path: &str) -> Option<SecondVersionName> {
    let (folder, file_name) = match path.rfind('/') {
        Some(slash) => path.split_at(slash + 1),
        None => ("", path),
    };
    let (stem, rest) = file_name.rsplit_once(SECOND_VERSION_MARK)?;
    let (inside, extension) = rest.split_once(')')?;
    let (device, time) = inside.split_once(", ")?;
    let (minute, copy) = time.split_at_checked("YYYY-MM-DD HH.MM".len())?;
    let copy_is_number = copy.is_empty()
        || copy
            .strip_prefix(' ')
            .is_some_and(|number| number.parse::<u64>().is_ok_and(|number| number > 1));
    let made_at = NaiveDateTime::parse_from_str(minute, SECOND_VERSION_TIME).ok()?;
    let is_one = !stem.is_empty()
        && (extension.is_empty() || (extension.starts_with('.') && extension.len() > 1))
        && !device.is_empty()
        && device == reduce_device_name(device)
        && copy_is_number;
    is_one.then(|| SecondVersionName {
        original: format!("{folder}{stem}{extension}"),
        device_name: device.to_string(),
        made_at,
    })
}

/// A file name's stem and its extension with the dot. A leading dot starts a
/// hidden file's stem, not an extension.
fn split_extension(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(dot)
            if dot > 0 && (dot + 2..=dot + 1 + MAX_EXTENSION_BYTES).contains(&file_name.len()) =>
        {
            file_name.split_at(dot)
        }
        _ => (file_name, ""),
    }
}

pub fn reduce_device_name(name: &str) -> String {
    let kept: String = name
        .nfc()
        .filter(|character| character.is_alphanumeric() || matches!(character, ' ' | '-'))
        .take(MAX_DEVICE_NAME_CHARS)
        .collect();
    let reduced = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if reduced.is_empty() {
        "computer".to_string()
    } else {
        reduced
    }
}

// --- the check value ---

/// The check value of change `number` (§6.1), which stands for the whole
/// sequence of changes up to it:
/// `hex(sha256("thock-change/1" 0 previous 0 path 0 hash 0 number))`, where
/// `0` is a zero byte, `hash` is `deleted` for a deleted file and `number` is
/// written in decimal.
pub fn check_value(previous: &str, path: &str, hash: Option<&str>, number: u64) -> String {
    let number = number.to_string();
    let mut hasher = Sha256::new();
    hasher.update(b"thock-change/1");
    for part in [previous, path, hash.unwrap_or("deleted"), number.as_str()] {
        hasher.update([0]);
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// The `continues` of `welcome` (§7.4): whether the owner's record runs on
/// from what the editing computer last saw. `check_of` is the owner's own
/// check value for a change number, `None` for one its log does not hold.
pub fn continues(
    have_through: u64,
    check: &str,
    check_of: impl FnOnce(u64) -> Option<String>,
) -> bool {
    !check.is_empty() && check_of(have_through).is_some_and(|own| own == check)
}

// --- the editing computer ---

/// A file on the editing computer, read at the moment it is passed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFile {
    /// The content on disk.
    pub hash: Option<String>,
    /// An editor holds text for this path that is not on disk.
    pub unsaved: bool,
    /// There may be a file, and what it holds is not known: it can't be read
    /// now, or a link is in its way. Nothing is decided about such a path.
    pub unreadable: bool,
}

/// What a new change needs that rules cannot make up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// Random, and never used for another change.
    pub id: String,
    pub made_at: DateTime<Utc>,
}

/// What the I/O layer must do. State is saved to disk before an action is
/// carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAction {
    /// Make the file have the content `hash` (which may have to be fetched),
    /// if at that moment it still has the content `expected` and no unsaved
    /// text. Then call [`EditingComputer::taken`]. When the content had to be
    /// fetched, call [`EditingComputer::local_changed`] once it is here and
    /// carry out only the action that returns.
    ReplaceFile {
        path: String,
        expected: Option<String>,
        hash: String,
    },
    /// Remove the file under the same condition, then call
    /// [`EditingComputer::taken`] with no hash.
    DeleteLocalFile {
        path: String,
        expected: String,
    },
    /// Send the change. If the owner asks for the content and the file no
    /// longer has it, call [`EditingComputer::content_gone`].
    SendPut(PutChange),
    SendDelete(DeleteChange),
    Notify(EditorNotice),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorNotice {
    /// The owner also changed this note, and this computer's version is
    /// beside it. Repeats with the same second version as typing goes on.
    KeptBoth {
        path: String,
        second_version: Option<String>,
    },
    CouldNotBeSent {
        path: String,
        sentence: String,
    },
}

/// A change sent and not yet answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentChange {
    pub id: String,
    pub made_at: DateTime<Utc>,
    pub base_hash: Option<String>,
    /// `None` for a delete.
    pub content_hash: Option<String>,
}

impl SentChange {
    fn action(&self, path: &str) -> Option<EditorAction> {
        Some(match &self.content_hash {
            Some(content_hash) => EditorAction::SendPut(PutChange {
                id: self.id.clone(),
                path: path.to_string(),
                base_hash: self.base_hash.clone(),
                content_hash: content_hash.clone(),
                made_at: self.made_at,
            }),
            None => EditorAction::SendDelete(DeleteChange {
                id: self.id.clone(),
                path: path.to_string(),
                base_hash: self.base_hash.clone()?,
            }),
        })
    }
}

/// A change the owner refused, not sent again until the file changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedChange {
    pub content_hash: Option<String>,
    pub sentence: String,
}

/// A place in the owner's sequence of changes: a change number and its check
/// value, as `hello` sends them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub number: u64,
    /// Empty when the computer has no place to continue from.
    pub check: String,
}

/// What an editing computer remembers about one path (§6.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathState {
    base: Option<String>,
    aside: Option<Row>,
    sent: Option<SentChange>,
    /// The last change the owner was too busy for. The same content is sent
    /// again as the same change, because the owner may have carried it out and
    /// failed only at writing that down. Forgotten when the base moves or the
    /// file holds something else: an edit made after that is a new change, even
    /// if it brings the same content back.
    busy: Option<SentChange>,
    refused: Option<RefusedChange>,
    /// The highest change number the base accounts for. An older row is one
    /// that was overtaken on its way here.
    number: u64,
    /// The owner's record stopped continuing and the owner has not yet
    /// confirmed holding the base, so the file must not be replaced (§8.7).
    unconfirmed: bool,
}

impl PathState {
    /// The content last known to be safe on the owner.
    pub fn base(&self) -> Option<&str> {
        self.base.as_deref()
    }

    /// The owner's row waiting until the file here may be replaced.
    pub fn aside(&self) -> Option<&Row> {
        self.aside.as_ref()
    }

    pub fn sent(&self) -> Option<&SentChange> {
        self.sent.as_ref()
    }

    pub fn refused(&self) -> Option<&RefusedChange> {
        self.refused.as_ref()
    }

    /// Whether the owner is known to hold the base. It is not between a record
    /// that stopped continuing and the owner's answer about this file (§8.7).
    pub fn is_confirmed(&self) -> bool {
        !self.unconfirmed
    }

    /// Whether the file is changed here: it differs from its base, or an
    /// editor holds unsaved text for it (§8.1).
    pub fn is_changed_here(&self, local: &LocalFile) -> bool {
        local.unsaved || local.hash != self.base
    }

    fn move_base(&mut self, base: Option<String>) {
        self.base = base;
        self.busy = None;
    }

    fn take_aside(&mut self, row: Row) {
        let newest = self
            .aside
            .as_ref()
            .map_or(self.number, |aside| aside.number.max(self.number));
        if row.number >= newest {
            self.aside = Some(row);
        }
    }
}

/// The rules of an editing computer (§8.1, §8.7), and what it remembers.
/// Serialises for `state.json`; after loading it is not connected.
///
/// A file here is replaced in one situation only: its content is its base,
/// nothing is unsaved, nothing sent is unanswered, and the owner's record
/// continues or the owner has confirmed the base since it stopped. The one
/// exception is a file that [`only_the_owner_writes`]: a change made to it here
/// is not sent, and the owner's file comes back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditingComputer {
    paths: BTreeMap<String, PathState>,
    reconciling: bool,
    /// Every change up to here has been taken or put aside.
    position: Position,
    /// The last row seen on this connection.
    #[serde(skip)]
    received: Position,
    /// Rows of a catching up that is not complete. They are kept apart until
    /// it is, because a file taken from one would be newer than what the
    /// check value in `hello` vouches for.
    #[serde(skip)]
    arriving: BTreeMap<String, Row>,
    #[serde(skip)]
    connected: bool,
    #[serde(skip)]
    caught_up: bool,
}

impl EditingComputer {
    /// A former owner's state (§11.1 stage 5). The bases are the index that
    /// was offered, not the files as they are now, so whatever was saved or
    /// deleted since the offer is changed here and gets sent. `position` is
    /// the last change that index holds.
    pub fn from_offered_index(
        index: impl IntoIterator<Item = (String, Option<String>)>,
        position: Position,
    ) -> Self {
        Self {
            position,
            paths: index
                .into_iter()
                .map(|(path, base)| {
                    let state = PathState {
                        base,
                        ..PathState::default()
                    };
                    (path, state)
                })
                .collect(),
            ..Self::default()
        }
    }

    pub fn paths(&self) -> &BTreeMap<String, PathState> {
        &self.paths
    }

    /// The files the owner has a version of that this computer never took.
    pub fn not_here_yet(&self) -> Vec<String> {
        let known = |path: &str| self.paths.get(path);
        let mut waiting: BTreeMap<&String, &Row> = self
            .paths
            .iter()
            .filter_map(|(path, state)| Some((path, state.aside()?)))
            .collect();
        waiting.extend(&self.arriving);
        waiting
            .into_iter()
            .filter(|(path, row)| {
                row.hash.is_some() && row.hash.as_deref() != known(path).and_then(PathState::base)
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn is_reconciling(&self) -> bool {
        self.reconciling
    }

    /// The `have_through` and `check` of `hello`. Empty while reconciling, so
    /// that one cut short starts over whatever owner answers next.
    pub fn position(&self) -> Position {
        if self.reconciling {
            Position::default()
        } else {
            self.position.clone()
        }
    }

    /// `welcome` arrived. Rows are then passed to [`Self::row_arrived`], and
    /// `caught_up` to [`Self::caught_up`]; until then nothing is replaced and
    /// nothing is sent.
    pub fn connection_opened(&mut self, continues: bool) {
        self.connected = true;
        self.caught_up = false;
        self.received = self.position.clone();
        if !continues || self.reconciling {
            self.reconciling = true;
            self.received = Position::default();
            for state in self.paths.values_mut() {
                state.unconfirmed = true;
                state.aside = None;
                state.refused = None;
                state.number = 0;
            }
        }
        self.arriving.clear();
    }

    pub fn connection_dropped(&mut self) {
        self.connected = false;
        self.caught_up = false;
    }

    /// Every row the owner had when the connection opened has been passed in.
    /// `files` is every file in the vault folder outside the excluded ones.
    /// The changes sent earlier and never answered are sent again first.
    pub fn caught_up(
        &mut self,
        files: &BTreeMap<String, LocalFile>,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        self.caught_up = true;
        self.advance();
        let mut arrived = std::mem::take(&mut self.arriving);
        if self.reconciling {
            // No row for a path means the owner has no such file.
            for path in self.paths.keys() {
                arrived.entry(path.clone()).or_insert_with(|| Row {
                    path: path.clone(),
                    hash: None,
                    number: 0,
                });
            }
        }
        for (path, row) in arrived {
            self.paths.entry(path).or_default().take_aside(row);
        }
        let mut actions: Vec<EditorAction> = self
            .paths
            .iter()
            .filter_map(|(path, state)| state.sent.as_ref()?.action(path))
            .collect();
        actions.extend(self.compare_all(files, new_stamp));
        actions
    }

    /// The full comparison made on open, on connect and once a minute. A path
    /// missing from `files` counts as deleted, so `files` must be complete,
    /// with a path that can't be read marked as such.
    pub fn compare_all(
        &mut self,
        files: &BTreeMap<String, LocalFile>,
        mut new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        let paths: BTreeSet<String> = self.paths.keys().chain(files.keys()).cloned().collect();
        paths
            .iter()
            .flat_map(|path| {
                let local = files.get(path).cloned().unwrap_or_default();
                self.settle(path, &local, &mut new_stamp)
            })
            .collect()
    }

    /// The rows sent to catch up name only the latest change of each file, so
    /// one cut short may have skipped a change it never named. Only when all
    /// have arrived does the position stand for every change before it.
    fn advance(&mut self) {
        if self.caught_up && !self.reconciling {
            self.position = self.received.clone();
        }
    }

    /// The owner says what a file now is. `check` is the check value of the
    /// row's change number. A row for a path that never travels moves the
    /// position and nothing else.
    pub fn row_arrived(
        &mut self,
        row: Row,
        check: String,
        local: &LocalFile,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        if row.number >= self.received.number {
            self.received = Position {
                number: row.number,
                check,
            };
            self.advance();
        }
        if !travels(&row.path) {
            return Vec::new();
        }
        if !self.caught_up {
            self.arriving.insert(row.path.clone(), row);
            return Vec::new();
        }
        let path = row.path.clone();
        self.paths.entry(path.clone()).or_default().take_aside(row);
        self.settle(&path, local, new_stamp)
    }

    /// The file changed here, or its editor's unsaved text was saved or
    /// given up. Harmless to call when nothing changed.
    pub fn local_changed(
        &mut self,
        path: &str,
        local: &LocalFile,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        self.settle(path, local, new_stamp)
    }

    /// The owner answered the change sent for `path`.
    pub fn result_arrived(
        &mut self,
        path: &str,
        result: ChangeResult,
        local: &LocalFile,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        let Some(state) = self.paths.get_mut(path) else {
            return Vec::new();
        };
        let Some(sent) = state.sent.take_if(|sent| sent.id == result.id) else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        match result.outcome {
            // Sending again at once would only find the owner busy again; the
            // next comparison sends whatever the file holds by then.
            ChangeOutcome::Busy => {
                state.busy = Some(sent);
                return actions;
            }
            ChangeOutcome::Refused => {
                let sentence = result.sentence.unwrap_or_default();
                state.refused = Some(RefusedChange {
                    content_hash: sent.content_hash,
                    sentence: sentence.clone(),
                });
                actions.push(EditorAction::Notify(EditorNotice::CouldNotBeSent {
                    path: path.to_string(),
                    sentence,
                }));
            }
            ChangeOutcome::KeptBoth => {
                state.move_base(sent.content_hash);
                state.unconfirmed = false;
                actions.push(EditorAction::Notify(EditorNotice::KeptBoth {
                    path: path.to_string(),
                    second_version: result.second_version,
                }));
            }
            ChangeOutcome::Applied | ChangeOutcome::Noop | ChangeOutcome::Created => {
                state.move_base(sent.content_hash);
                state.unconfirmed = false;
                // A row from before this change shows the file as it was
                // under it; taking it would bring the older text back.
                state.number = state.number.max(result.number);
                state.aside.take_if(|row| row.number < result.number);
            }
        }
        if let Some(row) = result.row
            && row.path == path
        {
            state.take_aside(row);
        }
        actions.extend(self.settle(path, local, new_stamp));
        actions
    }

    /// The owner asked for the content of the change `id`, so it does not
    /// have it, and the file here has moved on from it. The change is given
    /// up and the file's present content takes its place, from the same base.
    pub fn content_gone(
        &mut self,
        path: &str,
        id: &str,
        local: &LocalFile,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        let given_up = self
            .paths
            .get_mut(path)
            .and_then(|state| state.sent.take_if(|sent| sent.id == id));
        if given_up.is_none() {
            return Vec::new();
        }
        self.settle(path, local, new_stamp)
    }

    /// A [`EditorAction::ReplaceFile`] or [`EditorAction::DeleteLocalFile`]
    /// was carried out: the file at `path` now has the content `hash`. The
    /// base moves only here, after the file, because a base ahead of its
    /// file would send the old text as an edit of the new one.
    pub fn taken(&mut self, path: &str, hash: Option<&str>) {
        let state = self.paths.entry(path.to_string()).or_default();
        state.move_base(hash.map(str::to_string));
        if let Some(row) = state.aside.take_if(|row| row.hash.as_deref() == hash) {
            state.number = state.number.max(row.number);
        }
    }

    /// The paths reconciling still waits for (§8.7 step 5). A refused change
    /// has its answer, so it is not waited for, but its file stays protected.
    pub fn reconciling_waits_for(&self) -> Vec<&str> {
        self.paths
            .iter()
            .filter(|(_, state)| {
                state.sent.is_some() || (state.unconfirmed && state.refused.is_none())
            })
            .map(|(path, _)| path.as_str())
            .collect()
    }

    /// Ends reconciling once every change has its result, and lets the
    /// ordinary rules take the rows put aside. `None` while something is
    /// waited for.
    ///
    /// A file that can't be read is not waited for: it stays protected, like
    /// one the owner refused.
    pub fn finish_reconciling(
        &mut self,
        files: &BTreeMap<String, LocalFile>,
        new_stamp: impl FnMut() -> Stamp,
    ) -> Option<Vec<EditorAction>> {
        let waits = self.reconciling_waits_for().into_iter().any(|path| {
            let is_sent = self
                .paths
                .get(path)
                .is_some_and(|state| state.sent.is_some());
            is_sent || !files.get(path).is_some_and(|local| local.unreadable)
        });
        if !self.reconciling || !self.caught_up || waits {
            return None;
        }
        self.reconciling = false;
        self.advance();
        Some(self.compare_all(files, new_stamp))
    }

    /// The one place that decides to replace, delete or send.
    fn settle(
        &mut self,
        path: &str,
        local: &LocalFile,
        mut new_stamp: impl FnMut() -> Stamp,
    ) -> Vec<EditorAction> {
        if local.unreadable {
            return Vec::new();
        }
        if let Some(state) = self.paths.get_mut(path) {
            state.busy.take_if(|busy| busy.content_hash != local.hash);
        }
        if (self.reconciling || self.connected) && !self.caught_up {
            return Vec::new();
        }
        let state = self.paths.entry(path.to_string()).or_default();
        if state.sent.is_some() {
            return Vec::new();
        }
        if let Some(row) = state.aside.take_if(|row| row.hash == local.hash) {
            state.move_base(row.hash);
            state.number = state.number.max(row.number);
            state.unconfirmed = false;
            state.refused = None;
            return Vec::new();
        }
        state
            .refused
            .take_if(|refused| refused.content_hash != local.hash);

        if self.caught_up && only_the_owner_writes(path) {
            if local.hash != state.base && state.aside.is_none() {
                state.aside = Some(Row {
                    path: path.to_string(),
                    hash: state.base.take(),
                    number: state.number,
                });
            }
            state.move_base(local.hash.clone());
            state.unconfirmed = false;
        }

        let never_here = local.hash.is_none() && state.base.is_none();
        if never_here {
            state.unconfirmed = false;
        }
        if local.hash == state.base && !state.unconfirmed {
            if local.unsaved || (self.reconciling && !never_here) {
                return Vec::new();
            }
            let action = state
                .aside
                .as_ref()
                .and_then(|row| match (&row.hash, &local.hash) {
                    (Some(hash), expected) => Some(EditorAction::ReplaceFile {
                        path: path.to_string(),
                        expected: expected.clone(),
                        hash: hash.clone(),
                    }),
                    (None, Some(expected)) => Some(EditorAction::DeleteLocalFile {
                        path: path.to_string(),
                        expected: expected.clone(),
                    }),
                    (None, None) => None,
                });
            return action.into_iter().collect();
        }

        if state.refused.is_some() || !self.connected {
            return Vec::new();
        }
        let sent = state.busy.take().unwrap_or_else(|| {
            let stamp = new_stamp();
            SentChange {
                id: stamp.id,
                made_at: stamp.made_at,
                base_hash: state.base.clone(),
                content_hash: local.hash.clone(),
            }
        });
        let action = sent.action(path);
        state.sent = Some(sent);
        action.into_iter().collect()
    }
}
