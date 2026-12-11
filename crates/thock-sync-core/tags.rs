//! Tags (spec `thock/specs/v59-health-routine.md` §5.1): `#name` with
//! optional `/sub` segments, where a tag counts in a note, and the date a
//! tagged line belongs to. The desk's tag index and the phone read tags
//! through these, so both see the same lines.
//!
//! Byte ranges are UTF-8 offsets into the line they were read from. Line
//! indexes count from 0 over the note split on `\n`.

use std::ops::Range;

use chrono::NaiveDate;

use crate::markdown::{Document, strip_checkbox, strip_list_marker};
use crate::reminder::{
    DailyNotes, parse_iso_date, scan_inline, trailing_comments_start, writable_end,
};

/// One tag on a line: its lowercase name, and the source range from the `#`
/// through its last character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTag {
    pub tag: String,
    pub range: Range<usize>,
}

/// A line of a note that carries at least one tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedLine {
    /// The line's index in the note, counting from 0.
    pub line: usize,
    /// The line's tags, lowercase, each once, in the order they first appear.
    pub tags: Vec<String>,
    /// The nearest heading above the line, as written without its `#`s.
    pub heading: Option<String>,
    /// The line without its trailing HTML comments, trimmed.
    pub text: String,
    /// The day the line belongs to, when the note says (§5.3): the daily
    /// note's day, else a date opening the line, else the front matter's
    /// `date:`. `None` leaves it to the caller, who uses the file's
    /// modification day.
    pub date: Option<NaiveDate>,
}

/// The tags on a single line read out of context: as if it were the whole
/// note, so a heading, a fence delimiter or a front-matter line has none.
pub fn line_tags(line: &str) -> Vec<LineTag> {
    let document = Document::split(line);
    scan_note(&document)
        .into_iter()
        .find(|found| found.line == 0)
        .map(|found| found.tags)
        .unwrap_or_default()
}

/// Every tag in `text` read as one note, by line index: what the editor
/// colours, so it agrees with the index across lines (comments, fences).
pub fn note_tags(text: &str) -> Vec<(usize, Vec<LineTag>)> {
    scan_note(&Document::split(text))
        .into_iter()
        .map(|found| (found.line, found.tags))
        .collect()
}

/// Every tagged line of the note at the vault-relative `path`, top to bottom.
/// Headings, fenced code, front matter and HTML comments carry no tags.
pub fn parse_note_tags(text: &str, path: &str, daily: &DailyNotes) -> Vec<TaggedLine> {
    let document = Document::split(text);
    let note_date = daily.day_of(path);
    let front_matter = front_matter_date(text);
    scan_note(&document)
        .into_iter()
        .map(|found| {
            let line = document
                .lines
                .get(found.line)
                .map_or("", |line| line.text.as_str());
            let mut names: Vec<String> = Vec::with_capacity(found.tags.len());
            for tag in found.tags {
                if !names.contains(&tag.tag) {
                    names.push(tag.tag);
                }
            }
            TaggedLine {
                line: found.line,
                tags: names,
                heading: found.heading,
                text: tagged_text(line),
                date: note_date.or_else(|| line_date(line)).or(front_matter),
            }
        })
        .collect()
}

struct ScannedLine {
    line: usize,
    tags: Vec<LineTag>,
    heading: Option<String>,
}

fn scan_note(document: &Document) -> Vec<ScannedLine> {
    let protected = document.protected();
    let headings = document.headings();
    let mut headings_ahead = headings.iter().peekable();
    let mut heading: Option<&str> = None;
    let mut in_comment = false;
    let mut scanned = Vec::new();
    for (index, line) in document.lines.iter().enumerate() {
        if protected.get(index).copied().unwrap_or(false) {
            continue;
        }
        let starts_in_comment = in_comment;
        let (tags, comment_open) = scan_line(&line.text, in_comment);
        in_comment = comment_open;
        let is_heading = headings_ahead
            .peek()
            .is_some_and(|next| next.index == index);
        if is_heading {
            headings_ahead.next();
        }
        // A heading line carries no tags, but a comment it opens or closes
        // still counts; one that begins inside a comment is comment text,
        // not a heading.
        if is_heading && !starts_in_comment {
            heading = headings
                .iter()
                .find(|found| found.index == index)
                .map(|found| found.text.as_str());
            continue;
        }
        if !tags.is_empty() {
            scanned.push(ScannedLine {
                line: index,
                tags,
                heading: heading.map(str::to_string),
            });
        }
    }
    scanned
}

