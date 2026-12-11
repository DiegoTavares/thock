//! The rules every bridge write obeys (spec §9.1–§9.2, §6.3–§6.4): which
//! paths a tool may touch, which facts are refused, and the exact lines the
//! desk appends on an agent's behalf.

use chrono::NaiveDate;
use thock_sync_core::{Heading, Operation, Outcome, Placement, Write, apply};

use crate::ClientIdentity;

pub const INBOX_PATH: &str = "memory/inbox.md";
pub const FACT_MAX_CHARS: usize = 300;
/// The `profile.md` heading whose lines are the person's do-not-keep list.
pub const FORBIDDEN_HEADING: &str = "What Thock should not keep";
const VIA_MARKER: &str = " · via ";
const SEPARATOR: &str = " · ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    Empty,
    Absolute,
    Traversal,
    Hidden,
    EmptyComponent,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "the path is empty"),
            Self::Absolute => write!(f, "the path must be relative to the vault"),
            Self::Traversal => write!(f, "the path leaves the vault"),
            Self::Hidden => write!(
                f,
                "paths under a dot-folder are Thock's own and stay closed"
            ),
            Self::EmptyComponent => write!(f, "the path has an empty segment"),
        }
    }
}

/// Whether a vault-relative path may be read or written through the bridge
/// (§9.1): relative, `/`-separated, no `..`, no empty segment, no segment
/// that starts with `.`. The host still canonicalises the joined path and
/// refuses one that resolves outside the root.
pub fn validate_vault_path(path: &str) -> Result<(), PathError> {
    let path = path.trim();
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.starts_with('/') || path.starts_with('\\') || path.chars().nth(1) == Some(':') {
        return Err(PathError::Absolute);
    }
    for component in path.split(['/', '\\']) {
        if component.is_empty() {
            return Err(PathError::EmptyComponent);
        }
        if component == ".." {
            return Err(PathError::Traversal);
        }
        if component.starts_with('.') {
            return Err(PathError::Hidden);
        }
    }
    Ok(())
}

/// The tag whose lines never leave the desk (V59 §10).
pub const HEALTH_TAG: &str = "health";

/// The tag a `tagged` call names, as the index stores it, or the sentence
/// that refuses it: not a tag at all, or `health` and every tag below it,
/// whose lines stay on the desk (V59 §5.4, §10).
pub fn check_tag_query(tag: &str) -> Result<String, String> {
    let Some(tag) = thock_sync_core::normalize_tag(tag) else {
        return Err(format!(
            "`{}` is not a tag; a tag is a word like `garden` or `garden/pests`",
            tag.trim()
        ));
    };
    if thock_sync_core::tag_matches(&tag, HEALTH_TAG) {
        return Err(
            "health lines stay on the desk; they are never shared with agents on other computers"
                .into(),
        );
    }
    Ok(tag)
}

/// What never crosses the bridge (V59 §10). Every tool asks this one type:
/// the paths that don't exist to an agent on another computer, and the
/// sections and lines removed from every note before it is returned,
/// indexed for search, or snippeted. Always on.
pub struct HealthWall;

/// The folders behind the wall, vault-relative.
const WALLED_FOLDERS: [&str; 2] = ["health/", "routines/health/"];
/// The Health Routine, left out of `context`'s Routines.
pub const HEALTH_ROUTINE_ID: &str = "health";

impl HealthWall {
    /// Whether the vault-relative `path` is behind the wall: anything under
    /// `health/` or `routines/health/`, compared without case.
    pub fn hides_path(path: &str) -> bool {
        let path = path.trim().trim_start_matches("./").replace('\\', "/");
        let lower = path.to_lowercase();
        WALLED_FOLDERS
            .iter()
            .any(|folder| lower.starts_with(folder) || lower == folder.trim_end_matches('/'))
    }

    /// Whether `context` leaves the Routine out.
    pub fn hides_routine(routine_id: &str) -> bool {
        routine_id == HEALTH_ROUTINE_ID
    }

