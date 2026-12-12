//! Line-based Markdown scanner for the conceal feature (spec V10 §6). Pure
//! functions over strings — no GPUI, no tree-sitter — so every rule here is
//! unit-testable. Wikilinks are not in the Markdown grammar at all, and the
//! fence tracking needed to leave code blocks alone is a simple line state
//! machine; `markdown_text.rs` is the precedent for this shape of parser.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use thock_sync_core::LineTag;

use crate::reminders::ChipState;

/// What a scanned span means for display. `Marker` and `Rule` become folds;
/// the label/heading kinds become text colours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpanKind {
    /// Syntax characters hidden while the cursor is off the line.
    Marker,
    /// A `___` thematic-break line, drawn as a horizontal rule.
    Rule,
    /// ATX heading text, coloured by level (1–6).
    Heading(u8),
    /// A `[[wikilink]]` label — an internal link.
    WikilinkLabel,
    /// A `[text](dest)` label — an external link.
    LinkLabel,
    /// A task list item's `[ ]` / `[x]` marker, drawn as a checkbox.
    Checkbox(bool),
    /// A ticked task's text after its box, drawn muted so finished work
    /// recedes behind what is still open.
    DoneTask,
    /// The text between a pair of `~~` delimiters, drawn struck through.
    Strikethrough,
    /// The text between a pair of `**` or `__` delimiters, drawn bold.
    Bold,
    /// The text between a pair of `*` or `_` delimiters, drawn italic.
    Italic,
    /// The text inside a `` `code` `` span, drawn in the theme's literal
    /// colour once the backticks are folded away.
    Code,
    /// A list item's `-`, `*` or `+` marker, drawn as a bullet.
    Bullet,
    /// A `> quoted` line, drawn muted so it recedes from the prose around it.
    Quote,
    /// An email note's machinery line (frontmatter fence or sync key),
    /// folded away entirely, trailing newline included (V16 §5.1).
    EmailHidden,
    /// An email note's `link:` frontmatter line, drawn as an "Open in …"
    /// label instead of the raw URL.
    EmailLink,
    /// The `## ` marker of a message header, drawn as a sender dot; `true`
    /// when the message is from the connected account.
    EmailMarker(bool),
    /// A sender name — in a message header or the envelope's `from:` value;
    /// `true` for the connected account's own messages.
    EmailSender(bool),
    /// Muted email chrome: a message header's ` — date` tail and the
    /// envelope's visible frontmatter keys.
    EmailDate,
    /// A quoted-history line (`> …` or its `… wrote:` attribution).
    EmailQuote,
    /// The `!` that opens an image line. Painted in the editor's background
    /// colour rather than folded: the editor drops a block whose row begins
    /// inside a fold, and the picture is a block under this row.
    ImageBang,
    /// An image line's alt text — or, when the alt is empty, the file's stem
    /// inside its path — drawn as an internal link. The picture itself is a
    /// block under the line (V39 §5).
    ImageAlt,
    /// The `](src)` tail of an image line, folded away. `false` once the
    /// editor finds no file behind `src`, so the placeholder can say so.
    ImageTail(bool),
    /// The `src` of an image line, read by the editor to place the picture.
    /// Neither folded nor coloured on its own.
    ImageSource,
    /// A journal entry's leading `HH:MM`, before a ` · ` (V43 §7.3), drawn
    /// in the accent colour; the ` · ` stays visible.
    JournalTime,
    /// A task's leading `HH:MM - HH:MM` or `HH:MM`, as the Day Planner reads
    /// it, folded into a pill that reads `label` (`09:00–11:00`) and is muted
    /// once the task is `done`.
    TaskTime { label: Arc<str>, done: bool },
    /// A reminder token, `(@2026-12-02 14:30)`, folded into a chip that
    /// reads `label` and is drawn for `state` (V45 §8.4).
    Reminder { label: Arc<str>, state: ChipState },
    /// The `- harness@host · ` that opens a line of the agents' section
    /// (V58 §4.3), folded into a pill that reads the host.
    AgentName(Arc<str>),
    /// A line of the agents' section, past its name, drawn muted (V58 §4.3).
    AgentNote,
    /// A `#tag` (V59 §5.1), `#` included, drawn in the muted ink.
    Tag,
}

/// A byte range of the scanned text and how it should display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcealSpan {
    pub range: Range<usize>,
    pub kind: SpanKind,
}

impl ConcealSpan {
    fn new(range: Range<usize>, kind: SpanKind) -> Self {
        Self { range, kind }
    }
}

/// Scans `text` for everything V10 conceals or colours. Spans are ordered by
/// line; `Marker` spans may sit inside a `Heading` span (a link in a heading)
/// but fold spans never overlap each other. A malformed construct produces no
/// spans at all — half-typed text renders exactly as typed (C3).
pub fn conceal_spans(text: &str) -> Vec<ConcealSpan> {
    let mut spans = Vec::new();
    // Tags are read across the whole note, as the tag index reads them, so a
    // `#word` inside a comment that spans lines is never drawn as a tag.
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut tags_by_start: HashMap<usize, Vec<LineTag>> = thock_sync_core::note_tags(text)
        .into_iter()
        .filter_map(|(line, tags)| Some((*line_starts.get(line)?, tags)))
        .collect();
    each_content_line(text, |line_start, line| {
        let tags = tags_by_start.remove(&line_start).unwrap_or_default();
        if is_thematic_break(line) {
            spans.push(ConcealSpan::new(
                line_start..line_start + line.len(),
                SpanKind::Rule,
            ));
            return;
        }
        scan_line(line, line_start, &tags, &mut spans);
    });
    spans
}

/// The agents' section of a note (V58 §4.1): the `##` heading named
/// `heading` and the lines under it, up to the next heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSection {
    /// Where the heading's text starts.
    pub heading: usize,
    /// The list items under the heading.
    pub items: usize,
    /// An `AgentName` and an `AgentNote` for each line written by an agent,
    /// and an `AgentNote` over any other line.
    pub spans: Vec<ConcealSpan>,
}

/// Finds the agents' section in `text`: the first `##` heading whose text is
/// `heading`, ignoring case and surrounding space, outside fences and front
/// matter. `None` when the note has none.
pub fn agent_section(text: &str, heading: &str) -> Option<AgentSection> {
    let wanted = heading.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let mut section: Option<AgentSection> = None;
    let mut ended = false;
    each_content_line(text, |line_start, line| {
        if ended {
            return;
        }
        if let Some((level, _, text_start)) = atx_heading(line) {
            if section.is_some() {
                ended = true;
            } else if level == 2 && line[text_start..].trim().to_lowercase() == wanted {
                section = Some(AgentSection {
                    heading: line_start + text_start,
                    items: 0,
                    spans: Vec::new(),
                });
            }
            return;
        }
        let Some(section) = section.as_mut() else {
            return;
        };
        let content_start = line.len() - line.trim_start().len();
        let content_end = line.trim_end().len();
        if content_start >= content_end {
            return;
        }
        let prefix = list_prefix(line);
        if prefix.is_some() {
            section.items += 1;
        }
        let named = prefix
            .filter(|_| task_checkbox(line).is_none())
            .and_then(|prefix| {
                let name = agent_name(&line[prefix.end..])?;
                Some((prefix, name))
            });
        let note_start = match named {
            Some((prefix, (name_end, host))) => {
                let note_start = prefix.end + name_end;
                section.spans.push(ConcealSpan::new(
                    line_start + prefix.start..line_start + note_start,
                    SpanKind::AgentName(host.into()),
                ));
                note_start
            }
            None => content_start,
        };
        if note_start < content_end {
            section.spans.push(ConcealSpan::new(
                line_start + note_start..line_start + content_end,
                SpanKind::AgentNote,
            ));
        }
    });
    section
}

/// The `harness@host · ` that opens a line `note_today` wrote (V55 §6.4):
/// where it ends in `words`, and the host.
fn agent_name(words: &str) -> Option<(usize, &str)> {
    const SEPARATOR: &str = " · ";
    let name = &words[..words.find(SEPARATOR)?];
    let (_, host) = name.rsplit_once('@')?;
    let host = host.trim();
    if host.is_empty() || name.trim() != name {
        return None;
    }
    Some((name.len() + SEPARATOR.len(), host))
}

/// The well-formed links on a single line, in order, with byte ranges into
/// that line. Honours the inline exclusions `conceal_spans` applies — nothing
/// inside inline code or an HTML comment, and no images or embeds — but not
/// the block ones, since fence and front-matter state belongs to a whole
/// document rather than to a lone line.
pub fn inline_links(line: &str) -> Vec<InlineLink> {
    let excluded = inline_exclusions(line);
    let mut links = Vec::new();
    each_inline_link(line, 0, &excluded, |link| {
        links.push(link);
        true
    });
    links
}

/// The `~~struck~~` runs on a single line, in order, with byte ranges into
/// that line. Honours the same inline exclusions as `inline_links`, and never
/// reads a `~~` that sits inside a link construct as a delimiter.
pub fn inline_strikethroughs(line: &str) -> Vec<InlineStrikethrough> {
    each_strikethrough(line, 0, &strikethrough_exclusions(line))
}

/// The `*emphasis*` runs on a single line, each followed by the runs nested
/// inside it, with byte ranges into that line. Honours the same exclusions as
/// `inline_strikethroughs`.
pub fn inline_emphases(line: &str) -> Vec<InlineEmphasis> {
    each_emphasis(line, 0, &strikethrough_exclusions(line), 0)
}

/// A `[[wikilink]]` located under a cursor: the full construct's byte range
/// and the target note's byte range (the part before the `|` of an alias).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikilinkReference {
    pub range: Range<usize>,
    pub target: Range<usize>,
}

/// The wikilink whose `[[...]]` construct contains byte `offset` — anywhere
/// on the brackets, target, or alias counts. Honours the same exclusions as
/// `conceal_spans`: nothing inside fences, front matter, or inline code, and
/// `![[embeds]]` don't count.
pub fn wikilink_at(text: &str, offset: usize) -> Option<WikilinkReference> {
    let mut found = None;
    each_content_line(text, |line_start, line| {
        if found.is_some() || offset < line_start || offset > line_start + line.len() {
            return;
        }
        let excluded = inline_exclusions(line);
        each_inline_link(line, 0, &excluded, |link| {
            let range = line_start + link.range.start..line_start + link.range.end;
            if range.contains(&offset) {
                if let Some(target) = link.wikilink_target {
                    found = Some(WikilinkReference {
                        target: line_start + target.start..line_start + target.end,
                        range,
                    });
                }
                return false;
            }
            // Links are ordered, so once one ends past the offset none of
            // the rest can contain it.
            range.end <= offset
        });
    });
    found
}

/// Whether byte `offset` of `text` is prose: outside fences, front matter,
/// inline code and HTML comments, the places where markup is text.
pub fn is_prose_at(text: &str, offset: usize) -> bool {
    let mut prose = false;
    each_content_line(text, |line_start, line| {
        if (line_start..=line_start + line.len()).contains(&offset) {
            let column = offset - line_start;
            prose = !inline_exclusions(line)
                .iter()
                .any(|range| range.start <= column && column < range.end);
        }
    });
    prose
}

/// A bullet or task line's list prefix (V49 §4.4): from its indentation to
/// where its text starts, so `- ` on a bullet and `- [ ] ` on a task, with
/// any extra whitespace after them. `None` for every other line.
pub fn list_prefix(line: &str) -> Option<Range<usize>> {
    let bullet = bullet_marker(line)?;
    let marker_end = task_checkbox(line).map_or(bullet.end, |(checkbox, _)| checkbox.end);
    let rest = &line[marker_end..];
    let text_start = line.len() - rest.trim_start_matches([' ', '\t']).len();
    Some(bullet.start..text_start)
}

/// The edit that ticks or unticks a task line: the one character between its
/// brackets and what replaces it. `None` when `line` is not a task.
pub fn toggle_task_edit(line: &str) -> Option<(Range<usize>, &'static str)> {
    bullet_marker(line)?;
    let (checkbox, checked) = task_checkbox(line)?;
    let mark = checkbox.start + 1..checkbox.start + 2;
    Some((mark, if checked { " " } else { "x" }))
}

/// A block prefix the `/` menu can give a line (V49 §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    Task,
    Bullet,
    Numbered,
    Heading(u8),
    Quote,
}

impl Block {
    fn prefix(self) -> String {
        match self {
            Block::Task => "- [ ] ".to_string(),
            Block::Bullet => "- ".to_string(),
            Block::Numbered => "1. ".to_string(),
            Block::Heading(level) => format!("{} ", "#".repeat(usize::from(level.clamp(1, 6)))),
            Block::Quote => "> ".to_string(),
        }
    }
}