/// `line` without its trailing HTML comments (and any comment it leaves
/// open), trimmed: how a tagged line is shown and returned.
pub fn tagged_text(line: &str) -> String {
    let writable = &line[..writable_end(line)];
    writable[..trailing_comments_start(writable)]
        .trim()
        .to_string()
}

/// A `YYYY-MM-DD` at the start of the line's text, after its indentation,
/// list marker and checkbox, followed by the end of the line or a character
/// that is neither a letter, a digit nor `-`.
pub fn line_date(line: &str) -> Option<NaiveDate> {
    let text = strip_checkbox(strip_list_marker(line.trim_start()));
    let date = parse_iso_date(text.get(..10)?)?;
    match text.get(10..)?.chars().next() {
        Some(next) if next.is_alphanumeric() || next == '-' => None,
        _ => Some(date),
    }
}

/// The `date:` key of the note's front matter, read as `YYYY-MM-DD`, quoted
/// or not, and possibly followed by a time (`2026-10-14T09:30`).
pub fn front_matter_date(text: &str) -> Option<NaiveDate> {
    let document = Document::split(text);
    let protected = document.protected();
    if document.lines.first()?.text != "---" || !protected.first().copied().unwrap_or(false) {
        return None;
    }
    for line in document.lines.iter().skip(1) {
        if line.text == "---" || line.text == "..." {
            return None;
        }
        let Some((key, value)) = line.text.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("date") {
            continue;
        }
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        let date = parse_iso_date(value.get(..10)?)?;
        return match value.get(10..)?.chars().next() {
            None | Some('T') | Some(' ') => Some(date),
            Some(_) => None,
        };
    }
    None
}

/// The tag a person or an agent names, as stored: one leading `#` optional,
/// lowercased, and it must be a whole tag (`health`, `#Health/Alcohol`).
/// `None` when it is not one.
pub fn normalize_tag(text: &str) -> Option<String> {
    let text = text.trim();
    let body = text.strip_prefix('#').unwrap_or(text);
    (tag_length(body) == body.len() && !body.is_empty()).then(|| body.to_lowercase())
}