    /// Whether a line the tag index found, with all its `tags`, stays on the
    /// desk.
    pub fn hides_tags(tags: &[String]) -> bool {
        tags.iter()
            .any(|tag| thock_sync_core::tag_matches(tag, HEALTH_TAG))
    }

    /// The rows of `note` (counting from 0, split on `\n`) the wall removes:
    /// every section whose heading reads `Health` or `Health tags` (any
    /// level, through the line before the next heading of the same or a
    /// higher level), and every line carrying `#health` or a tag below it.
    /// Lines are decided by the whole note's tag parse, never by a line read
    /// alone.
    pub fn hidden_rows(note: &str) -> std::collections::BTreeSet<usize> {
        let mut hidden = std::collections::BTreeSet::new();
        let headings = thock_sync_core::note_headings(note);
        let rows = note.split('\n').count();
        for (index, heading) in headings.iter().enumerate() {
            let key = thock_sync_core::heading_key(&heading.text);
            if key != "health" && key != "health tags" {
                continue;
            }
            let end = headings
                .get(index + 1..)
                .unwrap_or_default()
                .iter()
                .find(|next| next.level <= heading.level)
                .map_or(rows, |next| next.row);
            hidden.extend(heading.row..end);
        }
        for (row, tags) in thock_sync_core::note_tags(note) {
            if tags
                .iter()
                .any(|found| thock_sync_core::tag_matches(&found.tag, HEALTH_TAG))
            {
                hidden.insert(row);
            }
        }
        hidden
    }

    /// `note` without what the wall removes; every other line is kept byte
    /// for byte, line endings included.
    pub fn note(note: &str) -> String {
        let hidden = Self::hidden_rows(note);
        if hidden.is_empty() {
            return note.to_string();
        }
        note.split_inclusive('\n')
            .enumerate()
            .filter(|(row, _)| !hidden.contains(row))
            .map(|(_, line)| line)
            .collect()
    }
}

/// Whether a line of free text carries `#health` or a tag below it, read
/// alone. Only for text with no place in a note yet (a line an agent sends);
/// a line the tag index found is judged by the index's own tags, because the
/// same text read out of its note can parse differently.
pub fn carries_health_tag(line: &str) -> bool {
    thock_sync_core::line_tags(line)
        .iter()
        .any(|found| thock_sync_core::tag_matches(&found.tag, HEALTH_TAG))
}

/// A harness name as the desk records it: lowercase ASCII letters, digits
/// and dashes, never empty, never long. Anything else came from a header
/// and is untrusted.
pub fn sanitize_harness(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for character in raw.trim().chars().take(60) {
        let lower = character.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "agent".to_string()
    } else {
        out.chars().take(40).collect()
    }
}

/// Words a do-not-keep line is written with rather than about: "Anything
/// about my salary" names one topic. Short on purpose; a line that is
/// nothing but these keeps its words anyway, so a rule is never lost.
const STOP_WORDS: &[&str] = &[
    "about",
    "after",
    "again",
    "also",
    "anything",
    "around",
    "before",
    "between",
    "could",
    "during",
    "else",
    "ever",
    "every",
    "everything",
    "from",
    "have",
    "into",
    "just",
    "keep",
    "kept",
    "like",
    "mine",
    "more",
    "most",
    "much",
    "never",
    "none",
    "nothing",
    "only",
    "other",
    "ours",
    "over",
    "please",
    "same",
    "should",
    "some",
    "something",
    "such",
    "than",
    "that",
    "their",
    "theirs",
    "them",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "things",
    "this",
    "thock",
    "those",
    "through",
    "under",
    "until",
    "upon",
    "very",
    "want",
    "what",
    "whatever",
    "when",
    "where",
    "which",
    "while",
    "with",
    "without",
    "would",
    "your",
    "yours",
];