/// Rewrites `line` as a `block` line: whatever list, task, numbered, heading
/// or quote prefix it had is replaced and its indentation kept. Returns the
/// new line and where byte `cursor` of the old one lands — on the same
/// character of text, or at the text's start when it was inside the old
/// prefix.
pub fn apply_block(line: &str, block: Block, cursor: usize) -> (String, usize) {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let text_start = block_text_start(line, indent);
    let new_text_start = indent + block.prefix().len();
    let new_line = format!(
        "{}{}{}",
        &line[..indent],
        block.prefix(),
        &line[text_start..]
    );
    let new_cursor = new_text_start + cursor.min(line.len()).saturating_sub(text_start);
    (new_line, new_cursor)
}

/// Where the text of `line` starts once its block prefix — if any — is
/// skipped. `indent` is the length of its leading whitespace.
fn block_text_start(line: &str, indent: usize) -> usize {
    if let Some(prefix) = list_prefix(line) {
        return prefix.end;
    }
    let rest = &line[indent..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let hashes = rest.bytes().take_while(|&byte| byte == b'#').count();
    let marker = if (1..=9).contains(&digits) && rest[digits..].starts_with(['.', ')']) {
        digits + 1
    } else if (1..=6).contains(&hashes) {
        hashes
    } else if rest.starts_with('>') {
        1
    } else {
        return indent;
    };
    let after = &rest[marker..];
    let spaced = after.trim_start_matches([' ', '\t']);
    // `#tag` and `1.5` are text: a marker needs whitespace after it, or
    // nothing at all.
    if spaced.len() == after.len() && !after.is_empty() && !rest.starts_with('>') {
        return indent;
    }
    line.len() - spaced.len()
}

/// Where the `/` menu's query starts when the cursor at byte `column` of
/// `line` is typing one (V49 §5.1): the column of the `/`, which must open
/// the line or follow whitespace, with only letters and digits between it
/// and the cursor. `None` in inline code, comments, link destinations and
/// wikilinks, where a `/` is text. Only looks at the line: whether the line
/// itself is in a fence or the front matter is `BlockState`'s to say.
pub fn slash_query_start(line: &str, column: usize) -> Option<usize> {
    let line_prefix = line.get(..column)?;
    let slash = line_prefix.rfind('/')?;
    let query = &line_prefix[slash + 1..];
    if !query.chars().all(char::is_alphanumeric) {
        return None;
    }
    let before = &line_prefix[..slash];
    if !(before.trim().is_empty() || before.ends_with(char::is_whitespace)) {
        return None;
    }
    if in_open_link(before) {
        return None;
    }
    let excluded = inline_exclusions(line)
        .into_iter()
        .chain(inline_links(line).into_iter().map(|link| link.range))
        .any(|range| range.start <= slash && slash < range.end);
    (!excluded).then_some(slash)
}

/// Whether the end of `before` sits inside a wikilink or a link destination
/// that hasn't closed yet.
fn in_open_link(before: &str) -> bool {
    let open_wikilink = before
        .rfind("[[")
        .is_some_and(|open| !before[open..].contains("]]"));
    let open_destination = before
        .rfind("](")
        .is_some_and(|open| !before[open..].contains(')'));
    open_wikilink || open_destination
}

/// The fence and front-matter state between two lines — the shared exclusion
/// state machine (C1/C2) behind `conceal_spans`, `wikilink_at` and the `/`
/// menu. Fed one line at a time, it says which lines are content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockState {
    fence: Option<(u8, usize)>,
    front_matter: bool,
    lines_seen: usize,
}

impl BlockState {
    /// The state after `above`, a run of whole lines each ended by `\n`.
    pub fn after(above: &str) -> Self {
        let mut state = Self::default();
        let mut lines = above.split('\n');
        // The piece after the last newline is the next line, not one of these.
        lines.next_back();
        for line in lines {
            state.advance(line);
        }
        state
    }

    /// Takes `line` (a trailing `\r` is ignored) and returns whether it is
    /// content: outside fences and front matter, and not a fence or
    /// front-matter delimiter itself.
    pub fn advance(&mut self, line: &str) -> bool {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let first = self.lines_seen == 0;
        self.lines_seen += 1;
        if first && line.trim_end() == "---" {
            self.front_matter = true;
            return false;
        }
        if self.front_matter {
            let trimmed = line.trim_end();
            if trimmed == "---" || trimmed == "..." {
                self.front_matter = false;
            }
            return false;
        }
        if let Some((marker, length)) = self.fence {
            if closes_fence(line, marker, length) {
                self.fence = None;
            }
            return false;
        }
        if let Some(opened) = opens_fence(line) {
            self.fence = Some(opened);
            return false;
        }
        true
    }

    /// Whether `line`, coming next, is content — `advance` without the move.
    pub fn is_content(&self, line: &str) -> bool {
        self.clone().advance(line)
    }
}

/// Calls `f` with `(line_start, line)` for every line outside fenced code
/// blocks and YAML front matter. `line` excludes any trailing carriage
/// return.
fn each_content_line(text: &str, mut f: impl FnMut(usize, &str)) {
    let mut state = BlockState::default();
    let mut offset = 0;

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line_start = offset;
        offset += raw_line.len() + 1;
        if !state.advance(line) {
            continue;
        }
        f(line_start, line);
    }
}

/// The indent of a line that can still open a block construct (0–3 spaces),
/// or `None` when the line is indented too far.
fn block_indent(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    (indent <= 3).then_some(indent)
}

/// Whether `line` opens a fenced code block, returning the fence character
/// and run length used to match the closing fence.
fn opens_fence(line: &str) -> Option<(u8, usize)> {
    let indent = block_indent(line)?;
    let rest = &line.as_bytes()[indent..];
    let marker = *rest.first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let length = rest.iter().take_while(|&&byte| byte == marker).count();
    if length < 3 {
        return None;
    }
    // An info string on a backtick fence may not contain backticks.
    if marker == b'`' && rest[length..].contains(&b'`') {
        return None;
    }
    Some((marker, length))
}

/// Whether `line` closes a fence opened with `marker` × `length`: the same
/// character, at least as long, and nothing else on the line.
fn closes_fence(line: &str, marker: u8, length: usize) -> bool {
    let Some(indent) = block_indent(line) else {
        return false;
    };
    let rest = &line.as_bytes()[indent..];
    let run = rest.iter().take_while(|&&byte| byte == marker).count();
    run >= length && rest[run..].iter().all(|byte| byte.is_ascii_whitespace())
}

/// A journal entry's time: a line-leading `HH:MM` followed by ` · ` (the
/// V33 §9 convention), returned as the range of the time alone.
fn journal_time(line: &str) -> Option<Range<usize>> {
    let (_, rest) = crate::day_plan::parse_time_prefix(line)?;
    rest.starts_with(" · ").then(|| 0..line.len() - rest.len())
}

/// A task's leading time token, read with the Day Planner's own parser so
/// the editor and the panel agree on what is a time. The whole token takes
/// `TaskTime`, labelled with its times joined by an en dash whichever
/// separator was typed.
fn push_task_time_spans(
    line: &str,
    checked: bool,
    after_checkbox: usize,
    line_start: usize,
    spans: &mut Vec<ConcealSpan>,
) {
    let Some(text) = line.get(after_checkbox..) else {
        return;
    };
    let indent = text.len() - text.trim_start_matches([' ', '\t']).len();
    let token_start = after_checkbox + indent;
    let token = &line[token_start..];
    let Some((_, after_start)) = crate::day_plan::parse_time_prefix(token) else {
        return;
    };
    let start_len = token.len() - after_start.len();
    let mut token_len = start_len;
    let mut label = token[..start_len].to_string();
    if let Some((_, after_end)) = crate::day_plan::parse_range_end(after_start) {
        token_len = token.len() - after_end.len();
        let separated = token[start_len..token_len].trim_start();
        let end = ['–', '—', '-']
            .iter()
            .find_map(|dash| separated.strip_prefix(*dash))
            .or_else(|| separated.strip_prefix("to"))
            .unwrap_or(separated)
            .trim_start();
        label = format!("{label}–{end}");
    }
    // A time with no space before the label is not a time to the planner.
    let after_token = &token[token_len..];
    if !after_token.is_empty() && !after_token.starts_with([' ', '\t']) {
        return;
    }
    let base = line_start + token_start;
    spans.push(ConcealSpan::new(
        base..base + token_len,
        SpanKind::TaskTime {
            label: label.into(),
            done: checked,
        },
    ));
}

/// `^ {0,3}_{3,}[ \t]*$` — the one thematic-break form V10 conceals. `---`
/// is ambiguous with front matter and setext underlines and `***` is rare,
/// so they stay visible (spec §3).
fn is_thematic_break(line: &str) -> bool {
    let Some(indent) = block_indent(line) else {
        return false;
    };
    let rest = &line.as_bytes()[indent..];
    let run = rest.iter().take_while(|&&byte| byte == b'_').count();
    run >= 3
        && rest[run..]
            .iter()
            .all(|&byte| byte == b' ' || byte == b'\t')
}

/// An ATX heading's `(level, marker_start, text_start)`, requiring at least
/// one space or tab after the hashes — `#tag` is not a heading (C3).
fn atx_heading(line: &str) -> Option<(u8, usize, usize)> {
    let indent = block_indent(line)?;
    let bytes = line.as_bytes();
    let mut cursor = indent;
    while cursor < bytes.len() && bytes[cursor] == b'#' {
        cursor += 1;
    }
    let level = cursor - indent;
    if level == 0 || level > 6 {
        return None;
    }
    let whitespace_start = cursor;
    while cursor < bytes.len() && (bytes[cursor] == b' ' || bytes[cursor] == b'\t') {
        cursor += 1;
    }
    if cursor == whitespace_start {
        return None;
    }
    Some((level as u8, indent, cursor))
}

fn scan_line(line: &str, line_start: usize, tags: &[LineTag], spans: &mut Vec<ConcealSpan>) {
    if let Some(image) = image_line(line) {
        push_image_spans(&image, line, line_start, spans);
        return;
    }
    let code = code_spans(line);
    let code_ranges: Vec<Range<usize>> = code.iter().map(|span| span.range.clone()).collect();
    let comments = html_comment_ranges(line, &code_ranges);
    let mut inline_from = 0;

    if let Some(range) = blockquote_range(line) {
        spans.push(ConcealSpan::new(
            line_start + range.start..line_start + range.end,
            SpanKind::Quote,
        ));
    }

    if let Some((level, marker_start, text_start)) = atx_heading(line) {
        let text = line[text_start..].trim_end();
        // An empty heading has nothing left to show once the marker is
        // hidden, so the whole line is left alone (C3/C5).
        if text.is_empty() {
            return;
        }
        spans.push(ConcealSpan::new(
            line_start + marker_start..line_start + text_start,
            SpanKind::Marker,
        ));
        spans.push(ConcealSpan::new(
            line_start + text_start..line_start + text_start + text.len(),
            SpanKind::Heading(level),
        ));
        inline_from = text_start;
    } else if let Some(bullet) = bullet_marker(line) {
        if let Some((range, checked)) = task_checkbox(line) {
            // The checkbox is marker enough: the bullet and the space after
            // it fold away entirely (V43 §7.3).
            spans.push(ConcealSpan::new(
                line_start + bullet.start..line_start + range.start,
                SpanKind::Marker,
            ));
            spans.push(ConcealSpan::new(
                line_start + range.start..line_start + range.end,
                SpanKind::Checkbox(checked),
            ));
            inline_from = range.end;
            let text_end = line.trim_end().len();
            if checked && text_end > range.end {
                spans.push(ConcealSpan::new(
                    line_start + range.end..line_start + text_end,
                    SpanKind::DoneTask,
                ));
            }
            push_task_time_spans(line, checked, range.end, line_start, spans);
        } else {
            spans.push(ConcealSpan::new(
                line_start + bullet.start..line_start + bullet.end,
                SpanKind::Bullet,
            ));
            inline_from = bullet.end;
        }
    } else if let Some(range) = journal_time(line) {
        spans.push(ConcealSpan::new(
            line_start + range.start..line_start + range.end,
            SpanKind::JournalTime,
        ));
    }

    for tag in tags {
        spans.push(ConcealSpan::new(
            line_start + tag.range.start..line_start + tag.range.end,
            SpanKind::Tag,
        ));
    }

    for comment in &comments {
        spans.push(ConcealSpan::new(
            line_start + comment.start..line_start + comment.end,
            SpanKind::Marker,
        ));
    }

    for span in &code {
        spans.push(ConcealSpan::new(
            line_start + span.range.start..line_start + span.text.start,
            SpanKind::Marker,
        ));
        spans.push(ConcealSpan::new(
            line_start + span.text.start..line_start + span.text.end,
            SpanKind::Code,
        ));
        spans.push(ConcealSpan::new(
            line_start + span.text.end..line_start + span.range.end,
            SpanKind::Marker,
        ));
    }

    let excluded: Vec<Range<usize>> = code_ranges.into_iter().chain(comments).collect();
    let link_ranges = scan_inline(line, inline_from, line_start, &excluded, spans);

    // A `~~` or `*` inside a link construct belongs to its destination or
    // label, not to an inline style, and folding one would overlap the
    // link's own folds.
    let struck_excluded: Vec<Range<usize>> = excluded.into_iter().chain(link_ranges).collect();
    for run in each_strikethrough(line, inline_from, &struck_excluded) {
        spans.push(ConcealSpan::new(
            line_start + run.range.start..line_start + run.text.start,
            SpanKind::Marker,
        ));
        spans.push(ConcealSpan::new(
            line_start + run.text.start..line_start + run.text.end,
            SpanKind::Strikethrough,
        ));
        spans.push(ConcealSpan::new(
            line_start + run.text.end..line_start + run.range.end,
            SpanKind::Marker,
        ));
    }

    for run in each_emphasis(line, inline_from, &struck_excluded, 0) {
        spans.push(ConcealSpan::new(
            line_start + run.range.start..line_start + run.text.start,
            SpanKind::Marker,
        ));
        for kind in run.kinds() {
            spans.push(ConcealSpan::new(
                line_start + run.text.start..line_start + run.text.end,
                kind,
            ));
        }
        spans.push(ConcealSpan::new(
            line_start + run.text.end..line_start + run.range.end,
            SpanKind::Marker,
        ));
    }
}