/// Whether the stored `tag` answers `query` (both normalized): the same tag,
/// or one below it on whole segments. `health/alcohol` answers `health`;
/// `healthy` does not.
pub fn tag_matches(tag: &str, query: &str) -> bool {
    tag == query
        || tag
            .strip_prefix(query)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The tags on one line and whether an HTML comment is still open at its end.
fn scan_line(line: &str, in_comment: bool) -> (Vec<LineTag>, bool) {
    let scan = scan_inline(line, in_comment);
    let mut excluded = scan.excluded;
    excluded.extend(link_ranges(line));
    excluded.extend(url_ranges(line));
    let mut tags = Vec::new();
    let mut previous: Option<char> = None;
    let mut skip_until = 0;
    for (offset, character) in line.char_indices() {
        let before = previous.replace(character);
        if offset < skip_until || character != '#' {
            continue;
        }
        if !before.is_none_or(|before| before.is_whitespace() || before == '(') {
            continue;
        }
        if excluded.iter().any(|range| range.contains(&offset)) {
            continue;
        }
        let body = &line[offset + 1..];
        let length = tag_length(body);
        if length == 0 {
            continue;
        }
        let end = offset + 1 + length;
        tags.push(LineTag {
            tag: body[..length].to_lowercase(),
            range: offset..end,
        });
        skip_until = end;
    }
    (tags, scan.comment_open)
}

/// The byte length of the tag at the start of `text` (after its `#`): a
/// segment, then any number of `/segment`. Zero when there is none.
fn tag_length(text: &str) -> usize {
    let mut length = segment_length(text);
    if length == 0 {
        return 0;
    }
    while let Some(rest) = text[length..].strip_prefix('/') {
        let segment = segment_length(rest);
        if segment == 0 {
            break;
        }
        length += 1 + segment;
    }
    length
}

/// A letter, then letters, digits, `-` or `_`.
fn segment_length(text: &str) -> usize {
    let mut characters = text.char_indices();
    match characters.next() {
        Some((_, first)) if first.is_alphabetic() => {}
        _ => return 0,
    }
    characters
        .find(|(_, character)| {
            !(character.is_alphanumeric() || *character == '-' || *character == '_')
        })
        .map_or(text.len(), |(offset, _)| offset)
}

/// Where a link points: an inline link's `(destination)`, a `[[wikilink]]`'s
/// inside, and a reference definition's destination.
fn link_ranges(line: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut search = 0;
    while let Some(found) = line.get(search..).and_then(|rest| rest.find("](")) {
        let start = search + found + 2;
        let mut depth = 1usize;
        let mut end = line.len();
        for (offset, character) in line[start..].char_indices() {
            match character {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = start + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        ranges.push(start..end);
        search = end.max(start);
    }
    let mut search = 0;
    while let Some(found) = line.get(search..).and_then(|rest| rest.find("[[")) {
        let start = search + found + 2;
        let Some(close) = line[start..].find("]]") else {
            break;
        };
        ranges.push(start..start + close);
        search = start + close + 2;
    }
    if let Some(destination) = reference_destination(line) {
        ranges.push(destination);
    }
    ranges
}

/// The destination of a link reference definition, `[label]: destination`:
/// at most three spaces of indent, a label with no brackets that is not a
/// footnote (`[^1]`), the colon right after it, and the destination up to
/// the next whitespace. The rest of the line stays text.
fn reference_destination(line: &str) -> Option<Range<usize>> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let label_and_rest = trimmed.strip_prefix('[')?;
    let close = label_and_rest.find(']')?;
    let label = &label_and_rest[..close];
    if label.trim().is_empty() || label.contains('[') || label.starts_with('^') {
        return None;
    }
    let after = label_and_rest[close + 1..].strip_prefix(':')?;
    let spaces = after.len() - after.trim_start().len();
    let start = indent + 1 + close + 2 + spaces;
    let length = line[start..]
        .find(char::is_whitespace)
        .unwrap_or(line.len() - start);
    (length > 0).then(|| start..start + length)
}

/// Bare URLs (`scheme://…` up to whitespace or `>`), so a fragment such as
/// `https://example.com/ #top`'s neighbours stay text but `…/#/route` and
/// `…?q=1&x=#a` never become tags.
fn url_ranges(line: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut search = 0;
    while let Some(found) = line.get(search..).and_then(|rest| rest.find("://")) {
        let separator = search + found;
        let scheme_start = line[..separator]
            .char_indices()
            .rev()
            .take_while(|(_, character)| {
                character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-')
            })
            .last()
            .map_or(separator, |(offset, _)| offset);
        let end = line[separator..]
            .char_indices()
            .find(|(_, character)| character.is_whitespace() || *character == '>')
            .map_or(line.len(), |(offset, _)| separator + offset);
        if scheme_start < separator {
            ranges.push(scheme_start..end);
        }
        search = end.max(separator + 3);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(line: &str) -> Vec<String> {
        line_tags(line).into_iter().map(|found| found.tag).collect()
    }

    #[test]
    fn a_tag_needs_a_letter_and_a_boundary() {
        assert_eq!(tags("#health"), ["health"]);
        assert_eq!(tags("- ate late (#health/late-meal)"), ["health/late-meal"]);
        assert!(tags("a#b").is_empty());
        assert!(tags("#123").is_empty());
        assert!(tags("##").is_empty());
        assert!(tags("see https://example.com/#health").is_empty());
        assert!(tags("[top](#health)").is_empty());
        assert!(tags("`#health`").is_empty());
        assert!(tags("# Health #tag").is_empty());
    }

    #[test]
    fn tag_ranges_cover_the_hash() {
        let found = line_tags("wine #Health/Alcohol.");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].tag, "health/alcohol");
        assert_eq!(found[0].range, 5..20);
    }

    #[test]
    fn a_comment_spanning_lines_hides_its_tags() {
        let note = "a <!-- open\n#hidden\nclose --> #shown\n";
        let found = parse_note_tags(note, "notes/a.md", &DailyNotes::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[0].tags, ["shown"]);
    }

    #[test]
    fn queries_match_whole_segments() {
        assert_eq!(normalize_tag("#Health"), Some("health".into()));
        assert_eq!(normalize_tag("health/"), None);
        assert!(tag_matches("health/alcohol", "health"));
        assert!(!tag_matches("healthy", "health"));
    }
}