/// The topic words of four letters or more under `## What Thock should not
/// keep` in `profile.md`, lowercased and deduplicated (§9.2), minus the
/// `STOP_WORDS` a line is phrased with. Empty when the section is missing.
pub fn forbidden_topics(profile: &str) -> Vec<String> {
    let mut topics: Vec<String> = Vec::new();
    let mut inside = false;
    for line in profile.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix('#') {
            let text = heading.trim_start_matches('#').trim();
            inside = text.eq_ignore_ascii_case(FORBIDDEN_HEADING)
                || text
                    .trim_start_matches(['*', '_'])
                    .trim_end_matches(['*', '_'])
                    .eq_ignore_ascii_case(FORBIDDEN_HEADING);
            continue;
        }
        if !inside {
            continue;
        }
        let body = trimmed
            .trim_start_matches(['-', '*', '+'])
            .trim_start_matches("[ ]")
            .trim_start_matches("[x]")
            .trim();
        let long_words: Vec<String> = words(body)
            .into_iter()
            .filter(|word| word.chars().count() >= 4)
            .collect();
        let mut kept: Vec<&String> = long_words
            .iter()
            .filter(|word| !STOP_WORDS.contains(&word.as_str()))
            .collect();
        if kept.is_empty() {
            kept = long_words.iter().collect();
        }
        for word in kept {
            if !topics.contains(word) {
                topics.push(word.clone());
            }
        }
    }
    topics
}

/// Lowercased alphanumeric runs.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_lowercase())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterRefusal {
    Empty,
    TooLong,
    Multiline,
    LeadingBullet,
    ForbiddenTopic(String),
    Credential(&'static str),
    /// The line carries `#health` or a tag below it (V59 §10).
    HealthTag,
}

/// A refused fact, with the sentence the agent gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub FilterRefusal);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            FilterRefusal::Empty => write!(f, "the line is empty"),
            FilterRefusal::TooLong => {
                write!(
                    f,
                    "the line is over {FACT_MAX_CHARS} characters; keep it to one fact"
                )
            }
            FilterRefusal::Multiline => write!(f, "one line only; it holds a line break"),
            FilterRefusal::LeadingBullet => {
                write!(
                    f,
                    "write the fact without a leading `- `; the desk adds the bullet"
                )
            }
            FilterRefusal::ForbiddenTopic(_) => {
                write!(f, "that topic is on the person's do-not-keep list")
            }
            FilterRefusal::Credential(kind) => {
                write!(f, "that looks like {kind}; secrets are never kept")
            }
            FilterRefusal::HealthTag => write!(
                f,
                "health lines stay on the desk; a line tagged #health is never written through \
                 the bridge"
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// Applies the shape, credential and forbidden-topic filters (§9.2) and
/// returns the trimmed line that may be written.
pub fn check_fact(text: &str, forbidden: &[String]) -> Result<String, Refusal> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Refusal(FilterRefusal::Empty));
    }
    if trimmed.contains(['\n', '\r']) {
        return Err(Refusal(FilterRefusal::Multiline));
    }
    if trimmed.chars().count() > FACT_MAX_CHARS {
        return Err(Refusal(FilterRefusal::TooLong));
    }
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        return Err(Refusal(FilterRefusal::LeadingBullet));
    }
    if let Some(kind) = looks_like_credential(trimmed) {
        return Err(Refusal(FilterRefusal::Credential(kind)));
    }
    if carries_health_tag(trimmed) {
        return Err(Refusal(FilterRefusal::HealthTag));
    }
    let fact_words = words(trimmed);
    if let Some(topic) = forbidden
        .iter()
        .find(|topic| fact_words.iter().any(|word| word == *topic))
    {
        return Err(Refusal(FilterRefusal::ForbiddenTopic(topic.clone())));
    }
    Ok(trimmed.to_string())
}