/// The `-`, `*` or `+` marker of a list item, which needs whitespace after
/// it: a `*` that opens emphasis is not a bullet, and neither is a `- - -`
/// break, whose every character is the marker itself.
fn bullet_marker(line: &str) -> Option<Range<usize>> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = line.get(indent..)?;
    let marker = *rest.as_bytes().first()?;
    if !matches!(marker, b'-' | b'*' | b'+') {
        return None;
    }
    if !rest[1..].starts_with([' ', '\t']) {
        return None;
    }
    let markers = rest
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .try_fold(0usize, |count, byte| (byte == marker).then_some(count + 1));
    if markers.is_some_and(|count| count >= 3) {
        return None;
    }
    Some(indent..indent + 1)
}

/// A blockquote line's text, marker included: coloured rather than folded,
/// so the `>` still says what the line is and nothing shifts sideways.
fn blockquote_range(line: &str) -> Option<Range<usize>> {
    let indent = block_indent(line)?;
    if !line[indent..].starts_with('>') {
        return None;
    }
    let end = line.trim_end().len();
    (end > indent).then_some(indent..end)
}

/// A `` `code` `` span parsed from a single line, both ranges
/// line-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineCode {
    /// The full construct, backtick delimiters included.
    pub range: Range<usize>,
    /// The code between the delimiters.
    pub text: Range<usize>,
}

/// The inline code spans of `line`, delimiters included. Backtick runs pair
/// with the next run of the same length; an unmatched run is literal text and
/// scanning continues past it.
pub fn code_spans(line: &str) -> Vec<InlineCode> {
    let bytes = line.as_bytes();
    let mut runs = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'`' {
            let start = cursor;
            while cursor < bytes.len() && bytes[cursor] == b'`' {
                cursor += 1;
            }
            runs.push((start, cursor - start));
        } else {
            cursor += 1;
        }
    }

    let mut spans = Vec::new();
    let mut run_index = 0;
    while run_index < runs.len() {
        let (open_start, open_length) = runs[run_index];
        let closing = (run_index + 1..runs.len()).find(|&next| runs[next].1 == open_length);
        match closing {
            Some(close_index) => {
                let (close_start, close_length) = runs[close_index];
                spans.push(InlineCode {
                    range: open_start..close_start + close_length,
                    text: open_start + open_length..close_start,
                });
                run_index = close_index + 1;
            }
            None => run_index += 1,
        }
    }
    spans
}

/// The ranges of `line`'s inline code spans, delimiters included.
fn code_span_ranges(line: &str) -> Vec<Range<usize>> {
    code_spans(line)
        .into_iter()
        .map(|code| code.range)
        .collect()
}

/// The line ranges no inline construct may overlap — inline code spans and
/// HTML comments — merged into one list.
fn inline_exclusions(line: &str) -> Vec<Range<usize>> {
    let code_spans = code_span_ranges(line);
    let comments = html_comment_ranges(line, &code_spans);
    code_spans.into_iter().chain(comments).collect()
}

/// The ranges of single-line `<!-- … -->` comments, delimiters included. A
/// comment that never closes on its line, or one inside inline code, is
/// left visible (C3) — as is a comment spanning several lines, since hiding
/// it would fold the newlines that separate the surrounding prose.
fn html_comment_ranges(line: &str, code_spans: &[Range<usize>]) -> Vec<Range<usize>> {
    const OPEN: &str = "<!--";
    const CLOSE: &str = "-->";
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(open) = line[cursor..].find(OPEN).map(|index| index + cursor) {
        let body = open + OPEN.len();
        let Some(close) = line[body..]
            .find(CLOSE)
            .map(|index| index + body + CLOSE.len())
        else {
            break;
        };
        let range = open..close;
        if !overlaps_excluded(code_spans, &range) {
            ranges.push(range);
        }
        cursor = close;
    }
    ranges
}

/// The `[ ]` / `[x]` marker of a task list item and whether it is checked.
/// A bullet must come first and a space or end of line must follow, so a
/// stray `[x]` in prose is left alone (C3). Any indent counts — nested tasks
/// are still tasks.
fn task_checkbox(line: &str) -> Option<(Range<usize>, bool)> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let after_bullet = line[indent..].strip_prefix(['-', '*', '+'])?;
    let after_space = after_bullet.trim_start_matches([' ', '\t']);
    if after_space.len() == after_bullet.len() {
        return None;
    }
    let mut characters = after_space.strip_prefix('[')?.chars();
    let checked = match characters.next()? {
        ' ' => false,
        'x' | 'X' => true,
        _ => return None,
    };
    let after_checkbox = characters.as_str().strip_prefix(']')?;
    if !after_checkbox.is_empty() && !after_checkbox.starts_with([' ', '\t']) {
        return None;
    }
    let end = line.len() - after_checkbox.len();
    Some((end - "[ ]".len()..end, checked))
}

fn overlaps_excluded(excluded: &[Range<usize>], range: &Range<usize>) -> bool {
    excluded
        .iter()
        .any(|other| other.start < range.end && range.start < other.end)
}

/// Pushes the spans of every link on `line`, returning their line-relative
/// construct ranges.
fn scan_inline(
    line: &str,
    from: usize,
    line_start: usize,
    excluded: &[Range<usize>],
    spans: &mut Vec<ConcealSpan>,
) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    each_inline_link(line, from, excluded, |link| {
        let kind = if link.wikilink_target.is_some() {
            SpanKind::WikilinkLabel
        } else {
            SpanKind::LinkLabel
        };
        spans.push(ConcealSpan::new(
            line_start + link.range.start..line_start + link.label.start,
            SpanKind::Marker,
        ));
        spans.push(ConcealSpan::new(
            line_start + link.label.start..line_start + link.label.end,
            kind,
        ));
        spans.push(ConcealSpan::new(
            line_start + link.label.end..line_start + link.range.end,
            SpanKind::Marker,
        ));
        ranges.push(link.range);
        true
    });
    ranges
}

/// A well-formed link parsed from a single line, all ranges line-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineLink {
    /// The full construct: `[[...]]` or `[text](dest)`.
    pub range: Range<usize>,
    /// The displayed text — the wikilink target or alias, or the link label.
    pub label: Range<usize>,
    /// The note a `[[wikilink]]` points at; `None` for `[text](dest)` links.
    pub wikilink_target: Option<Range<usize>>,
    /// The destination of a `[text](dest)` link, which may carry a trailing
    /// title; `None` for wikilinks.
    pub destination: Option<Range<usize>>,
}

/// Walks the well-formed links of `line` from `from`, skipping images,
/// embeds, escapes, and anything overlapping an excluded range. `visit`
/// returns whether to keep walking.
fn each_inline_link(
    line: &str,
    from: usize,
    excluded: &[Range<usize>],
    mut visit: impl FnMut(InlineLink) -> bool,
) {
    let bytes = line.as_bytes();
    let mut cursor = from;
    while let Some(relative) = line[cursor..].find('[') {
        let open = cursor + relative;
        // `![alt](src)` is an image and `![[target]]` an embed — the `!`
        // disqualifies the match (C4). A backslash escape stays literal.
        if open > 0 && (bytes[open - 1] == b'!' || bytes[open - 1] == b'\\') {
            cursor = open + 1;
            continue;
        }
        if let Some(range) = excluded.iter().find(|range| range.contains(&open)) {
            cursor = range.end;
            continue;
        }

        let parsed = if line[open..].starts_with("[[") {
            parse_wikilink(line, open)
        } else {
            parse_inline_link(line, open)
        };
        match parsed {
            Some(link) if !overlaps_excluded(excluded, &link.range) => {
                cursor = link.range.end;
                if !visit(link) {
                    return;
                }
            }
            _ => cursor = open + 1,
        }
    }
}

/// Parses `[[target]]` or `[[target|alias]]` at `open`.
fn parse_wikilink(line: &str, open: usize) -> Option<InlineLink> {
    let inner_start = open + 2;
    let close = line[inner_start..].find("]]")? + inner_start;
    let inner = &line[inner_start..close];
    let end = close + 2;
    if inner.is_empty() || inner.contains('[') || inner.contains(']') {
        return None;
    }
    let (target, label) = match inner.split_once('|') {
        Some((target, alias)) => {
            if target.is_empty() || alias.is_empty() {
                return None;
            }
            let alias_start = inner_start + target.len() + 1;
            (inner_start..inner_start + target.len(), alias_start..close)
        }
        None => (inner_start..close, inner_start..close),
    };
    Some(InlineLink {
        range: open..end,
        label,
        wikilink_target: Some(target),
        destination: None,
    })
}

/// A `~~struck~~` run parsed from a single line, all ranges line-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStrikethrough {
    /// The full construct, `~~` delimiters included.
    pub range: Range<usize>,
    /// The struck text between the delimiters.
    pub text: Range<usize>,
}

/// The ranges a `~~` delimiter may not sit inside: inline code, HTML
/// comments, and whole link constructs.
fn strikethrough_exclusions(line: &str) -> Vec<Range<usize>> {
    let inline = inline_exclusions(line);
    let mut excluded = inline.clone();
    each_inline_link(line, 0, &inline, |link| {
        excluded.push(link.range);
        true
    });
    excluded
}

/// Walks the `~~struck~~` runs of `line` from `from`. A run whose delimiters
/// overlap an excluded range is skipped without consuming its text, so a
/// later well-formed run on the same line is still found.
fn each_strikethrough(
    line: &str,
    from: usize,
    excluded: &[Range<usize>],
) -> Vec<InlineStrikethrough> {
    let bytes = line.as_bytes();
    let mut runs = Vec::new();
    let mut cursor = from;
    while let Some(relative) = line[cursor..].find("~~") {
        let open = cursor + relative;
        cursor = open + 2;
        // A longer tilde run opens a fence or is literal text, and a
        // backslash escapes the construct (C3/C4).
        if bytes.get(open + 2) == Some(&b'~')
            || (open > 0 && matches!(bytes[open - 1], b'~' | b'\\'))
        {
            continue;
        }
        let Some(run) = parse_strikethrough(line, open) else {
            continue;
        };
        let delimiters = [run.range.start..run.text.start, run.text.end..run.range.end];
        if delimiters
            .iter()
            .any(|delimiter| overlaps_excluded(excluded, delimiter))
        {
            continue;
        }
        cursor = run.range.end;
        runs.push(run);
    }
    runs
}

/// Parses `~~struck~~` at `open`. The text may not be empty or start or end
/// with whitespace, and the closing run must be exactly two tildes — anything
/// else stays literal (C3).
fn parse_strikethrough(line: &str, open: usize) -> Option<InlineStrikethrough> {
    let text_start = open + 2;
    let close = line[text_start..].find("~~")? + text_start;
    let text = line.get(text_start..close)?;
    if text.is_empty()
        || text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || line.as_bytes().get(close + 2) == Some(&b'~')
    {
        return None;
    }
    Some(InlineStrikethrough {
        range: open..close + 2,
        text: text_start..close,
    })
}

/// A `*emphasised*` run parsed from a single line, all ranges line-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineEmphasis {
    /// The full construct, delimiters included.
    pub range: Range<usize>,
    /// The emphasised text between the delimiters.
    pub text: Range<usize>,
    /// How long the delimiter runs are: one is italic, two bold, three both.
    length: usize,
}

