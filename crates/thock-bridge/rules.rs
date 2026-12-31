//! The rules every bridge write obeys (spec §9.1–§9.2, §6.3–§6.4): which
//! paths a tool may touch, which facts are refused, and the exact lines the
//! desk appends on an agent's behalf.

use chrono::NaiveDate;
use thock_sync_core::{
    Heading, Operation, Outcome, Placement, Write, apply, trailing_comments_start,
};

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
/// that refuses it: not a tag at all, or, behind the wall, `health` and every
/// tag below it, whose lines stay on the desk (V59 §5.4, §10).
pub fn check_tag_query(tag: &str, is_walled: bool) -> Result<String, String> {
    let Some(tag) = thock_sync_core::normalize_tag(tag) else {
        return Err(format!(
            "`{}` is not a tag; a tag is a word like `garden` or `garden/pests`",
            tag.trim()
        ));
    };
    if is_walled && thock_sync_core::tag_matches(&tag, HEALTH_TAG) {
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
    /// `health/` or `routines/health/`, compared without case and without
    /// invisible characters (a zero-width joiner spells the same folder on
    /// some file systems).
    pub fn hides_path(path: &str) -> bool {
        let path: String = path
            .trim()
            .chars()
            .filter(|character| !is_invisible(*character))
            .collect::<String>()
            .replace('\\', "/");
        let mut path = path.as_str();
        loop {
            let stripped = path
                .strip_prefix("./")
                .or_else(|| path.strip_prefix("../"))
                .or_else(|| path.strip_prefix('/'));
            match stripped {
                Some(rest) => path = rest,
                None => break,
            }
        }
        let lower = path.to_lowercase();
        WALLED_FOLDERS
            .iter()
            .any(|folder| lower.starts_with(folder) || lower == folder.trim_end_matches('/'))
    }

    /// Whether the whole note is behind the wall: its front matter's `tags`
    /// (or `tag`) names `health` or a tag below it, the way other Markdown
    /// apps mark a note. Such a note answers as missing, like a walled path.
    pub fn hides_note(note: &str) -> bool {
        let mut lines = note.lines().map(str::trim_end);
        if lines.next() != Some("---") {
            return false;
        }
        let mut in_tags = false;
        // Inside a flow list spread over several lines (`tags: [` … `]`).
        let mut in_flow = false;
        let mut values: Vec<String> = Vec::new();
        for line in lines {
            if in_flow {
                let item = line.trim();
                in_flow = !item.contains(']');
                let item = item.trim_end_matches(']').trim_end_matches(',');
                values.extend(item.split([',', ' ']).map(str::to_string));
                continue;
            }
            if line == "---" || line == "..." {
                return values.iter().any(|value| {
                    let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                    thock_sync_core::normalize_tag(value.trim_start_matches('#'))
                        .is_some_and(|tag| thock_sync_core::tag_matches(&tag, HEALTH_TAG))
                });
            }
            if in_tags && let Some(item) = line.trim_start().strip_prefix("- ") {
                values.push(item.to_string());
                continue;
            }
            in_tags = false;
            if line.starts_with([' ', '\t']) {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if matches!(key.trim().to_lowercase().as_str(), "tags" | "tag") {
                let value = value.trim();
                in_flow = value.starts_with('[') && !value.contains(']');
                let value = value.trim_start_matches('[').trim_end_matches(']');
                if value.is_empty() {
                    in_tags = !in_flow;
                } else {
                    values.extend(value.split([',', ' ']).map(str::to_string));
                }
            }
        }
        false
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

    /// The rows of `note` (counting from 0, split on `\n`) the wall removes.
    /// It fails closed: what the Markdown parse can't see (a fence, a
    /// comment, front matter) still counts here.
    ///
    /// - A section starts at any line shaped like a heading (indented,
    ///   quoted, in a list item, setext, inside a fence or a comment) whose
    ///   text reads `Health` or `Health tags`, or that carries a health tag.
    ///   It runs to the next heading the parse recognises at the same or a
    ///   higher level, else to the end of the note.
    /// - A line that carries `#health` (or a tag below it) by the note's
    ///   parse, read alone, or as bare text at a tag boundary, or that links
    ///   into a walled path, is removed with its whole block: the list item
    ///   it belongs to with its continuation lines and children, or its
    ///   paragraph.
    pub fn hidden_rows(note: &str) -> std::collections::BTreeSet<usize> {
        let lines: Vec<&str> = note
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        if Self::hides_note(note) {
            return (0..lines.len()).collect();
        }
        let recognised = thock_sync_core::note_headings(note);
        let mut hidden = std::collections::BTreeSet::new();
        for (row, line) in lines.iter().enumerate() {
            // A tag walls a heading's section only on a heading the parse
            // sees; elsewhere (an indented `# aside`) it walls its line.
            let tag_counts = recognised.iter().any(|heading| heading.row == row);
            let Some(level) = health_heading_level(line, lines.get(row + 1).copied(), tag_counts)
            else {
                continue;
            };
            let end = recognised
                .iter()
                .find(|heading| heading.row > row && heading.level <= level)
                .map_or(lines.len(), |heading| heading.row);
            hidden.extend(row..end.max(row + 1));
        }
        let mut marked: std::collections::BTreeSet<usize> = thock_sync_core::note_tags(note)
            .into_iter()
            .filter(|(_, tags)| {
                tags.iter()
                    .any(|found| thock_sync_core::tag_matches(&found.tag, HEALTH_TAG))
            })
            .map(|(row, _)| row)
            .collect();
        for (row, line) in lines.iter().enumerate() {
            if carries_health_tag(line) || mentions_health_tag(line) || links_into_wall(line) {
                marked.insert(row);
            }
        }
        for row in marked {
            hidden.extend(block_rows(&lines, row));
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

/// Characters that don't show and that some file systems ignore in names.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}' | '\u{034F}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
    )
}

/// The level of a line shaped like a heading that names the Health section
/// or carries a health tag, read liberally. A carriage return alone also
/// separates lines here, so a note with old Mac line endings still walls.
fn health_heading_level(line: &str, next: Option<&str>, tag_counts: bool) -> Option<u8> {
    for segment in line.split('\r') {
        let mut text = segment.trim_start();
        loop {
            if let Some(rest) = text.strip_prefix('>') {
                text = rest.trim_start();
            } else if let Some(rest) = ["- ", "* ", "+ "]
                .iter()
                .find_map(|marker| text.strip_prefix(marker))
            {
                text = rest.trim_start();
            } else {
                break;
            }
        }
        let level = text
            .chars()
            .take_while(|character| *character == '#')
            .count();
        if (1..=6).contains(&level) {
            let rest = &text[level..];
            if rest.starts_with([' ', '\t']) && names_health(rest, tag_counts) {
                return Some(level as u8);
            }
        }
    }
    let underline = next?.trim();
    let setext = !underline.is_empty()
        && (underline.chars().all(|character| character == '=')
            || underline.chars().all(|character| character == '-'));
    (setext && !line.trim().is_empty() && names_health(line, false))
        .then(|| if underline.starts_with('=') { 1 } else { 2 })
}

/// Whether a heading's text reads `Health` or `Health tags`, or, when
/// `tag_counts`, carries a health tag.
fn names_health(text: &str, tag_counts: bool) -> bool {
    let content = &text[..trailing_comments_start(text)];
    let key = thock_sync_core::heading_key(content.trim().trim_end_matches('#'));
    key == "health" || key == "health tags" || (tag_counts && mentions_health_tag(text))
}

/// `#health` at a tag boundary anywhere in the line, whatever the Markdown
/// around it: not after a letter or digit, and followed by the end, `/`, or
/// a character that can't continue a tag.
fn mentions_health_tag(line: &str) -> bool {
    const TAG: &[u8] = b"#health";
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(offset) = line.get(from..).and_then(|rest| rest.find('#')) {
        let at = from + offset;
        from = at + 1;
        let Some(candidate) = bytes.get(at..at + TAG.len()) else {
            break;
        };
        if !candidate.eq_ignore_ascii_case(TAG) {
            continue;
        }
        let before = line[..at].chars().next_back();
        if before.is_some_and(char::is_alphanumeric) {
            continue;
        }
        let after = line[at + TAG.len()..].chars().next();
        if after.is_none_or(|character| {
            character == '/'
                || !(character.is_alphanumeric() || character == '-' || character == '_')
        }) {
            return true;
        }
    }
    false
}

/// A link target as a vault path: percent-escapes decoded, `.` and `..`
/// folded (`daily/../health/x` is `health/x`).
fn normalize_link_target(target: &str) -> String {
    let bytes = target.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| target.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                index += 3;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    let decoded = String::from_utf8_lossy(&decoded).replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    segments.join("/")
}

/// Whether the line links (`[[…]]`, `](…)`, or a reference definition) to a
/// note behind the wall. A link by name alone (`[[medications]]`) isn't
/// resolved here.
fn links_into_wall(line: &str) -> bool {
    let target_hidden = |target: &str| {
        let target = target.split('|').next().unwrap_or_default();
        let target = target.split('#').next().unwrap_or_default();
        let target = target.trim().trim_start_matches('<').trim_end_matches('>');
        !target.is_empty() && HealthWall::hides_path(&normalize_link_target(target))
    };
    let definition = line.trim_start();
    if indent(line) <= 3
        && definition.starts_with('[')
        && let Some(close) = definition.find("]:")
        && let Some(target) = definition[close + 2..].split_whitespace().next()
        && target_hidden(target)
    {
        return true;
    }
    let mut rest = line;
    while let Some(open) = rest.find("[[") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("]]") else {
            break;
        };
        if target_hidden(&after[..close]) {
            return true;
        }
        rest = &after[close + 2..];
    }
    let mut rest = line;
    while let Some(open) = rest.find("](") {
        let after = &rest[open + 2..];
        let close = after.find(')').unwrap_or(after.len());
        let target = after[..close].split_whitespace().next().unwrap_or_default();
        if target_hidden(target) {
            return true;
        }
        rest = &after[close..];
    }
    false
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|character| matches!(character, ' ' | '\t'))
        .map(|character| if character == '\t' { 4 } else { 1 })
        .sum()
}

fn is_item_start(line: &str) -> bool {
    let text = line.trim_start();
    if ["- ", "* ", "+ "]
        .iter()
        .any(|marker| text.starts_with(marker))
        || matches!(text, "-" | "*" | "+")
    {
        return true;
    }
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    (1..=9).contains(&digits)
        && text
            .get(digits..)
            .is_some_and(|rest| rest.starts_with(". ") || rest.starts_with(") "))
}

fn is_heading_line(line: &str) -> bool {
    let text = line.trim_start();
    let level = text
        .chars()
        .take_while(|character| *character == '#')
        .count();
    (1..=6).contains(&level)
        && text
            .get(level..)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// The block a marked line belongs to: back to its list item's first line
/// or its paragraph's, forward through continuation lines and
/// more-indented children (across blank lines in a loose list), up to the
/// next sibling item, blank line, or heading. A heading line is its own
/// block; its section is the heading rule's.
fn block_rows(lines: &[&str], row: usize) -> std::ops::Range<usize> {
    let Some(line) = lines.get(row) else {
        return row..row;
    };
    if is_blank(line) || is_heading_line(line) {
        return row..row + 1;
    }
    let mut start = row;
    while start > 0 && !is_item_start(lines[start]) {
        let previous = lines[start - 1];
        if is_blank(previous) || is_heading_line(previous) {
            break;
        }
        start -= 1;
    }
    // An indented paragraph after a blank line is a later paragraph of a
    // loose list item: the block reaches back to that item's first line.
    if !is_item_start(lines[start]) && indent(lines[start]) > 0 {
        let own = indent(lines[start]);
        let mut index = start;
        while index > 0 {
            index -= 1;
            let line = lines[index];
            if is_blank(line) || (indent(line) >= own && !is_heading_line(line)) {
                continue;
            }
            if is_item_start(line) && indent(line) < own {
                start = index;
            }
            break;
        }
    }
    let item = is_item_start(lines[start]);
    let base = indent(lines[start]);
    let mut end = row + 1;
    while let Some(line) = lines.get(end) {
        if is_blank(line) {
            let next = (end..lines.len()).find(|index| !is_blank(lines[*index]));
            match next {
                Some(next) if item && indent(lines[next]) > base => {
                    end = next;
                    continue;
                }
                _ => break,
            }
        }
        if is_heading_line(line) || (is_item_start(line) && indent(line) <= base) {
            break;
        }
        end += 1;
    }
    start..end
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
    /// The line opens or closes an HTML comment, which would hide the lines
    /// below it from every reader of the note.
    Comment,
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
            FilterRefusal::Comment => write!(
                f,
                "`<!--` and `-->` can't be written through the bridge; a comment hides the lines \
                 below it"
            ),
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
    if trimmed.contains("<!--") || trimmed.contains("-->") {
        return Err(Refusal(FilterRefusal::Comment));
    }
    if carries_health_tag(trimmed) || mentions_health_tag(trimmed) {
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
                check_tag_query(refused, true)
                    .unwrap_err()
                    .starts_with("health lines stay on the desk"),
                "{refused}"
            );
        }
        for not_a_tag in ["", "#", "health/", "two words", "123"] {
            assert!(
                check_tag_query(not_a_tag, true)
                    .unwrap_err()
                    .contains("is not a tag"),
                "{not_a_tag}"
            );
        }
        assert_eq!(check_tag_query("#Healthy", true).unwrap(), "healthy");
        assert_eq!(
            check_tag_query("garden/pests", true).unwrap(),
            "garden/pests"
        );
        assert_eq!(check_tag_query("work/health", true).unwrap(), "work/health");
        // An agent on the desk itself may ask.
        assert_eq!(
            check_tag_query("health/alcohol", false).unwrap(),
            "health/alcohol"
        );
        assert!(check_tag_query("not a tag", false).is_err());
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
        // The wall fails closed: a `## Health` inside a fence and a
        // `#health` inside code are walled too, unlike in the editor and
        // the tag index. Losing a code sample across the bridge costs
        // nothing; the reverse would cost the guarantee.
        assert_eq!(
            HealthWall::note(note),
            "# Fri\n\n## Journal\n\n- ran 5k\n- item\n\n## Planner\n\n- 09:00 call\n\n```\n# Daily Closure\n\n## Suggestions\n- sleep\n"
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

    /// Notes the review used to get health words through; none may survive.
    #[test]
    fn the_wall_fails_closed_where_the_parse_cannot_see() {
        let cases = [
            // An unclosed fence hides everything to the end.
            (
                "## Journal\n\n- pasted:\n```sh\nls\n\n- migraine since noon #health\n\n## Health\n\n- Check-in: headache\n- Note: sumatriptan at 3\n",
                "## Journal\n\n- pasted:\n```sh\nls\n\n\n",
            ),
            (
                "````\ncode\n```\n## Health\n- sumatriptan\n",
                "````\ncode\n```\n",
            ),
            ("~~~\n## Health\n- sumatriptan\n", "~~~\n"),
            // Text taken for front matter.
            (
                "---\ntitle: x\n## Health\n- Check-in: migraine\n---\n# Note\nok\n",
                "---\ntitle: x\n# Note\nok\n",
            ),
            // A comment opened above, on a line an agent could have written.
            (
                "- claude-code@robin · <!--\n\n## Journal\n\n- migraine #health\n",
                "- claude-code@robin · <!--\n\n## Journal\n\n",
            ),
            // Lines right under an item continue it, so `ok` goes with it.
            ("<!--\n- migraine #health\n-->\nok", "<!--\n"),
            // Heading shapes the parse doesn't know.
            (" ## Health\n- migraine\n## Next\nok", "## Next\nok"),
            ("Health\n------\n- migraine\n## Next\n", "## Next\n"),
            ("> ## Health\n> migraine\n\n## Next", "## Next"),
            ("- ## Health\n  migraine\n## Next", "## Next"),
            ("## Health <!--x-->\n- migraine\n", ""),
            // A health tag on a heading walls its section.
            (
                "## Migraine log #health\n- sumatriptan\n## Next\nok\n",
                "## Next\nok\n",
            ),
            // Old Mac line endings: one line to the parse, walled whole.
            ("# T\r- migraine #health\r## Health\rx", ""),
        ];
        for (note, expected) in cases {
            assert_eq!(HealthWall::note(note), expected, "{note:?}");
        }
    }

    #[test]
    fn a_tag_walls_its_whole_list_item_or_paragraph() {
        let cases = [
            (
                "- Had a bad day #health\n  took sumatriptan and slept\n- fine",
                "- fine",
            ),
            ("- Migraine again,\n  slept early #health\n- fine", "- fine"),
            (
                "- Doctor visit #health\n  - prescribed sumatriptan\n- next",
                "- next",
            ),
            (
                "- Doctor #health\n\n  sumatriptan, a loose child\n- next",
                "- next",
            ),
            (
                "Migraine since noon\nand nausea #health\n\nOther",
                "\nOther",
            ),
            // A tag in a later paragraph of a loose item takes the item.
            (
                "- Migraine all day\n\n  took meds, slept #health\n- next",
                "- next",
            ),
            (
                "- one\n- Migraine all day\n\n  more\n\n  took meds #health\n- next",
                "- one\n- next",
            ),
            // A tagged child leaves its parent and siblings.
            (
                "- parent\n  - migraine #health\n  - sibling",
                "- parent\n  - sibling",
            ),
            // An indented `# aside` is a line, not a section.
            (
                "- item\n  # aside #garden #health/sleep\n- next\n\n## Planner\n- call",
                "- item\n- next\n\n## Planner\n- call",
            ),
        ];
        for (note, expected) in cases {
            assert_eq!(HealthWall::note(note), expected, "{note:?}");
        }
    }

    #[test]
    fn a_note_tagged_health_in_its_front_matter_is_walled_whole() {
        for note in [
            "---\ntags: [health, sleep]\n---\n# Migraine diary\n- ok\n",
            "---\ntitle: x\ntags:\n  - work\n  - Health/sleep\n---\nbody\n",
            "---\ntag: \"#health\"\n---\nbody\n",
            "---\ntags: health journal\n---\nbody\n",
            "---\ntags: [\n  work,\n  health\n]\n---\nbody\n",
            "---\ntags: [work,\n  health]\n---\nbody\n",
        ] {
            assert!(HealthWall::hides_note(note), "{note:?}");
            assert_eq!(HealthWall::note(note), "", "{note:?}");
        }
        for note in [
            "---\ntags: [healthy, work/health]\n---\nbody\n",
            "---\ntitle: health\n---\nbody\n",
            "tags: [health]\n",
            "---\ntags: [health]\nno closing line\n",
            "---\ntags: [\n  work\n]\ntitle: health\n---\nbody\n",
        ] {
            assert!(!HealthWall::hides_note(note), "{note:?}");
        }
    }

    #[test]
    fn a_line_that_links_into_the_wall_is_walled() {
        let cases = [
            ("- [[daily/../health/medications]]\n- ok", "- ok"),
            ("- [x](health%2Fmedications.md)\n- ok", "- ok"),
            ("[meds]: health/medications.md\n- ok", "- ok"),
            (
                "- [[medications]] by name is not resolved\n- ok",
                "- [[medications]] by name is not resolved\n- ok",
            ),
            (
                "## Day planner\n- [ ] 09:00 Refill sumatriptan · [[health/medications]] <!--rem:abc-->\n- [ ] 10:00 call",
                "## Day planner\n- [ ] 10:00 call",
            ),
            ("- see [meds](../health/medications.md)\n- ok", "- ok"),
            ("- [[Routines/Health/conventions|how]]\n- ok", "- ok"),
            (
                "- [[healthy/recipes]]\n- [x](health.md)",
                "- [[healthy/recipes]]\n- [x](health.md)",
            ),
        ];
        for (note, expected) in cases {
            assert_eq!(HealthWall::note(note), expected, "{note:?}");
        }
    }

    #[test]
    fn comments_cannot_be_written_through_the_bridge() {
        for line in ["<!--", "a --> b", "x <!-- y -->"] {
            assert_eq!(
                check_fact(line, &[]),
                Err(Refusal(FilterRefusal::Comment)),
                "{line}"
            );
        }
        assert_eq!(
            check_fact("took `#health` notes", &[]),
            Err(Refusal(FilterRefusal::HealthTag))
        );
        assert!(HealthWall::hides_path("he\u{200c}alth/x.md"));
    }
}