/// The credential shapes of §9.2, hand-matched so the library carries no
/// regex engine. `strict` adds the bare runs (32+ hex or base64, 13–19
/// digits, IBANs) that a one-line fact never needs but a harness's memory
/// file is full of (commit SHAs, content hashes; decision 32).
fn credential_shape(text: &str, strict: bool) -> Option<&'static str> {
    let lower = text.to_lowercase();
    for token in text
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'))
    {
        if token.len() < 12 {
            continue;
        }
        if token.starts_with("sk-") || token.starts_with("ghp_") || token.starts_with("AKIA") {
            return Some("an API token");
        }
        if ["xoxa-", "xoxb-", "xoxp-"]
            .iter()
            .any(|prefix| token.starts_with(prefix))
        {
            return Some("an API token");
        }
        if !strict {
            continue;
        }
        if token.len() >= 32 && token.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some("a key");
        }
        if token.len() >= 32
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'))
            && token.chars().any(|c| c.is_ascii_digit())
            && token.chars().any(|c| c.is_ascii_uppercase())
            && token.chars().any(|c| c.is_ascii_lowercase())
        {
            return Some("a key");
        }
        if is_iban(token) {
            return Some("an account number");
        }
    }
    for keyword in [
        "password", "passwd", "secret", "token", "api_key", "api-key", "api key", "apikey",
    ] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(keyword) {
            let after = &lower[from + found + keyword.len()..];
            if after.trim_start().starts_with([':', '=']) {
                return Some("a secret");
            }
            from += found + keyword.len();
        }
    }
    if strict && has_long_digit_run(text) {
        return Some("an account or card number");
    }
    None
}

fn looks_like_credential(text: &str) -> Option<&'static str> {
    credential_shape(text, true)
}

/// 13 to 19 digits, allowing the single spaces or dashes card numbers are
/// written with.
fn has_long_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    let mut previous_was_separator = false;
    for character in text.chars() {
        if character.is_ascii_digit() {
            digits += 1;
            previous_was_separator = false;
        } else if matches!(character, ' ' | '-') && digits > 0 && !previous_was_separator {
            previous_was_separator = true;
        } else {
            if (13..=19).contains(&digits) {
                return true;
            }
            digits = 0;
            previous_was_separator = false;
        }
    }
    (13..=19).contains(&digits)
}

fn is_iban(token: &str) -> bool {
    let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let bytes = token.as_bytes();
    (15..=34).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes[1].is_ascii_uppercase()
        && bytes[2].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && bytes[4..].iter().all(|b| b.is_ascii_alphanumeric())
        && bytes[4..].iter().any(|b| b.is_ascii_digit())
}

/// The first line of a whole file that the vault must not keep (M5a): a
/// credential shape or a do-not-keep topic. Mirrored harness memory goes
/// through this before it lands under `memory/agents/`.
pub fn find_unkeepable(text: &str, forbidden: &[String]) -> Option<String> {
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(kind) = credential_shape(trimmed, false) {
            return Some(format!("line {} looks like {kind}", index + 1));
        }
        let line_words = words(trimmed);
        if let Some(topic) = forbidden
            .iter()
            .find(|topic| line_words.iter().any(|word| word == *topic))
        {
            return Some(format!(
                "line {} touches a topic on the person's do-not-keep list ({topic})",
                index + 1
            ));
        }
    }
    None
}

/// The inbox line a `remember` lands as (§6.3):
/// `- 2026-11-04 · Prefers PR titles in the imperative · via claude-code@robin`.
pub fn inbox_line(date: NaiveDate, fact: &str, identity: &ClientIdentity) -> String {
    format!(
        "- {date}{SEPARATOR}{}{VIA_MARKER}{}",
        fact.trim(),
        identity.label()
    )
}

/// An inbox line taken apart, for Reflect's provenance and the tests that
/// pin what the skill tells an agent to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxLine {
    pub date: NaiveDate,
    pub fact: String,
    pub via: Option<ClientIdentity>,
}