impl InlineEmphasis {
    /// Whether the run is `**bold**` or `***both***`.
    pub fn is_bold(&self) -> bool {
        self.length >= 2
    }

    /// Whether the run is `*italic*` or `***both***`.
    pub fn is_italic(&self) -> bool {
        self.length != 2
    }

    /// The style kinds the run's text takes. A `***both***` run yields two,
    /// which land in separate highlight slots and merge on screen.
    fn kinds(&self) -> impl Iterator<Item = SpanKind> {
        let bold = self.is_bold().then_some(SpanKind::Bold);
        let italic = self.is_italic().then_some(SpanKind::Italic);
        bold.into_iter().chain(italic)
    }
}

/// How deep emphasis is read inside emphasis. Three levels is more nesting
/// than any real note has, and the cap keeps a line of nothing but
/// delimiters from recursing once per character.
const MAX_EMPHASIS_DEPTH: usize = 3;

/// Walks the emphasis runs of `line` from `from`, each construct followed by
/// the ones nested inside it: `**bold *and italic* here**` produces the outer
/// run and the inner one, four folded delimiters, and styles that stack. A
/// run whose delimiters overlap an excluded range is skipped without
/// consuming its text, so a later well-formed run is still found.
fn each_emphasis(
    line: &str,
    from: usize,
    excluded: &[Range<usize>],
    depth: usize,
) -> Vec<InlineEmphasis> {
    let bytes = line.as_bytes();
    let mut runs = Vec::new();
    let mut cursor = from;
    while let Some(relative) = line[cursor..].find(['*', '_']) {
        let open = cursor + relative;
        let marker = bytes[open];
        cursor = open + marker_run_length(bytes, open, marker);
        let Some(run) = parse_emphasis(line, open, marker, excluded) else {
            continue;
        };
        cursor = run.range.end;
        let text = run.text.clone();
        runs.push(run);
        if depth < MAX_EMPHASIS_DEPTH {
            // Scanning a slice that stops at the closing delimiter keeps the
            // nested runs inside the construct; the offsets stay
            // line-relative because the slice still starts at the line's own
            // start.
            runs.extend(each_emphasis(
                &line[..text.end],
                text.start,
                excluded,
                depth + 1,
            ));
        }
    }
    runs
}

/// Parses the emphasis run `marker` opens at `open`. The delimiter runs must
/// be one to three characters long and the same length at both ends, the
/// opener must be followed by non-whitespace and the closer preceded by it,
/// and neither may touch a word character: `snake_case` and `2*3*4` are not
/// emphasis. Anything else stays literal (C3).
fn parse_emphasis(
    line: &str,
    open: usize,
    marker: u8,
    excluded: &[Range<usize>],
) -> Option<InlineEmphasis> {
    let bytes = line.as_bytes();
    let length = marker_run_length(bytes, open, marker);
    if length > 3 {
        return None;
    }
    let text_start = open + length;
    if bytes.get(text_start)?.is_ascii_whitespace() {
        return None;
    }
    if open > 0 && (bytes[open - 1] == b'\\' || is_word_byte(bytes[open - 1])) {
        return None;
    }

    let mut cursor = text_start;
    let close = loop {
        let candidate = cursor + line[cursor..].find(marker as char)?;
        let run = marker_run_length(bytes, candidate, marker);
        cursor = candidate + run;
        if run == length
            && !bytes[candidate - 1].is_ascii_whitespace()
            && !bytes.get(cursor).is_some_and(|&byte| is_word_byte(byte))
        {
            break candidate;
        }
    };

    let range = open..close + length;
    let delimiters = [open..text_start, close..range.end];
    if delimiters
        .iter()
        .any(|delimiter| overlaps_excluded(excluded, delimiter))
    {
        return None;
    }
    Some(InlineEmphasis {
        range,
        text: text_start..close,
        length,
    })
}

/// The length of the run of `marker` starting at `start`.
fn marker_run_length(bytes: &[u8], start: usize, marker: u8) -> usize {
    bytes[start..]
        .iter()
        .take_while(|&&byte| byte == marker)
        .count()
}

/// Whether a byte reads as part of a word, so a delimiter touching it is
/// punctuation in the middle of one rather than emphasis. Every non-ASCII
/// byte counts: `café*` should no more open emphasis than `cafe*` does.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte >= 0x80
}

/// Parses `[text](dest)` at `open`. `dest` may contain balanced parens, as
/// real URLs do.
fn parse_inline_link(line: &str, open: usize) -> Option<InlineLink> {
    let text_start = open + 1;
    let text_end = line[text_start..].find(']')? + text_start;
    let text = &line[text_start..text_end];
    // An empty label leaves nothing to show (C5); a `[` inside the label
    // means this bracket wasn't the link's opener.
    if text.is_empty() || text.contains('[') {
        return None;
    }
    let (dest_start, close) = balanced_destination(line, text_end)?;
    Some(InlineLink {
        range: open..close + 1,
        label: text_start..text_end,
        wikilink_target: None,
        destination: Some(dest_start..close),
    })
}

/// The `(dest)` that must follow a link's closing `]` at `text_end`: the
/// byte range between the parentheses, with nested parentheses balanced.
fn balanced_destination(line: &str, text_end: usize) -> Option<(usize, usize)> {
    if !line[text_end + 1..].starts_with('(') {
        return None;
    }
    let dest_start = text_end + 2;
    let mut depth = 1usize;
    for (offset, character) in line[dest_start..].char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((dest_start, dest_start + offset));
                }
            }
            _ => {}
        }
    }
    None
}

/// An `![alt](src)` that is a whole line's content, all ranges line-relative
/// (V39 §5.5). An image inside a paragraph or a list item is not one: the
/// picture would land under the wrong line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLink {
    /// The full construct, `!` included.
    pub range: Range<usize>,
    /// The alt text between the brackets; may be empty.
    pub alt: Range<usize>,
    /// The destination, without a trailing `"title"`.
    pub src: Range<usize>,
}

/// The image link that is the whole content of `line`, surrounding whitespace
/// aside, or `None`.
pub fn image_line(line: &str) -> Option<ImageLink> {
    let content = line.trim();
    let start = line.len() - line.trim_start().len();
    if !content.starts_with("![") || content[2..].starts_with('[') {
        return None;
    }
    let image = parse_image(line, start)?;
    (image.range.end == start + content.len()).then_some(image)
}

/// Parses `![alt](src)` or `![alt](src "title")` at `bang`.
fn parse_image(line: &str, bang: usize) -> Option<ImageLink> {
    let alt_start = bang + 2;
    let alt_end = line[alt_start..].find(']')? + alt_start;
    if line[alt_start..alt_end].contains('[') {
        return None;
    }
    let (dest_start, close) = balanced_destination(line, alt_end)?;
    let dest = &line[dest_start..close];
    let src_start = dest_start + (dest.len() - dest.trim_start().len());
    let src = dest.trim_start();
    let src_len = src.find(char::is_whitespace).unwrap_or(src.len());
    if src_len == 0 {
        return None;
    }
    Some(ImageLink {
        range: bang..close + 1,
        alt: alt_start..alt_end,
        src: src_start..src_start + src_len,
    })
}

/// The spans of an image line: the syntax folds away around the alt text,
/// and the destination is marked for the editor to find. An empty alt shows
/// the file's stem instead, lifted out of the path so the line still names
/// its picture; a path with no stem either leaves the line literal.
fn push_image_spans(
    image: &ImageLink,
    line: &str,
    line_start: usize,
    spans: &mut Vec<ConcealSpan>,
) {
    let shown = if image.alt.is_empty() {
        let src = &line[image.src.clone()];
        let name_start = src.rfind('/').map_or(0, |slash| slash + 1);
        let name = &src[name_start..];
        let stem_len = name.rfind('.').unwrap_or(name.len());
        if stem_len == 0 {
            return;
        }
        image.src.start + name_start..image.src.start + name_start + stem_len
    } else {
        image.alt.clone()
    };
    spans.push(ConcealSpan::new(
        line_start + image.range.start..line_start + image.range.start + 1,
        SpanKind::ImageBang,
    ));
    spans.push(ConcealSpan::new(
        line_start + image.range.start + 1..line_start + shown.start,
        SpanKind::Marker,
    ));
    spans.push(ConcealSpan::new(
        line_start + shown.start..line_start + shown.end,
        SpanKind::ImageAlt,
    ));
    spans.push(ConcealSpan::new(
        line_start + shown.end..line_start + image.range.end,
        SpanKind::ImageTail(true),
    ));
    spans.push(ConcealSpan::new(
        line_start + image.src.start..line_start + image.src.end,
        SpanKind::ImageSource,
    ));
}

/// An image line located under a cursor: the construct's byte range in the
/// document and its destination's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReference {
    pub range: Range<usize>,
    pub src: Range<usize>,
}

/// The image line that contains byte `offset`, honouring the same block
/// exclusions as `conceal_spans`: nothing inside fences or front matter.
pub fn image_at(text: &str, offset: usize) -> Option<ImageReference> {
    let mut found = None;
    each_content_line(text, |line_start, line| {
        if found.is_some() || offset < line_start || offset > line_start + line.len() {
            return;
        }
        if let Some(image) = image_line(line) {
            found = Some(ImageReference {
                range: line_start + image.range.start..line_start + image.range.end,
                src: line_start + image.src.start..line_start + image.src.end,
            });
        }
    });
    found
}

/// The parsed shape of a synced email note (spec V16): a full replacement
/// span set (V10's spans with message headers restyled, plus the envelope),
/// one entry per `## Sender — date` message, and the quoted-history runs
/// ready to crease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailPlan {
    pub spans: Vec<ConcealSpan>,
    pub messages: Vec<EmailMessage>,
    pub quotes: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailMessage {
    /// The `## …` header line, newline excluded.
    pub header_line: Range<usize>,
    /// End of the header line to the end of the section's last line — the
    /// range the reply's crease folds.
    pub body: Range<usize>,
    /// Whether the sender matches the connected account.
    pub own: bool,
}

/// Frontmatter keys that are sync machinery, folded away in email view; the
/// human keys (`from`, `link`, `due`, …) stay visible (V16 §5.1). `title`
/// is machinery because the `# Title` heading repeats it.
const MACHINERY_KEYS: [&str; 4] = ["source", "capture", "captured", "title"];

/// Whether a `source:` value names a registered mail source (V16 §4).
fn is_mail_source(value: &str) -> bool {
    value.eq_ignore_ascii_case("gmail")
}

/// Scans an email note: `Some` only when the frontmatter carries a
/// registered mail `source:`. `account` is the connected Google account for
/// the own-reply tint; senders never match a `None` account. Pure — the
/// caller resolves config and account (V16 §8).
pub fn email_plan(text: &str, account: Option<&str>) -> Option<EmailPlan> {
    let spans = scan_envelope(text)?;
    let mut plan = EmailPlan {
        spans,
        messages: Vec::new(),
        quotes: Vec::new(),
    };

    let mut headers: Vec<(
        Range<usize>,
        Range<usize>,
        Range<usize>,
        Option<Range<usize>>,
    )> = Vec::new();
    each_content_line(text, |line_start, line| {
        let Some((level, marker_start, text_start)) = atx_heading(line) else {
            return;
        };
        if level != 2 {
            return;
        }
        let heading_text = line[text_start..].trim_end();
        if heading_text.is_empty() {
            return;
        }
        let text_range = line_start + text_start..line_start + text_start + heading_text.len();
        // `Sender — date`; a header without the em-dash tail is all sender.
        let (sender, date) = match heading_text.rsplit_once(" — ") {
            Some((sender, _)) => {
                let sender = sender.trim_end();
                let sender_range = text_range.start..text_range.start + sender.len();
                (sender_range.clone(), Some(sender_range.end..text_range.end))
            }
            None => (text_range, None),
        };
        headers.push((
            line_start..line_start + line.len(),
            line_start + marker_start..line_start + text_start,
            sender,
            date,
        ));
    });

    let mut base = conceal_spans(text);
    for (header_line, marker, sender, date) in &headers {
        base.retain(|span| {
            let on_header =
                span.range.start >= header_line.start && span.range.end <= header_line.end;
            !(on_header
                && (span.kind == SpanKind::Heading(2)
                    || (span.kind == SpanKind::Marker && span.range == *marker)))
        });
        let own = account.is_some_and(|account| {
            let account = account.trim();
            !account.is_empty()
                && text
                    .get(sender.clone())
                    .is_some_and(|text| text.to_lowercase().contains(&account.to_lowercase()))
        });
        base.push(ConcealSpan::new(marker.clone(), SpanKind::EmailMarker(own)));
        base.push(ConcealSpan::new(sender.clone(), SpanKind::EmailSender(own)));
        if let Some(date) = date {
            base.push(ConcealSpan::new(date.clone(), SpanKind::EmailDate));
        }
        let body_start = header_line.end;
        let body_end = match headers
            .iter()
            .find(|(next, ..)| next.start > header_line.start)
        {
            Some((next, ..)) => next.start.saturating_sub(1).max(body_start),
            None => text.strip_suffix('\n').map_or(text.len(), str::len),
        };
        plan.messages.push(EmailMessage {
            header_line: header_line.clone(),
            body: body_start..body_end.max(body_start),
            own,
        });
    }

    let bodies: Vec<Range<usize>> = plan
        .messages
        .iter()
        .map(|message| message.body.clone())
        .collect();
    for body in bodies {
        scan_quotes(text, body, &mut plan);
    }
    plan.spans.append(&mut base);
    plan.spans.sort_by_key(|span| span.range.start);
    Some(plan)
}