pub fn parse_inbox_line(line: &str) -> Option<InboxLine> {
    let body = line.trim().strip_prefix("- ")?;
    let (date, rest) = body.split_once(SEPARATOR)?;
    let date = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()?;
    let (fact, via) = match rest.rsplit_once(VIA_MARKER) {
        Some((fact, via)) => {
            let (harness, host) = via.trim().split_once('@')?;
            (
                fact,
                Some(ClientIdentity {
                    harness: harness.to_string(),
                    host: host.to_string(),
                }),
            )
        }
        None => (rest, None),
    };
    Some(InboxLine {
        date,
        fact: fact.trim().to_string(),
        via,
    })
}

/// The daily-note line a `note_today` lands as (§6.4):
/// `- claude-code@robin · Shipped the PR.`
pub fn today_line(identity: &ClientIdentity, line: &str) -> String {
    format!("- {}{SEPARATOR}{}", identity.label(), line.trim())
}

pub fn parse_today_line(line: &str) -> Option<(ClientIdentity, String)> {
    let body = line.trim().strip_prefix("- ")?;
    let (who, text) = body.split_once(SEPARATOR)?;
    let (harness, host) = who.trim().split_once('@')?;
    Some((
        ClientIdentity {
            harness: harness.to_string(),
            host: host.to_string(),
        },
        text.trim().to_string(),
    ))
}