/// The envelope spans, or `None` when the note has no frontmatter or its
/// `source:` isn't a registered mail source. Machinery lines fold away with
/// their newlines so the envelope compacts to the human lines; unknown keys
/// keep their value untouched — never hide what we don't understand (G6).
fn scan_envelope(text: &str) -> Option<Vec<ConcealSpan>> {
    let mut spans = Vec::new();
    let mut source_is_mail = false;
    let mut offset = 0;
    let mut lines = text.split('\n');

    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let hidden_line = |start: usize, raw_len: usize| {
        ConcealSpan::new(
            start..(start + raw_len + 1).min(text.len()),
            SpanKind::EmailHidden,
        )
    };
    spans.push(hidden_line(0, first.len()));
    offset += first.len() + 1;

    let mut closed = false;
    for raw_line in lines {
        let line_start = offset;
        offset += raw_line.len() + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            spans.push(hidden_line(line_start, raw_line.len()));
            closed = true;
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key_range = line_start..line_start + key.len() + 1;
        match key.trim().to_ascii_lowercase().as_str() {
            "source" => {
                source_is_mail = is_mail_source(value.trim());
                spans.push(hidden_line(line_start, raw_line.len()));
            }
            key if MACHINERY_KEYS.contains(&key) => {
                spans.push(hidden_line(line_start, raw_line.len()));
            }
            "from" => {
                spans.push(ConcealSpan::new(key_range, SpanKind::EmailDate));
                let sender = value.trim();
                if !sender.is_empty() {
                    let start = line_start + line.len() - value.trim_start().len();
                    spans.push(ConcealSpan::new(
                        start..start + sender.len(),
                        SpanKind::EmailSender(false),
                    ));
                }
            }
            "link" => {
                spans.push(ConcealSpan::new(
                    line_start..line_start + trimmed.len(),
                    SpanKind::EmailLink,
                ));
            }
            _ => {
                spans.push(ConcealSpan::new(key_range, SpanKind::EmailDate));
            }
        }
    }
    (closed && source_is_mail).then_some(spans)
}