/// The sync-core write that appends one inbox line at the end of
/// `memory/inbox.md`, creating the file when it is missing.
pub fn inbox_write(client_id: &str, line: &str) -> Write {
    Write::new(
        client_id,
        INBOX_PATH,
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

/// The sync-core write that appends lines under the agents section of a
/// daily note (§6.4), and whether it adds that section. `note` is the
/// note's text, or the daily template it will be created from. A missing
/// section goes at the very end of the note, after every other section:
/// the shared missing-heading rule would put it before the next level-1
/// heading, which in a daily note is the middle of the day.
pub fn today_write(
    client_id: &str,
    note_path: &str,
    heading: &str,
    lines: &[String],
    note: Option<&str>,
) -> (Write, bool) {
    let heading = Heading::new(heading.trim());
    let under_heading = Write::new(
        client_id,
        note_path,
        Operation::Append {
            heading: Some(heading.clone()),
            lines: lines.to_vec(),
            placement: Placement::End,
            blank_line_before: false,
            create_from_template: true,
            after: None,
        },
    );
    let section_missing = apply(Some(note.unwrap_or_default()), &under_heading, None).outcome
        == Outcome::SectionAdded;
    if !section_missing {
        return (under_heading, false);
    }
    let mut section = vec![format!("## {}", heading.text), String::new()];
    section.extend_from_slice(lines);
    let at_end = Write::new(
        client_id,
        note_path,
        Operation::Append {
            heading: None,
            lines: section,
            placement: Placement::End,
            blank_line_before: true,
            create_from_template: true,
            after: None,
        },
    );
    (at_end, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use thock_sync_core::{Outcome, apply};

    fn identity() -> ClientIdentity {
        ClientIdentity::new("claude-code", "robin")
    }

    #[test]
    fn vault_paths_are_relative_and_never_hidden() {
        for ok in ["daily/2026-11-03.md", "notes/Café & ideas.md", "a/b/c.md"] {
            assert_eq!(validate_vault_path(ok), Ok(()), "{ok}");
        }
        let cases = [
            ("", PathError::Empty),
            ("   ", PathError::Empty),
            ("/etc/passwd", PathError::Absolute),
            ("C:\\x.md", PathError::Absolute),
            ("../x.md", PathError::Traversal),
            ("daily/../../x.md", PathError::Traversal),
            (".thock/config.toml", PathError::Hidden),
            (".claude/skills/x.md", PathError::Hidden),
            ("memory/.hidden/x.md", PathError::Hidden),
            ("daily//x.md", PathError::EmptyComponent),
            ("daily/", PathError::EmptyComponent),
        ];
        for (path, error) in cases {
            assert_eq!(validate_vault_path(path), Err(error), "{path:?}");
        }
    }

    #[test]
    fn forbidden_topics_come_from_the_profile_section() {
        let profile = "# Diego\n\n## What Thock may pull in\n- [x] Calendar\n\n\
                       ## What Thock should not keep\n- My salary and anything about pay\n\
                       - the divorce\n\n## Areas\n- Health\n";
        assert_eq!(forbidden_topics(profile), vec!["salary", "divorce"]);
        // A line that is nothing but stop words keeps them: the rule is the
        // person's, not ours to lose.
        let only_stop_words = "## What Thock should not keep\n- anything about them\n";
        assert_eq!(
            forbidden_topics(only_stop_words),
            vec!["anything", "about", "them"]
        );
        assert!(forbidden_topics("# Nothing here\n").is_empty());
    }

    #[derive(Deserialize)]
    struct FilterCase {
        text: String,
        refused: bool,
        #[serde(default)]
        why: String,
    }

    #[test]
    fn filter_fixtures() {
        let raw = include_str!("fixtures/filters/cases.json");
        let cases: Vec<FilterCase> = serde_json::from_str(raw).unwrap();
        let forbidden = vec!["salary".to_string(), "divorce".to_string()];
        assert!(cases.len() > 10);
        for case in cases {
            let result = check_fact(&case.text, &forbidden);
            assert_eq!(
                result.is_err(),
                case.refused,
                "{:?} ({}) -> {result:?}",
                case.text,
                case.why
            );
        }
    }

    #[test]
    fn refusals_explain_themselves() {
        let forbidden = vec!["salary".to_string()];
        let long = "x".repeat(FACT_MAX_CHARS + 1);
        assert_eq!(
            check_fact(&long, &forbidden).unwrap_err().to_string(),
            format!("the line is over {FACT_MAX_CHARS} characters; keep it to one fact")
        );
        assert_eq!(
            check_fact("a\nb", &forbidden).unwrap_err().to_string(),
            "one line only; it holds a line break"
        );
        assert_eq!(
            check_fact("- a bullet", &forbidden)
                .unwrap_err()
                .to_string(),
            "write the fact without a leading `- `; the desk adds the bullet"
        );
        assert_eq!(
            check_fact("Their SALARY went up", &forbidden)
                .unwrap_err()
                .to_string(),
            "that topic is on the person's do-not-keep list"
        );
        assert_eq!(
            check_fact("  Likes short PRs  ", &forbidden).unwrap(),
            "Likes short PRs"
        );
    }

    #[test]
    fn the_inbox_line_round_trips() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 4).unwrap();
        let line = inbox_line(date, "Prefers PR titles in the imperative", &identity());
        assert_eq!(
            line,
            "- 2026-11-04 · Prefers PR titles in the imperative · via claude-code@robin"
        );
        assert_eq!(
            parse_inbox_line(&line).unwrap(),
            InboxLine {
                date,
                fact: "Prefers PR titles in the imperative".into(),
                via: Some(identity()),
            }
        );
        let plain = parse_inbox_line("- 2026-09-15 · Rui invoices monthly.").unwrap();
        assert_eq!(plain.via, None);
        assert_eq!(plain.fact, "Rui invoices monthly.");
        assert!(parse_inbox_line("Rui invoices monthly.").is_none());
    }

    #[test]
    fn the_today_line_round_trips() {
        let line = today_line(&identity(), "Shipped the PR (#184); CI green.");
        assert_eq!(
            line,
            "- claude-code@robin · Shipped the PR (#184); CI green."
        );
        assert_eq!(
            parse_today_line(&line).unwrap(),
            (identity(), "Shipped the PR (#184); CI green.".to_string())
        );
    }

    #[test]
    fn the_writes_apply_as_appends() {
        let write = inbox_write("bridge", "- 2026-11-04 · A fact · via codex@hp");
        let applied = apply(Some("# Noted\n\n_explainer_\n"), &write, None);
        assert_eq!(applied.outcome, Outcome::Applied);
        assert!(
            applied
                .text
                .ends_with("- 2026-11-04 · A fact · via codex@hp\n")
        );
        assert!(applied.text.starts_with("# Noted\n\n_explainer_\n"));
        let again = apply(Some(&applied.text), &write, None);
        assert_eq!(
            again.outcome,
            Outcome::Noop,
            "the same line is not written twice"
        );

        let lines = vec![today_line(&identity(), "Shipped it.")];
        let today = |note: Option<&str>| {
            today_write(
                "bridge",
                "daily/2026-11-04.md",
                "From your agents",
                &lines,
                note,
            )
        };
        let template = "# Wednesday\n\n## Notes\n";
        let (write, adds_section) = today(Some(template));
        assert!(adds_section);
        let created = apply(None, &write, Some(template));
        assert_eq!(created.outcome, Outcome::Created);
        assert_eq!(
            created.text,
            "# Wednesday\n\n## Notes\n\n## From your agents\n\n- claude-code@robin · Shipped it.\n"
        );
        let existing = "# Wednesday\n\n## From your agents\n\n- codex@hp · Earlier.\n";
        let (write, adds_section) = today(Some(existing));
        assert!(!adds_section);
        let appended = apply(Some(existing), &write, None);
        assert_eq!(appended.outcome, Outcome::Applied);
        assert!(
            appended
                .text
                .contains("- codex@hp · Earlier.\n- claude-code@robin · Shipped it.\n")
        );
    }

    #[test]
    fn a_missing_agents_section_goes_at_the_end_of_the_day() {
        let note = "# Journal\n___\nSlept well.\n\n# Day planner\n- 09:00 Standup\n\n\
                    ## Reminders\n- [ ] Call the bank\n\n## Calendar\n- 10:00 Review\n";
        let lines = vec![today_line(&identity(), "Shipped it.")];
        let (write, adds_section) = today_write(
            "bridge",
            "daily/20261109_Nov-Mon.md",
            "From your agents",
            &lines,
            Some(note),
        );
        assert!(adds_section);
        let added = apply(Some(note), &write, None);
        assert_eq!(added.outcome, Outcome::Applied);
        assert_eq!(
            added.text,
            format!("{note}\n## From your agents\n\n- claude-code@robin · Shipped it.\n")
        );

        let (write, adds_section) = today_write(
            "bridge",
            "daily/20261109_Nov-Mon.md",
            "From your agents",
            &[today_line(&identity(), "Then this.")],
            Some(&added.text),
        );
        assert!(!adds_section);
        let appended = apply(Some(&added.text), &write, None);
        assert!(
            appended
                .text
                .ends_with("- claude-code@robin · Shipped it.\n- claude-code@robin · Then this.\n")
        );
    }

    #[test]
    fn whole_files_are_scanned_line_by_line() {
        let forbidden = vec!["salary".to_string()];
        assert_eq!(
            find_unkeepable("# Memory\n- cmake 3.31 on robin\n", &forbidden),
            None
        );
        assert_eq!(
            find_unkeepable(
                "# Memory\n\n- token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef12\n",
                &forbidden
            )
            .as_deref(),
            Some("line 3 looks like an API token")
        );
        assert_eq!(
            find_unkeepable("- Their salary is private\n", &forbidden).as_deref(),
            Some("line 1 touches a topic on the person's do-not-keep list (salary)")
        );
        // A memory file is full of hashes and ids; only prefixed tokens and
        // `password:`-style lines refuse a whole file.
        assert_eq!(
            find_unkeepable(
                "- fixed in 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b\n- order 1234567890123\n",
                &forbidden
            ),
            None
        );
        assert_eq!(
            find_unkeepable("password: hunter2\n", &forbidden).as_deref(),
            Some("line 1 looks like a secret")
        );
    }

    #[test]
    fn harness_names_are_sanitized() {
        assert_eq!(sanitize_harness("Claude Code"), "claude-code");
        assert_eq!(sanitize_harness("  codex_cli  "), "codex-cli");
        assert_eq!(sanitize_harness("!!!"), "agent");
        assert_eq!(sanitize_harness(""), "agent");
        assert!(sanitize_harness(&"a".repeat(100)).len() <= 40);
    }

    #[test]
    fn health_tags_never_cross_the_bridge() {
        for refused in ["health", "#Health", " health/alcohol ", "HEALTH/x/y"] {
            assert!(
                check_tag_query(refused)
                    .unwrap_err()
                    .starts_with("health lines stay on the desk"),
                "{refused}"
            );
        }
        for not_a_tag in ["", "#", "health/", "two words", "123"] {
            assert!(
                check_tag_query(not_a_tag)
                    .unwrap_err()
                    .contains("is not a tag"),
                "{not_a_tag}"
            );
        }
        assert_eq!(check_tag_query("#Healthy").unwrap(), "healthy");
        assert_eq!(check_tag_query("garden/pests").unwrap(), "garden/pests");
        assert_eq!(check_tag_query("work/health").unwrap(), "work/health");
        assert!(carries_health_tag("- standup #work #health/sleep"));
        assert!(!carries_health_tag("- standup #work/health `#health`"));
        assert_eq!(
            check_fact("Slept badly #health/sleep", &[]),
            Err(Refusal(FilterRefusal::HealthTag))
        );
        assert!(check_fact("Works on #work/health", &[]).is_ok());
    }

    #[test]
    fn the_wall_hides_health_paths() {
        for hidden in [
            "health/check-in.md",
            "health/timeline/2026-12.md",
            "Health/exams/lab.pdf",
            "routines/health/conventions.md",
            "routines/health",
            "./health/log/2026-12.md",
        ] {
            assert!(HealthWall::hides_path(hidden), "{hidden}");
        }
        for shown in [
            "healthy/notes.md",
            "daily/health.md",
            "routines/healthcare/routine.toml",
            "projects/health/plan.md",
        ] {
            assert!(!HealthWall::hides_path(shown), "{shown}");
        }
        assert!(HealthWall::hides_routine("health"));
        assert!(!HealthWall::hides_routine("timeline"));
        assert!(HealthWall::hides_tags(&[
            "garden".into(),
            "health/sleep".into()
        ]));
        assert!(!HealthWall::hides_tags(&["work/health".into()]));
    }

    #[test]
    fn the_wall_removes_health_sections_and_lines() {
        let note = "# Fri\n\n## Journal\n\n- wine #health/alcohol\n- ran 5k\n- item\n  # aside #garden #health/sleep\n<!-- a\n` --> #garden #health `\n- `#health` in code\n\n## Health\n\n- Check-in: headache\n\n### Later\n\n- asked\n\n## Planner\n\n- 09:00 call\n\n```\n## Health\nfenced, kept\n```\n\n# Daily Closure\n\n## Health tags\n- \"wine\" `#health/alcohol`\n\n## Suggestions\n- sleep\n";
        assert_eq!(
            HealthWall::note(note),
            "# Fri\n\n## Journal\n\n- ran 5k\n- item\n<!-- a\n- `#health` in code\n\n## Planner\n\n- 09:00 call\n\n```\n## Health\nfenced, kept\n```\n\n# Daily Closure\n\n## Suggestions\n- sleep\n"
        );
        // Decorated headings and other levels count; a section runs to the
        // next heading of its level or higher.
        assert_eq!(
            HealthWall::note("# W\n### 🩺 Health:\n- a\n#### Sub\n- b\n### Next\n- c"),
            "# W\n### Next\n- c"
        );
        // Untouched notes come back byte for byte, line endings included.
        let crlf = "# T\r\n- a #health\r\n- b\r\n";
        assert_eq!(HealthWall::note(crlf), "# T\r\n- b\r\n");
        assert_eq!(HealthWall::note("plain\nnote"), "plain\nnote");
        assert_eq!(HealthWall::note("last #health"), "");
    }
}