/// Creases quoted history inside one message body: a run of two or more
/// `>` lines — plus an immediately preceding `… wrote:` attribution line —
/// collapses as a unit; every quoted line is coloured regardless of run
/// length (V16 §5.4).
fn scan_quotes(text: &str, body: Range<usize>, plan: &mut EmailPlan) {
    let Some(body_text) = text.get(body.clone()) else {
        return;
    };
    let mut lines = Vec::new();
    let mut offset = body.start;
    for raw_line in body_text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        lines.push((offset, line));
        offset += raw_line.len() + 1;
    }

    let is_quote =
        |line: &str| block_indent(line).is_some_and(|indent| line[indent..].starts_with('>'));
    let mut index = 0;
    while index < lines.len() {
        let (_, line) = lines[index];
        if !is_quote(line) {
            index += 1;
            continue;
        }
        let run_start = index;
        while index < lines.len() && is_quote(lines[index].1) {
            index += 1;
        }
        for &(line_start, line) in &lines[run_start..index] {
            plan.spans.push(ConcealSpan::new(
                line_start..line_start + line.len(),
                SpanKind::EmailQuote,
            ));
        }
        if index - run_start < 2 {
            continue;
        }
        let mut crease_start = lines[run_start].0;
        if run_start > 0 {
            let (attribution_start, attribution) = lines[run_start - 1];
            if attribution.trim_end().ends_with("wrote:") && !attribution.trim().is_empty() {
                crease_start = attribution_start;
                plan.spans.push(ConcealSpan::new(
                    attribution_start..attribution_start + attribution.len(),
                    SpanKind::EmailQuote,
                ));
            }
        }
        let (last_start, last_line) = lines[index - 1];
        plan.quotes.push(crease_start..last_start + last_line.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str) -> Vec<(Range<usize>, SpanKind)> {
        conceal_spans(text)
            .into_iter()
            .map(|span| (span.range, span.kind))
            .collect()
    }

    fn slices(text: &str) -> Vec<(&str, SpanKind)> {
        conceal_spans(text)
            .into_iter()
            .map(|span| (&text[span.range.clone()], span.kind))
            .collect()
    }

    fn agent_slices<'a>(text: &'a str, heading: &str) -> Vec<(&'a str, SpanKind)> {
        agent_section(text, heading)
            .map(|section| section.spans)
            .unwrap_or_default()
            .into_iter()
            .map(|span| (&text[span.range.clone()], span.kind))
            .collect()
    }

    #[test]
    fn agent_lines_split_into_a_name_and_a_note() {
        let text = "# Day\n\n## From your agents\n\n- claude-code@robin · Shipped #184.\n- codex@my mac · Fixed it.\n";
        let section = agent_section(text, "From your agents").unwrap();
        assert_eq!(
            &text[section.heading..section.heading + 16],
            "From your agents"
        );
        assert_eq!(section.items, 2);
        assert_eq!(
            agent_slices(text, "From your agents"),
            vec![
                (
                    "- claude-code@robin · ",
                    SpanKind::AgentName("robin".into())
                ),
                ("Shipped #184.", SpanKind::AgentNote),
                ("- codex@my mac · ", SpanKind::AgentName("my mac".into())),
                ("Fixed it.", SpanKind::AgentNote),
            ]
        );
    }

    #[test]
    fn the_agent_section_ends_at_the_next_heading() {
        let text = "## From your agents\n- a@robin · Done.\n### Later\n- b@robin · Not ours.\n";
        let section = agent_section(text, "From your agents").unwrap();
        assert_eq!(section.items, 1);
        assert_eq!(
            agent_slices(text, "From your agents"),
            vec![
                ("- a@robin · ", SpanKind::AgentName("robin".into())),
                ("Done.", SpanKind::AgentNote),
            ]
        );
    }

    #[test]
    fn a_hand_typed_agent_line_is_only_muted() {
        let text = "## From your agents\n- no name here\n- [ ] a@robin · a task\nloose words  \n";
        let section = agent_section(text, "from your agents").unwrap();
        assert_eq!(section.items, 2);
        assert_eq!(
            agent_slices(text, "from your agents"),
            vec![
                ("- no name here", SpanKind::AgentNote),
                ("- [ ] a@robin · a task", SpanKind::AgentNote),
                ("loose words", SpanKind::AgentNote),
            ]
        );
    }

    #[test]
    fn the_agent_section_follows_the_vaults_heading() {
        let text = "## From your agents\n- a@robin · Old.\n## Agentes\n- a@robin · New.\n";
        assert_eq!(
            agent_slices(text, " Agentes "),
            vec![
                ("- a@robin · ", SpanKind::AgentName("robin".into())),
                ("New.", SpanKind::AgentNote),
            ]
        );
        assert_eq!(agent_section(text, "Other"), None);
        assert_eq!(agent_section(text, ""), None);
    }

    #[test]
    fn a_fenced_agent_heading_is_text() {
        let text = "```\n## From your agents\n- a@robin · Done.\n```\n";
        assert_eq!(agent_section(text, "From your agents"), None);
        let text = "# From your agents\n- a@robin · Done.\n";
        assert_eq!(agent_section(text, "From your agents"), None);
    }

    #[test]
    fn heading_levels_conceal_marker_and_colour_text() {
        assert_eq!(
            slices("# Title"),
            vec![("# ", SpanKind::Marker), ("Title", SpanKind::Heading(1))]
        );
        assert_eq!(
            slices("### Deep"),
            vec![("### ", SpanKind::Marker), ("Deep", SpanKind::Heading(3))]
        );
        assert_eq!(
            slices("##\t Tabbed  "),
            vec![
                ("##\t ", SpanKind::Marker),
                ("Tabbed", SpanKind::Heading(2))
            ]
        );
    }

    #[test]
    fn heading_marker_offsets_are_line_absolute() {
        let text = "plain\n## Two\n";
        assert_eq!(
            spans(text),
            vec![(6..9, SpanKind::Marker), (9..12, SpanKind::Heading(2)),]
        );
    }

    #[test]
    fn malformed_headings_are_left_alone() {
        assert_eq!(spans("#tag"), vec![(0..4, SpanKind::Tag)]);
        assert_eq!(spans("#"), vec![]);
        assert_eq!(spans("##   "), vec![]);
        assert_eq!(spans("####### seven"), vec![]);
        assert_eq!(spans("    # indented code"), vec![]);
    }

    #[test]
    fn tags_are_coloured_where_the_shared_grammar_finds_them() {
        assert_eq!(
            slices("wine #health/alcohol, (#late)"),
            vec![("#health/alcohol", SpanKind::Tag), ("#late", SpanKind::Tag)]
        );
        assert_eq!(
            slices("- [ ] ate late #health"),
            vec![
                ("- ", SpanKind::Marker),
                ("[ ]", SpanKind::Checkbox(false)),
                ("#health", SpanKind::Tag),
            ]
        );
        assert_eq!(
            slices("## Health #health"),
            vec![
                ("## ", SpanKind::Marker),
                ("Health #health", SpanKind::Heading(2))
            ]
        );
        assert_eq!(slices("a#b #123 https://x.com/#a"), vec![]);
        let code = slices("`#health` x");
        assert!(
            code.iter().all(|(_, kind)| *kind != SpanKind::Tag),
            "{code:?}"
        );
        assert_eq!(spans("```\n#health\n```\n"), vec![]);
        // Across lines, as the index reads the note.
        assert_eq!(
            slices("<!-- draft\n#hidden\n-->\nshown #here\n")
                .into_iter()
                .filter(|(_, kind)| *kind == SpanKind::Tag)
                .collect::<Vec<_>>(),
            vec![("#here", SpanKind::Tag)]
        );
    }

    #[test]
    fn wikilink_conceals_brackets_and_colours_target() {
        assert_eq!(
            slices("see [[daily/today]] now"),
            vec![
                ("[[", SpanKind::Marker),
                ("daily/today", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn wikilink_alias_shows_only_the_alias() {
        assert_eq!(
            slices("[[projects/thock|the app]]"),
            vec![
                ("[[projects/thock|", SpanKind::Marker),
                ("the app", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn malformed_wikilinks_are_left_alone() {
        assert_eq!(spans("[[unclosed"), vec![]);
        assert_eq!(spans("[[]]"), vec![]);
        assert_eq!(spans("[[a|]]"), vec![]);
        assert_eq!(spans("[[|b]]"), vec![]);
        assert_eq!(spans("![[embedded note]]"), vec![]);
    }

    #[test]
    fn inline_link_conceals_brackets_and_destination() {
        assert_eq!(
            slices("read [the docs](https://zed.dev/docs) today"),
            vec![
                ("[", SpanKind::Marker),
                ("the docs", SpanKind::LinkLabel),
                ("](https://zed.dev/docs)", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn inline_link_destination_may_contain_balanced_parens() {
        assert_eq!(
            slices("[wiki](https://en.wikipedia.org/wiki/Foo_(bar))"),
            vec![
                ("[", SpanKind::Marker),
                ("wiki", SpanKind::LinkLabel),
                (
                    "](https://en.wikipedia.org/wiki/Foo_(bar))",
                    SpanKind::Marker
                ),
            ]
        );
    }

    #[test]
    fn malformed_inline_links_are_left_alone() {
        assert_eq!(spans("[text]("), vec![]);
        assert_eq!(spans("[text]"), vec![]);
        assert_eq!(spans("[](url)"), vec![]);
        assert_eq!(spans("\\[not](a-link)"), vec![]);
    }

    #[test]
    fn an_image_line_folds_its_syntax_around_the_alt() {
        assert_eq!(
            slices("![whiteboard](/images/2026-10-10-0931-whiteboard.jpg)"),
            vec![
                ("!", SpanKind::ImageBang),
                ("[", SpanKind::Marker),
                ("whiteboard", SpanKind::ImageAlt),
                (
                    "](/images/2026-10-10-0931-whiteboard.jpg)",
                    SpanKind::ImageTail(true)
                ),
                (
                    "/images/2026-10-10-0931-whiteboard.jpg",
                    SpanKind::ImageSource
                ),
            ]
        );
        // Surrounding whitespace and a title are still an image line.
        assert_eq!(
            slices("  ![a](x.png \"The title\")  "),
            vec![
                ("!", SpanKind::ImageBang),
                ("[", SpanKind::Marker),
                ("a", SpanKind::ImageAlt),
                ("](x.png \"The title\")", SpanKind::ImageTail(true)),
                ("x.png", SpanKind::ImageSource),
            ]
        );
    }

    #[test]
    fn an_empty_alt_shows_the_files_stem() {
        assert_eq!(
            slices("![](/images/receipt.png)"),
            vec![
                ("!", SpanKind::ImageBang),
                ("[](/images/", SpanKind::Marker),
                ("receipt", SpanKind::ImageAlt),
                (".png)", SpanKind::ImageTail(true)),
                ("/images/receipt.png", SpanKind::ImageSource),
            ]
        );
        assert_eq!(
            slices("![](https://a.example/cover)"),
            vec![
                ("!", SpanKind::ImageBang),
                ("[](https://a.example/", SpanKind::Marker),
                ("cover", SpanKind::ImageAlt),
                (")", SpanKind::ImageTail(true)),
                ("https://a.example/cover", SpanKind::ImageSource),
            ]
        );
        assert_eq!(spans("![](.png)"), vec![]);
        assert_eq!(spans("![]()"), vec![]);
    }

    #[test]
    fn an_image_that_is_not_the_whole_line_stays_literal() {
        assert_eq!(spans("see ![alt](src.png) here"), vec![]);
        assert_eq!(spans("![alt](src.png) trailing"), vec![]);
        assert_eq!(slices("- ![alt](src.png)"), vec![("-", SpanKind::Bullet)]);
        assert_eq!(
            slices("> ![alt](src.png)"),
            vec![("> ![alt](src.png)", SpanKind::Quote)]
        );
        assert_eq!(spans("![alt](src.png"), vec![]);
        assert_eq!(spans("![[embed.png]]"), vec![]);
        assert_eq!(spans("```\n![alt](src.png)\n```\n"), vec![]);
        assert_eq!(spans("---\ncover: ![alt](src.png)\n---\n"), vec![]);
    }

    #[test]
    fn image_at_finds_the_image_line_under_an_offset() {
        let text = "intro\n![alt](/images/a.png)\n![b](c.png) tail\n";
        let image = image_at(text, 8).expect("on the image line");
        assert_eq!(&text[image.range], "![alt](/images/a.png)");
        assert_eq!(&text[image.src], "/images/a.png");
        assert_eq!(image_at(text, 2), None);
        assert_eq!(image_at(text, 30), None);
        assert_eq!(image_at("```\n![a](b.png)\n```\n", 6), None);
    }

    #[test]
    fn relative_destinations_are_still_links() {
        assert_eq!(
            slices("[note](../weekly/2026-W34.md)"),
            vec![
                ("[", SpanKind::Marker),
                ("note", SpanKind::LinkLabel),
                ("](../weekly/2026-W34.md)", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn thematic_break_conceals_the_whole_line() {
        assert_eq!(slices("___"), vec![("___", SpanKind::Rule)]);
        assert_eq!(slices("  _____\t"), vec![("  _____\t", SpanKind::Rule)]);
        assert_eq!(spans("__"), vec![]);
        assert_eq!(spans("___ text"), vec![]);
        assert_eq!(spans("---"), vec![]);
        assert_eq!(spans("***"), vec![]);
    }

    #[test]
    fn fenced_code_blocks_are_never_concealed() {
        let text = "```bash\n# not a heading\n[[not a link]]\n```\n# real\n";
        assert_eq!(
            slices(text),
            vec![("# ", SpanKind::Marker), ("real", SpanKind::Heading(1))]
        );
    }

    #[test]
    fn tilde_fences_and_longer_closers_track_state() {
        let text = "~~~\n# hidden\n~~~~\n# shown\n";
        assert_eq!(
            slices(text),
            vec![("# ", SpanKind::Marker), ("shown", SpanKind::Heading(1))]
        );
    }

    #[test]
    fn unclosed_fence_conceals_nothing_after_it() {
        let text = "```\n# hidden\n[[also hidden]]\n";
        assert_eq!(spans(text), vec![]);
    }

    #[test]
    fn inline_code_conceals_its_backticks_and_scans_nothing_inside() {
        assert_eq!(
            slices("`[[x]]`"),
            vec![
                ("`", SpanKind::Marker),
                ("[[x]]", SpanKind::Code),
                ("`", SpanKind::Marker),
            ]
        );
        assert_eq!(
            slices("a `[b](c)` d"),
            vec![
                ("`", SpanKind::Marker),
                ("[b](c)", SpanKind::Code),
                ("`", SpanKind::Marker),
            ]
        );
        assert_eq!(
            slices("`` [x](y) ``"),
            vec![
                ("``", SpanKind::Marker),
                (" [x](y) ", SpanKind::Code),
                ("``", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn constructs_after_an_unmatched_backtick_still_conceal() {
        assert_eq!(
            slices("tick ` then [[link]]"),
            vec![
                ("[[", SpanKind::Marker),
                ("link", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn front_matter_is_left_alone() {
        let text = "---\ntitle: [[not a link]]\n---\n# after\n";
        assert_eq!(
            slices(text),
            vec![("# ", SpanKind::Marker), ("after", SpanKind::Heading(1))]
        );
    }

    #[test]
    fn dashes_later_in_the_file_are_not_front_matter() {
        let text = "# first\n---\n[[link]]\n";
        assert_eq!(
            slices(text),
            vec![
                ("# ", SpanKind::Marker),
                ("first", SpanKind::Heading(1)),
                ("[[", SpanKind::Marker),
                ("link", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn links_inside_headings_conceal_their_markers() {
        assert_eq!(
            slices("## see [[target|it]]"),
            vec![
                ("## ", SpanKind::Marker),
                ("see [[target|it]]", SpanKind::Heading(2)),
                ("[[target|", SpanKind::Marker),
                ("it", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn multiple_links_on_one_line_all_conceal() {
        assert_eq!(
            slices("[[a]] and [b](c)"),
            vec![
                ("[[", SpanKind::Marker),
                ("a", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
                ("[", SpanKind::Marker),
                ("b", SpanKind::LinkLabel),
                ("](c)", SpanKind::Marker),
            ]
        );
    }

    /// The `(construct, label, target-or-destination)` slices of every link
    /// on `line`.
    fn links(line: &str) -> Vec<(&str, &str, Option<&str>)> {
        inline_links(line)
            .into_iter()
            .map(|link| {
                let dest = link
                    .wikilink_target
                    .or(link.destination)
                    .map(|range| &line[range]);
                (&line[link.range], &line[link.label], dest)
            })
            .collect()
    }

    #[test]
    fn inline_links_reports_both_link_forms_with_their_destinations() {
        assert_eq!(
            links("see [[notes/spec|the spec]] and [docs](https://a.example \"T\")"),
            vec![
                ("[[notes/spec|the spec]]", "the spec", Some("notes/spec")),
                (
                    "[docs](https://a.example \"T\")",
                    "docs",
                    Some("https://a.example \"T\"")
                ),
            ]
        );
    }

    #[test]
    fn inline_links_skips_excluded_and_malformed_constructs() {
        assert_eq!(
            links("a `[[x]]` b <!-- [y](z) --> [[ok]]"),
            vec![("[[ok]]", "ok", Some("ok"))]
        );
        assert_eq!(links("![[embed]] ![alt](src) [[unclosed"), vec![]);
    }

    /// The `(construct, struck text)` slices of every strikethrough on `line`.
    fn struck(line: &str) -> Vec<(&str, &str)> {
        inline_strikethroughs(line)
            .into_iter()
            .map(|run| (&line[run.range], &line[run.text]))
            .collect()
    }

    #[test]
    fn strikethrough_conceals_its_delimiters_and_marks_the_text() {
        assert_eq!(
            slices("drop ~~this plan~~ today"),
            vec![
                ("~~", SpanKind::Marker),
                ("this plan", SpanKind::Strikethrough),
                ("~~", SpanKind::Marker),
            ]
        );
        assert_eq!(
            struck("~~one~~ and ~~two~~"),
            vec![("~~one~~", "one"), ("~~two~~", "two")]
        );
    }

    #[test]
    fn malformed_strikethroughs_are_left_alone() {
        for line in [
            "~~unclosed",
            "~~~~",
            "~~ padded ~~",
            "~~trailing space ~~",
            "~~~three~~~",
            "\\~~escaped~~",
            "a `~~code~~` b",
            "<!-- ~~comment~~ -->",
            "tilde ~ alone",
        ] {
            assert_eq!(struck(line), vec![], "{line:?}");
        }
    }

    #[test]
    fn strikethrough_spans_a_link_but_never_reads_one_as_a_delimiter() {
        assert_eq!(
            struck("~~see [docs](https://a.example)~~"),
            vec![(
                "~~see [docs](https://a.example)~~",
                "see [docs](https://a.example)"
            )]
        );
        // The `~~` here is part of the destination, not a delimiter.
        assert_eq!(struck("[a](https://a.example/~~x~~)"), vec![]);
    }

    #[test]
    fn a_struck_task_line_keeps_its_checkbox_and_links() {
        assert_eq!(
            slices("- [ ] ~~read [[notes/spec]]~~\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[ ]", SpanKind::Checkbox(false)),
                ("[[", SpanKind::Marker),
                ("notes/spec", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
                ("~~", SpanKind::Marker),
                ("read [[notes/spec]]", SpanKind::Strikethrough),
                ("~~", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn tilde_fences_are_not_strikethroughs() {
        assert_eq!(spans("~~~\n~~struck~~\n~~~\n"), vec![]);
    }

    /// The `(construct, target)` slices of the wikilink at `offset`.
    fn reference(text: &str, offset: usize) -> Option<(&str, &str)> {
        wikilink_at(text, offset)
            .map(|reference| (&text[reference.range.clone()], &text[reference.target]))
    }

    #[test]
    fn wikilink_at_finds_the_construct_from_any_of_its_columns() {
        let text = "see [[wiki]] end";
        for offset in 4..12 {
            assert_eq!(
                reference(text, offset),
                Some(("[[wiki]]", "wiki")),
                "offset {offset}"
            );
        }
        assert_eq!(reference(text, 3), None);
        assert_eq!(reference(text, 12), None);
    }

    #[test]
    fn wikilink_at_returns_the_target_of_an_aliased_link() {
        let text = "[[projects/thock|the app]]";
        // On the alias, on the pipe, and on the brackets all count.
        for offset in [0, 10, 16, 20, 25] {
            assert_eq!(
                reference(text, offset),
                Some(("[[projects/thock|the app]]", "projects/thock")),
                "offset {offset}"
            );
        }
    }

    #[test]
    fn wikilink_at_honours_the_conceal_exclusions() {
        assert_eq!(reference("```\n[[x]]\n```\n", 6), None);
        assert_eq!(reference("a `[[x]]` b", 4), None);
        assert_eq!(reference("![[embed]]", 4), None);
        assert_eq!(reference("---\nkey: [[x]]\n---\n", 10), None);
        assert_eq!(reference("[[unclosed", 1), None);
    }

    #[test]
    fn wikilink_at_respects_line_boundaries() {
        let text = "plain\n[[a]]\n[[b]]\n";
        assert_eq!(reference(text, 6), Some(("[[a]]", "a")));
        assert_eq!(reference(text, 10), Some(("[[a]]", "a")));
        // The newline after `[[a]]` is past the construct.
        assert_eq!(reference(text, 11), None);
        assert_eq!(reference(text, 12), Some(("[[b]]", "b")));
        assert_eq!(reference(text, 0), None);
        assert_eq!(reference(text, text.len() + 10), None);
    }

    #[test]
    fn wikilink_at_ignores_external_links_but_finds_later_wikilinks() {
        let text = "[docs](https://a.example) then [[note]]";
        assert_eq!(reference(text, 2), None);
        assert_eq!(reference(text, 33), Some(("[[note]]", "note")));
    }

    #[test]
    fn task_checkboxes_conceal_the_brackets_and_carry_their_state() {
        // The bullet and its space fold away with the brackets: the box is
        // marker enough (V43 §7.3).
        assert_eq!(
            slices("- [ ] open task\n"),
            vec![("- ", SpanKind::Marker), ("[ ]", SpanKind::Checkbox(false)),]
        );
        assert_eq!(
            slices("* [x] done\n+ [X] also done\n"),
            vec![
                ("* ", SpanKind::Marker),
                ("[x]", SpanKind::Checkbox(true)),
                (" done", SpanKind::DoneTask),
                ("+ ", SpanKind::Marker),
                ("[X]", SpanKind::Checkbox(true)),
                (" also done", SpanKind::DoneTask),
            ]
        );
        // Nested tasks are tasks, and an empty task is still a checkbox.
        assert_eq!(
            slices("    - [ ] nested\n"),
            vec![("- ", SpanKind::Marker), ("[ ]", SpanKind::Checkbox(false)),]
        );
        assert_eq!(
            slices("- [ ]\n"),
            vec![("- ", SpanKind::Marker), ("[ ]", SpanKind::Checkbox(false)),]
        );
        // A plain item keeps its bullet.
        assert_eq!(slices("- item\n"), vec![("-", SpanKind::Bullet)]);
    }

    fn task_time(label: &str, done: bool) -> SpanKind {
        SpanKind::TaskTime {
            label: label.into(),
            done,
        }
    }

    #[test]
    fn times_are_spans_the_planner_would_read() {
        assert_eq!(
            slices("20:29 · I'm tired\n"),
            vec![("20:29", SpanKind::JournalTime)]
        );
        assert_eq!(
            slices("20:29 I'm tired\n"),
            vec![],
            "no middle dot, no entry"
        );
        assert_eq!(slices("9:5 · x\n"), vec![], "not a time");
        assert_eq!(
            slices("- [ ] 09:00 - 11:00 Misc\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[ ]", SpanKind::Checkbox(false)),
                ("09:00 - 11:00", task_time("09:00–11:00", false)),
            ]
        );
        assert_eq!(
            slices("- [x] 15:00 Call\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[x]", SpanKind::Checkbox(true)),
                (" 15:00 Call", SpanKind::DoneTask),
                ("15:00", task_time("15:00", true)),
            ]
        );
        assert_eq!(
            slices("- [x] 10:00 - 11:00 Test\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[x]", SpanKind::Checkbox(true)),
                (" 10:00 - 11:00 Test", SpanKind::DoneTask),
                ("10:00 - 11:00", task_time("10:00–11:00", true)),
            ],
            "a ticked task's time is still a pill, a muted one"
        );
        for (line, token) in [
            ("- [ ] 09:00 – 10:30 En dash\n", "09:00 – 10:30"),
            ("- [ ] 09:00 — 10:30 Em dash\n", "09:00 — 10:30"),
            ("- [ ] 09:00 to 10:30 Words\n", "09:00 to 10:30"),
            ("- [ ] 09:00-10:30 Tight\n", "09:00-10:30"),
        ] {
            assert_eq!(
                slices(line),
                vec![
                    ("- ", SpanKind::Marker),
                    ("[ ]", SpanKind::Checkbox(false)),
                    (token, task_time("09:00–10:30", false)),
                ],
                "every separator the planner reads draws as an en dash"
            );
        }
        assert_eq!(
            slices("- [ ] 9:00 - 24:00 Late\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[ ]", SpanKind::Checkbox(false)),
                ("9:00 - 24:00", task_time("9:00–24:00", false)),
            ],
            "the times read as typed"
        );
        assert_eq!(
            slices("- [ ] 09:00x not a time\n"),
            vec![("- ", SpanKind::Marker), ("[ ]", SpanKind::Checkbox(false))],
            "the planner would not read it either"
        );
        assert_eq!(
            slices("- 09:00 plain item\n"),
            vec![("-", SpanKind::Bullet)],
            "only tasks carry a time"
        );
    }

    #[test]
    fn checkbox_lookalikes_are_left_alone() {
        for line in [
            "[ ] no bullet\n",
            "-[ ] no space after the bullet\n",
            "- [] empty brackets\n",
            "- [y] not a state\n",
            "- [ ]text with no gap\n",
            "1. [ ] ordered lists are not task lists here\n",
            "```\n- [ ] in a fence\n```\n",
        ] {
            // The bullet of a lookalike is still a bullet; the point is that
            // nothing on the line reads as a checkbox.
            assert!(
                !spans(line)
                    .iter()
                    .any(|(_, kind)| matches!(kind, SpanKind::Checkbox(_))),
                "{line:?}"
            );
        }
    }

    #[test]
    fn a_task_line_still_scans_its_links() {
        assert_eq!(
            slices("- [x] read [[notes/spec]]\n"),
            vec![
                ("- ", SpanKind::Marker),
                ("[x]", SpanKind::Checkbox(true)),
                (" read [[notes/spec]]", SpanKind::DoneTask),
                ("[[", SpanKind::Marker),
                ("notes/spec", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn emphasis_conceals_its_delimiters_and_styles_the_text() {
        assert_eq!(
            slices("a *word* here"),
            vec![
                ("*", SpanKind::Marker),
                ("word", SpanKind::Italic),
                ("*", SpanKind::Marker),
            ]
        );
        assert_eq!(
            slices("**loud**"),
            vec![
                ("**", SpanKind::Marker),
                ("loud", SpanKind::Bold),
                ("**", SpanKind::Marker),
            ]
        );
        assert_eq!(
            slices("***both***"),
            vec![
                ("***", SpanKind::Marker),
                ("both", SpanKind::Bold),
                ("both", SpanKind::Italic),
                ("***", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn underscore_emphasis_needs_word_boundaries() {
        assert_eq!(
            slices("_soft_"),
            vec![
                ("_", SpanKind::Marker),
                ("soft", SpanKind::Italic),
                ("_", SpanKind::Marker),
            ]
        );
        // The shapes a note is full of: identifiers, paths, and arithmetic.
        assert_eq!(spans("snake_case_name"), vec![]);
        assert_eq!(spans("https://a.example/a_b_c"), vec![]);
        assert_eq!(spans("2*3*4"), vec![]);
    }

    #[test]
    fn nested_emphasis_stacks_its_styles() {
        assert_eq!(
            slices("**bold *and italic* here**"),
            vec![
                ("**", SpanKind::Marker),
                ("bold *and italic* here", SpanKind::Bold),
                ("**", SpanKind::Marker),
                ("*", SpanKind::Marker),
                ("and italic", SpanKind::Italic),
                ("*", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn malformed_emphasis_is_left_alone() {
        assert_eq!(slices("* not a delimiter"), vec![("*", SpanKind::Bullet)]);
        assert_eq!(spans("*unclosed"), vec![]);
        assert_eq!(spans("*trailing space *"), vec![]);
        assert_eq!(spans("\\*escaped*"), vec![]);
        assert_eq!(spans("****too many****"), vec![]);
        assert_eq!(spans("**"), vec![]);
    }

    #[test]
    fn emphasis_never_reads_a_delimiter_inside_another_construct() {
        // The `*`s belong to the destination and to the code span.
        assert_eq!(
            slices("[a](https://a.example/*x*)"),
            vec![
                ("[", SpanKind::Marker),
                ("a", SpanKind::LinkLabel),
                ("](https://a.example/*x*)", SpanKind::Marker),
            ]
        );
        assert_eq!(
            slices("`*x*`"),
            vec![
                ("`", SpanKind::Marker),
                ("*x*", SpanKind::Code),
                ("`", SpanKind::Marker),
            ]
        );
        // Emphasis may still span a link, which keeps its own colour.
        assert_eq!(
            slices("*see [docs](https://a.example)*"),
            vec![
                ("[", SpanKind::Marker),
                ("docs", SpanKind::LinkLabel),
                ("](https://a.example)", SpanKind::Marker),
                ("*", SpanKind::Marker),
                ("see [docs](https://a.example)", SpanKind::Italic),
                ("*", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn emphasis_inside_a_heading_keeps_both() {
        assert_eq!(
            slices("## a **strong** title"),
            vec![
                ("## ", SpanKind::Marker),
                ("a **strong** title", SpanKind::Heading(2)),
                ("**", SpanKind::Marker),
                ("strong", SpanKind::Bold),
                ("**", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn list_bullets_conceal_their_marker() {
        assert_eq!(
            slices("- milk\n* eggs\n+ flour\n"),
            vec![
                ("-", SpanKind::Bullet),
                ("*", SpanKind::Bullet),
                ("+", SpanKind::Bullet),
            ]
        );
        assert_eq!(slices("    - nested\n"), vec![("-", SpanKind::Bullet)]);
    }

    #[test]
    fn bullet_lookalikes_are_left_alone() {
        // No gap after the marker, an ordered list, a break, and emphasis.
        assert_eq!(spans("-not a list\n"), vec![]);
        assert_eq!(spans("1. ordered\n"), vec![]);
        assert_eq!(spans("* * *\n"), vec![]);
        assert_eq!(spans("- - -\n"), vec![]);
        assert_eq!(spans("```\n- fenced\n```\n"), vec![]);
    }

    #[test]
    fn a_bullet_line_still_scans_its_markup() {
        assert_eq!(
            slices("- read **now**\n"),
            vec![
                ("-", SpanKind::Bullet),
                ("**", SpanKind::Marker),
                ("now", SpanKind::Bold),
                ("**", SpanKind::Marker),
            ]
        );
    }

    #[test]
    fn blockquotes_colour_the_whole_line_marker_included() {
        assert_eq!(
            slices("> quoted\ntail\n"),
            vec![("> quoted", SpanKind::Quote)]
        );
        assert_eq!(slices(">> deeper\n"), vec![(">> deeper", SpanKind::Quote)]);
        // The line's own markup is still scanned underneath the quote colour.
        assert_eq!(
            slices("> see [[note]]\n"),
            vec![
                ("> see [[note]]", SpanKind::Quote),
                ("[[", SpanKind::Marker),
                ("note", SpanKind::WikilinkLabel),
                ("]]", SpanKind::Marker),
            ]
        );
        assert_eq!(spans("not > a quote\n"), vec![]);
    }

    #[test]
    fn html_comments_are_concealed_whole() {
        assert_eq!(
            slices("task <!--gmail:9f2c--> tail\n"),
            vec![("<!--gmail:9f2c-->", SpanKind::Marker)]
        );
        assert_eq!(
            slices("<!--a--> mid <!--b-->\n"),
            vec![
                ("<!--a-->", SpanKind::Marker),
                ("<!--b-->", SpanKind::Marker)
            ]
        );
        // The empty comment closes on its own dashes.
        assert_eq!(slices("<!---->\n"), vec![("<!---->", SpanKind::Marker)]);
    }

    #[test]
    fn unclosed_and_multi_line_comments_stay_visible() {
        assert_eq!(spans("half <!-- open\n"), vec![]);
        assert_eq!(spans("<!--\nspanning\n-->\n"), vec![]);
        assert_eq!(
            slices("a `<!--code-->` b\n"),
            vec![
                ("`", SpanKind::Marker),
                ("<!--code-->", SpanKind::Code),
                ("`", SpanKind::Marker),
            ]
        );
        assert_eq!(spans("```\n<!--fenced-->\n```\n"), vec![]);
    }

    #[test]
    fn markup_inside_a_comment_is_not_scanned_separately() {
        assert_eq!(
            slices("note <!-- [[hidden]] [text](url) -->\n"),
            vec![("<!-- [[hidden]] [text](url) -->", SpanKind::Marker)]
        );
        assert_eq!(wikilink_at("note <!-- [[hidden]] -->", 13), None);
    }

    const EMAIL: &str = "---\n\
        source:   gmail\n\
        capture:  8f3c21ab9d04\n\
        captured: 2026-08-28T09:12:44-07:00\n\
        title:    Renewal quote\n\
        from:     Marta Reyes <marta@acmeinsure.com>\n\
        link:     https://mail.google.com/mail/u/d@e.com/#all/198f\n\
        ---\n\
        \n\
        # Renewal quote\n\
        \n\
        ## Marta Reyes <marta@acmeinsure.com> — 2026-08-26 14:02\n\
        \n\
        Hi Diego,\n\
        \n\
        ## Diego Tavares <diego.exodo@gmail.com> — 2026-08-27 08:41\n\
        \n\
        Can we bump the rider?\n\
        \n\
        On Wed, Marta wrote:\n\
        > premium comes to $1,284/yr\n\
        > down 4% from last year\n";

    fn spans_of<'a>(plan: &'a EmailPlan, text: &'a str, kind: SpanKind) -> Vec<&'a str> {
        plan.spans
            .iter()
            .filter(|span| span.kind == kind)
            .map(|span| &text[span.range.clone()])
            .collect()
    }

    #[test]
    fn email_plan_requires_a_mail_source() {
        assert_eq!(email_plan("# plain note\n", None), None);
        assert_eq!(email_plan("---\nsource: tasks\n---\nbody\n", None), None);
        assert_eq!(
            email_plan("---\nsource: gmail\nbody without close\n", None),
            None
        );
        assert!(email_plan("---\nsource: gmail\n---\nbody\n", None).is_some());
    }

    #[test]
    fn email_envelope_hides_machinery_and_styles_the_rest() {
        let plan = email_plan(EMAIL, None).unwrap();
        let hidden = spans_of(&plan, EMAIL, SpanKind::EmailHidden);
        assert_eq!(hidden.len(), 6, "{hidden:?}");
        assert!(hidden[0].starts_with("---\n"));
        assert!(hidden[1].starts_with("source:") && hidden[1].ends_with('\n'));
        assert!(hidden[4].starts_with("title:"));
        assert!(hidden[5].starts_with("---"));

        // The envelope's `from:` value plus both header senders — no
        // account, so nothing tints as own.
        assert_eq!(
            spans_of(&plan, EMAIL, SpanKind::EmailSender(false)),
            vec![
                "Marta Reyes <marta@acmeinsure.com>",
                "Marta Reyes <marta@acmeinsure.com>",
                "Diego Tavares <diego.exodo@gmail.com>",
            ]
        );
        assert_eq!(
            spans_of(&plan, EMAIL, SpanKind::EmailLink),
            vec!["link:     https://mail.google.com/mail/u/d@e.com/#all/198f"]
        );
        // The `from:` key is muted chrome, the header dates too.
        let muted = spans_of(&plan, EMAIL, SpanKind::EmailDate);
        assert!(muted.contains(&"from:"), "{muted:?}");
        assert!(muted.contains(&" — 2026-08-26 14:02"), "{muted:?}");
    }

    #[test]
    fn email_messages_split_sender_and_body_and_tint_own_replies() {
        let plan = email_plan(EMAIL, Some("diego.exodo@gmail.com")).unwrap();
        assert_eq!(plan.messages.len(), 2);
        assert!(!plan.messages[0].own);
        assert!(plan.messages[1].own);
        assert_eq!(
            spans_of(&plan, EMAIL, SpanKind::EmailSender(true)),
            vec!["Diego Tavares <diego.exodo@gmail.com>"]
        );
        assert_eq!(
            spans_of(&plan, EMAIL, SpanKind::EmailMarker(false)),
            vec!["## "]
        );

        // No Heading(2) or heading-marker span survives on header lines.
        assert!(spans_of(&plan, EMAIL, SpanKind::Heading(2)).is_empty());
        assert_eq!(
            spans_of(&plan, EMAIL, SpanKind::Heading(1)),
            vec!["Renewal quote"]
        );

        // Body: from the header line's end to the line before the next
        // header (or the file's last line).
        let first = &plan.messages[0];
        assert_eq!(
            &EMAIL[first.header_line.clone()],
            "## Marta Reyes <marta@acmeinsure.com> — 2026-08-26 14:02"
        );
        assert_eq!(&EMAIL[first.body.clone()], "\n\nHi Diego,\n");
        let second = &plan.messages[1];
        assert!(EMAIL[second.body.clone()].ends_with("> down 4% from last year"));
    }

    #[test]
    fn email_quotes_crease_with_their_attribution() {
        let plan = email_plan(EMAIL, None).unwrap();
        assert_eq!(plan.quotes.len(), 1);
        assert_eq!(
            &EMAIL[plan.quotes[0].clone()],
            "On Wed, Marta wrote:\n> premium comes to $1,284/yr\n> down 4% from last year"
        );
        let quote_lines = spans_of(&plan, EMAIL, SpanKind::EmailQuote);
        assert_eq!(quote_lines.len(), 3);

        // A single quoted line colours but never creases.
        let one = "---\nsource: gmail\n---\n## A — 1\n\nx\n> lone quote\ntail\n";
        let plan = email_plan(one, None).unwrap();
        assert!(plan.quotes.is_empty());
        assert_eq!(
            spans_of(&plan, one, SpanKind::EmailQuote),
            vec!["> lone quote"]
        );
    }

    #[test]
    fn email_headers_inside_fences_are_not_messages() {
        let text = "---\nsource: gmail\n---\n\n```\n## Not a message — ever\n```\n\nbody\n";
        let plan = email_plan(text, None).unwrap();
        assert!(plan.messages.is_empty());

        // A `##` heading without the em-dash tail is all sender — a
        // hand-added section still reads as a section.
        let text = "---\nsource: gmail\n---\n\n## Notes\n\nplain\n";
        let plan = email_plan(text, None).unwrap();
        assert_eq!(plan.messages.len(), 1);
        assert_eq!(
            spans_of(&plan, text, SpanKind::EmailSender(false)),
            vec!["Notes"]
        );
    }

    #[test]
    fn crlf_lines_keep_offsets_and_exclude_the_carriage_return() {
        let text = "# a\r\n[[b]]\r\n";
        let all = conceal_spans(text);
        for span in &all {
            assert!(!text[span.range.clone()].contains('\r'));
        }
        assert_eq!(
            all.iter()
                .map(|span| &text[span.range.clone()])
                .collect::<Vec<_>>(),
            vec!["# ", "a", "[[", "b", "]]"]
        );
    }

    #[test]
    fn prose_excludes_code_comments_fences_and_front_matter() {
        let text = "---\nkey: (@\n---\nplain (@ `code (@` <!-- (@ -->\n```\n(@\n```\n";
        let offset = |needle: &str, from: usize| text[from..].find(needle).unwrap() + from;
        assert!(!is_prose_at(text, offset("(@", 0)));
        let plain = offset("plain", 0);
        assert!(is_prose_at(text, offset("(@", plain)));
        assert!(!is_prose_at(text, offset("(@", offset("`code", plain))));
        assert!(!is_prose_at(text, offset("(@", offset("<!--", plain))));
        assert!(!is_prose_at(text, offset("(@", offset("```", plain))));
    }

    #[test]
    fn list_prefix_runs_from_the_indent_to_the_text() {
        assert_eq!(list_prefix("- buy milk"), Some(0..2));
        assert_eq!(list_prefix("- [ ] buy milk"), Some(0..6));
        assert_eq!(list_prefix("- [x] done"), Some(0..6));
        assert_eq!(list_prefix("  * [ ]  nested"), Some(2..9));
        assert_eq!(list_prefix("\t+ tabbed"), Some(1..3));
        assert_eq!(list_prefix("- [ ] "), Some(0..6));
        assert_eq!(list_prefix("- [ ]"), Some(0..5));
        assert_eq!(list_prefix("- "), Some(0..2));
        assert_eq!(list_prefix("- [ ]x not a task"), Some(0..2));
    }

    #[test]
    fn look_alikes_have_no_list_prefix() {
        assert_eq!(list_prefix("plain text"), None);
        assert_eq!(list_prefix("-not a bullet"), None);
        assert_eq!(list_prefix("*emphasis*"), None);
        assert_eq!(list_prefix("- - -"), None);
        assert_eq!(list_prefix("1. numbered"), None);
        assert_eq!(list_prefix("> - quoted"), None);
        assert_eq!(list_prefix(""), None);
    }

    #[test]
    fn toggling_a_task_flips_the_mark_alone() {
        assert_eq!(toggle_task_edit("- [ ] buy"), Some((3..4, "x")));
        assert_eq!(toggle_task_edit("- [x] buy"), Some((3..4, " ")));
        assert_eq!(toggle_task_edit("  - [X] nested"), Some((5..6, " ")));
        assert_eq!(toggle_task_edit("- [ ]"), Some((3..4, "x")));
    }

    #[test]
    fn non_tasks_have_nothing_to_toggle() {
        assert_eq!(toggle_task_edit("- buy"), None);
        assert_eq!(toggle_task_edit("[ ] no bullet"), None);
        assert_eq!(toggle_task_edit("- [y] other"), None);
        assert_eq!(toggle_task_edit("- [ ]x"), None);
        assert_eq!(toggle_task_edit(""), None);
    }

    #[test]
    fn every_block_replaces_every_prefix() {
        let blocks = [
            (Block::Task, "- [ ] "),
            (Block::Bullet, "- "),
            (Block::Numbered, "1. "),
            (Block::Heading(1), "# "),
            (Block::Heading(2), "## "),
            (Block::Heading(3), "### "),
            (Block::Quote, "> "),
        ];
        let existing = [
            "", "- ", "* ", "- [ ] ", "- [x] ", "1. ", "12) ", "# ", "### ", "> ", ">",
        ];
        for (block, prefix) in blocks {
            for old in existing {
                let line = format!("{old}buy milk");
                let cursor = line.len();
                let (new_line, new_cursor) = apply_block(&line, block, cursor);
                assert_eq!(
                    new_line,
                    format!("{prefix}buy milk"),
                    "{old:?} as {block:?}"
                );
                assert_eq!(new_cursor, new_line.len(), "{old:?} as {block:?}");
            }
        }
    }

    #[test]
    fn a_block_keeps_the_indent_and_the_cursor_on_its_character() {
        assert_eq!(
            apply_block("  - buy milk", Block::Task, 6),
            ("  - [ ] buy milk".to_string(), 10)
        );
        assert_eq!(
            apply_block("## Notes", Block::Quote, 3),
            ("> Notes".to_string(), 2)
        );
        assert_eq!(
            apply_block("- [ ] buy", Block::Heading(2), 1),
            ("## buy".to_string(), 3)
        );
        assert_eq!(
            apply_block("", Block::Heading(2), 0),
            ("## ".to_string(), 3)
        );
        assert_eq!(apply_block("\t", Block::Bullet, 1), ("\t- ".to_string(), 3));
    }

    #[test]
    fn text_that_looks_like_a_prefix_stays_text() {
        assert_eq!(
            apply_block("#tag here", Block::Bullet, 0),
            ("- #tag here".to_string(), 2)
        );
        assert_eq!(
            apply_block("1.5 litres", Block::Bullet, 0),
            ("- 1.5 litres".to_string(), 2)
        );
    }

    /// The `/` query's offset in `text` for a cursor at `offset`, combined
    /// the way the completion provider combines it.
    fn slash_trigger(text: &str, offset: usize) -> Option<usize> {
        let line_start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
        let line_end = text[offset..]
            .find('\n')
            .map_or(text.len(), |index| offset + index);
        let line = &text[line_start..line_end];
        let slash = slash_query_start(line, offset - line_start)?;
        BlockState::after(&text[..line_start])
            .is_content(line)
            .then_some(line_start + slash)
    }

    #[test]
    fn block_state_tracks_fences_and_front_matter() {
        assert!(BlockState::after("").is_content("text"));
        assert!(!BlockState::after("").is_content("```"));
        assert!(!BlockState::after("```\n").is_content("code"));
        assert!(!BlockState::after("```\n").is_content("```"));
        assert!(BlockState::after("```\ncode\n```\n").is_content("text"));
        assert!(!BlockState::after("~~~~\n```\n").is_content("text"));
        assert!(!BlockState::after("---\ntitle: x\n").is_content("text"));
        assert!(BlockState::after("---\ntitle: x\n---\n").is_content("text"));
        assert!(!BlockState::after("").is_content("---"));
        assert!(BlockState::after("text\n").is_content("---"));
        assert!(BlockState::after("```\r\ncode\r\n```\r\n").is_content("text"));
    }

    #[test]
    fn block_state_ignores_the_unfinished_last_line() {
        assert_eq!(BlockState::after("```"), BlockState::default());
        assert_eq!(BlockState::after("a\n```"), BlockState::after("a\n"));
    }

    #[test]
    fn a_slash_opens_a_query_at_the_line_start_or_after_a_space() {
        assert_eq!(slash_trigger("/", 1), Some(0));
        assert_eq!(slash_trigger("/h2", 3), Some(0));
        assert_eq!(slash_trigger("  /todo", 7), Some(2));
        assert_eq!(slash_trigger("- buy milk /h2", 14), Some(11));
        assert_eq!(slash_trigger("first\n/quo", 10), Some(6));
        assert_eq!(slash_trigger("1 / 2", 3), Some(2));
    }

    #[test]
    fn a_slash_in_prose_is_text() {
        assert_eq!(slash_trigger("and/or", 6), None);
        assert_eq!(slash_trigger("and/", 4), None);
        assert_eq!(slash_trigger("1 / 2", 5), None);
        assert_eq!(slash_trigger("1 / ", 4), None);
        assert_eq!(slash_trigger("/usr/bin", 8), None);
        assert_eq!(slash_trigger("see https://x.com/", 18), None);
        assert_eq!(slash_trigger("/h2.", 4), None);
    }

    #[test]
    fn a_slash_in_code_or_a_link_is_text() {
        assert_eq!(slash_trigger("```\n/", 5), None);
        assert_eq!(slash_trigger("a `b /c` d", 7), None);
        assert_eq!(slash_trigger("see [[notes /", 13), None);
        assert_eq!(slash_trigger("see [[notes /h]]", 14), None);
        assert_eq!(slash_trigger("[a](b /c)", 8), None);
        assert_eq!(slash_trigger("[a](b /", 7), None);
        assert_eq!(slash_trigger("---\ntitle: /\n---", 12), None);
        assert_eq!(slash_trigger("[[a]] /b", 8), Some(6));
    }
}
