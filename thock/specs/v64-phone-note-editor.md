# Thock V64 - The day is one document on the phone

**Status:** Implemented on `ios-improve` (2026-12-24): pull request #235, TestFlight build 36, by-hand checks pending.
**Owner:** Diego · **Date:** 2026-12-24
**Companion docs:** `v33-iphone-companion.md` §5, §8, §9, §14 (the canvas, the editor, the journal,
the write contract), `v34-vault-sync-api.md` §7, §8 (write kinds and how they apply),
`v46-phone-edit-in-place.md` (what this replaces on the day and the week), `v10-markdown-conceal.md`
and `v24-inline-markdown-conceal.md` (the desk's conceal mode, which this mirrors)

---

## 1. Summary

Diego, on the phone app: *"I want it to work similarly to the desk, where the note edits as a file
and lines get rendered when a line loses focus. Forget all the initial ideas that limit what can
be edited and try to interpret what the user is typing to decide where it fits."*

The day and the week stop being cards with doors into sheets. The canvas **is** the note file, in
file order, in one text view whose storage holds the Markdown source character for character.
Rendering is a styling pass over that source: syntax is hidden, never replaced. Tap anywhere and
you are typing there, as in Apple Notes. Saving turns the difference between what the editor
opened and what it holds into the phone's ordinary writes (`replace_line`, `append`,
`remove_line`, `replace_section`), each one checked by running the shared applier before it is
queued, so the desk ends with exactly the text the phone shows.

## 2. Goals and non-goals

- One editor for the day and the week: no cards, no "Add a line" rows, no section or journal
  sheets, no *Edit this line* sheet.
- Lines the person did not touch round-trip byte for byte. Nothing is reflowed, escaped or
  re-serialised. What is saved is what was typed.
- The agent's sections, calendar lines and the desk's reminder copies cannot be changed by
  accident; everything else the person wrote is text they can edit.
- No new write kinds and no change to `crates/thock-sync-core`: the contract already has what this
  needs (§6).
- Non-goals: the capture, clip, inbox-edit and Ask editors (they keep `RichTextEditor`, sharing
  only the keyboard bar's definition); editing tables as grids; numbered-list renumbering; editing front matter on the phone.

## 3. The screen

```
 TODAY · WEEK 52                                        ···
 Thursday, December 24  ⌄
 ( Inbox 2 ) ( Backlog 4 ) ( Reminders 1 overdue )         <- pills, fade at the edge

 JOURNAL ─────────────────────────────────────────────
 Slept badly, but the morning walk fixed it 🌤️. …
 13:02  Noticed I keep saying yes to things on Thursdays.

 DAY PLANNER ──────────────────────────── 1 of 5 ──
 ☑ 08:00–08:30  Morning walk 🚶
 ☐ Buy a birthday card for Dad 🎂
 Calendar
 ☑ 10:00–10:30  Standup
```

- The header (eyebrow, title, chevron to the calendar, `…`) is unchanged and scrolls with the note.
  The `…` button is part of the header, so it scrolls away with the date rather than floating over
  the note's lines (round 3). The whole date line, margin to margin and at least 44 pt tall, opens
  the calendar; the eyebrow and the chevron take the section labels' muted colour, and the `…` is
  drawn larger (council round 4), centred on the title's first line, level with its chevron; the
  title's chevron stays at least 24 pt clear of the dots, so the two never read as one cluster
  (council rounds 7 and 8). On any day but today, and on the week, the chip row is the same
  with a *Today* pill last, so something on screen always returns to today, the header
  keeps its shape and the other pills keep their places (council rounds 5 and 6). *Today* is the
  row's one filled pill: the amber word on the soft amber fill, no outline and no chevron, so the
  way back reads as an action, never as a status beside the counts (council round 11).
  The note's title line and front matter are not in the editor and are never written.
- Health, Energy, Inbox, Backlog and Reminders leave the middle of the note and become one row of
  pills under the header of every day and of the week, each with its old destination. A pill is a
  name and one count (*Inbox 2*, *Backlog 4* for Soon, *Reminders 1 overdue*) in its own capsule:
  a 1 pt hairline in the rule colour, no fill, the name in the muted tone and the count in amber
  (an overdue count in the warning colour), 12 pt inside each end and 8 pt between pills, so the
  row is quieter than the note; VoiceOver hears the full wording. No chevrons: a trailing one read
  as a path divider (*Inbox › Backlog › Reminders*), and the capsule already says it can be tapped
  (council round 11). The first pill's outline starts at the note's text margin. The row scrolls
  sideways and fades at the trailing edge when it runs past it (council round 1). Each pill sits
  low in a target at least 44 pt tall, its words on the centre line the plain chips had, the
  target reaching up into the title's spacing and down about halfway to the first rule; the
  targets touch, each reaching halfway to the next, so a near miss never lands in the note. What
  draws nothing above the note's first drawn line (the blank and the `___` under the title) takes
  no room, so the first rule is as far under the chips as a label is under its rule (council
  rounds 2 and 5). On the week the row sits as close under the day strip as under a day's title
  (council round 6).
- The title is one size on every day and the week: the largest of 27, 25, 23 or 21 pt at which the
  widest date (*Wednesday, September 28*) keeps its chevron 24 pt clear of the `…` (council rounds
  8 and 9), on a title row always the 27 pt line's height, so the chips under it never move between
  days. Only a large text size makes it smaller still, then it wraps, with the chevron on its last
  line (council round 2).
- The compose dock stays while the keyboard is down; while editing, the keyboard bar replaces it.
  The pill's outline is its only edge: no hairline across the screen and no tinted bar behind it
  (council round 4). The pill is filled with the page colour and a 12 pt fade of the page above
  it (about half a line) lets the note's last line go under it; a row is either clear or clearly
  clipped, never dimmed whole so a live task looks disabled. The note's bottom inset still scrolls
  its last line clear of it (council rounds 5, 6 and 7).
  It offers what the note doesn't: *Capture an idea, save a clip, or ask.* It names no journal,
  because the note is where the day is written (council round 1). The words between the links take
  the muted tone of the hint lines, so the sentence that explains them reads (council round 8).
- A tap in the blank area under the note's last line, above the dock, puts the caret on a new line
  at the end of the last section (checked in council round 8).
- On today's note the Journal's label carries *+ New entry* at its right end, where the planner
  shows its count, in amber because it is an action. A tap (a 44 pt target) puts the caret on a
  new paragraph after the last entry, above the section's closing `___`, so the first letter typed
  takes the stamp (§6 rule 4); in an empty Journal that is right under the label. A second tap
  while that line is still empty adds no other. Past days and the week don't show it, since their
  Journal takes no stamps. VoiceOver reads it as a button, *New journal entry*, after the label.
- A note that opens on a section heading (the owner's desk template starts `# Journal`, then
  `# Day planner`, with no date line) has no title: that first heading is the section, shown and
  written like any other, so its label and *New entry* appear. Only a first level-1 heading that
  names no planner or journal section is the title the header stands for.

## 4. Rendering (`NoteSyntax`, pure, in ThockKit)

`NoteSyntax.lines(of:context:)` reads each line of the note into a `SyntaxLine`: its kind, the
section it is in, whether it is protected, and two lists of UTF-16 ranges within the line:
**syntax** (hidden when the line is not the active one) and **marker** (hidden always; the gutter
stands for it). The app turns those into attributes; it never parses Markdown itself.

| Source | Rendered |
| --- | --- |
| `# x` / `## x` / `### x` | Petrona 22 / the card label (small caps, hairline above, the muted colour, with more room between the hairline and the label than between the label and its first line, council round 6) / the group name in its palette colour (`Calendar` blue), with more room above it than below and the blank line under it closed up while the caret is elsewhere, so it binds to its own rows (council round 8). `#`s are syntax: shown dim on the active line |
| `- [ ] x`, `- [x] x` | checkbox in the gutter; `- [ ] ` is a marker; done is muted and its words struck, the strike ending at the last word so a trailing emoji is not crossed out (council round 4) |
| `- [ ] ~~x~~` (every word struck, not ticked) | a dash in the box and muted text: set aside, not a done line missing its tick. VoiceOver says *Skipped*, and it counts in neither side of "n of m" |
| time after a checkbox | `Theme.mono(13)` amber, calendar blue under `### Calendar`, muted and not struck when done |
| `- x`, `* x`, `1. x` | bullet or number in the gutter, nested by indent. A bullet's words, a quote's and the agent's body share one indent (22 pt), so the page has three left edges: the margin, that indent, and a task's words (council round 7) |
| `> x` | the 2 pt rule on the margin beside the words' lines (not the spacing under them), muted text. A line written right under a quote sits a blank line's gap below it, so its caret never reads as the bar going on (council round 6) |
| `**b**`, `_i_`, `*i*`, `` `c` ``, `~~s~~` | styled; the delimiters are syntax |
| `[[note]]`, `[t](url)` | amber or blue link text; brackets and URL are syntax |
| `**13:02** · ` at the start of a Journal line | 13 pt stamp in the section labels' muted colour (council round 4); `**` and ` · ` are markers |
| a line that is only `_italic_` (the template's hint) | muted italic 15 pt |
| `<!--…-->` the person wrote, anywhere in a line | their text: drawn dim in monospace, never hidden, so what is typed after it stays after it (round 8) |
| the desk's trailing comments (`<!--rem:…-->`, `<!--gcal:…-->`, `<!--thock:…-->`) | a marker: hidden even on the active line, with the one space before it; the line's words end before it |
| a reminder's `(@date time)` | syntax, shown dim on the active line so a date can be typed; off it, drawn as its chip (*⏰ Tomorrow 09:00*, amber; overdue in the warning colour), after the last word when it fits on that line, otherwise on a line of its own under the words, measured against the text's final width (placed again whenever it changes). A line that kept its `rem:` id but lost its token shows *which day?*. A tap on the chip opens the reminder sheet, titled *Reschedule* |
| a desk-kept copy in the day's Reminders | its ` · due · [[note]]` tail hidden, *from Tue* drawn when it was carried |
| `---`, `___`, `***` | a hairline; nothing when next to an H2, which draws its own (round 8) |
| blank line | a short gap, full height while the cursor is on it |
| table, cursor elsewhere | aligned columns over the untouched source: pipes and the spaces around them take no room, each inner pipe is a tab to its column's stop, the header row muted and semibold, the delimiter row a hairline under it that ends at the last
column; body rows at the list's size and spacing; the first row starts where a paragraph would
under a label (council rounds 2, 3 and 5). A table wider than the screen stays as source |
| table with the cursor in it, fenced code | monospace in one sunken rounded block with 12 pt of padding inside and space around it, editable as source |
| an agent level-1 section | its label is a section's, on the page margin under a hairline, with "written by Thock" at the right, both in the section labels' muted colour (council rounds 4, 5 and 6). Its body is inset to the bullets' and quotes' indent (council round 7) beside a 3 pt rounded bar in that colour, heavier than a quote's rule so the two don't read alike, with no ground of its own (council rounds 2 and 6). The words run to the column's right edge (council round 3) |

**D1. The active line shows its source** (council round 1, replacing "markers stay hidden"). The
paragraph holding the cursor sits on a raised band in the soft rule's colour, the one token the
same step (about 1.15:1) off the page in both themes, so the cue reads alike in the dark and the
light (council round 7); it reaches 6 pt past the text on both sides (council round 3). The caret spans the line's own font on its baseline, not the
line box a trailing emoji makes taller, so it stays inside the band (council round 5) and shows every kind of syntax dim: headings' `#`s, inline
marks, a range's spaces, a reminder's token, and the block markers too: `- [ ] `, `- `, `1. `,
`> ` in the file's own characters (a condensed SF at 15, medium so it holds its grey on the band, council round 7, so `- [ ]` reads as hyphen, space,
brackets rather than a dash against `[]`, council round 4), in the section labels' muted colour, and a journal
stamp's `**` and ` · `. A list marker is drawn where the checkbox or bullet was (which is not
drawn on that line) and fills exactly that column: spare room widens its spaces (up to twice), and
only when it would not fit with a gap before the words are its characters kerned narrower (the
spaces inside `[ ]` give way first), and a nested item's indent spaces fill the nesting. The words and the line height never
move on focus or blur (council round 2). A tap on the shown `[ ]` still ticks. The caret still never rests inside a marker; backspace after it removes it.
The desk's trailing comments stay hidden.

## 5. Touch

- A tap on text puts the cursor there. A tap on a checkbox (the 44 pt gutter of a task line) ticks
  without moving the cursor or raising the keyboard. A tap on a time chip opens *Set a time*. A tap
  on a link in a line that is not active follows it.
- A task's row actions, *Set a time…*, *Remind me…* / *Reschedule…*, *Move to Soon* and *Remove*
  (with the undo toast), are in the keyboard bar's clock button whenever the caret is on a task,
  and also in the edit menu. A selection adds *Bold* and *Italic*, which wrap it in `**` / `_`.
  With the caret in a paragraph, the edit menu has *Line break* (a soft break, see rule 2).
- **The end of a line** (round 4) is the end of its words (`SyntaxLine.wordsEnd`): before a
  reminder token and trailing comments. A tap to the right of the line, or Cmd-Right, puts the
  caret there, and typing there goes before ` (@…)`. While the line is edited, the caret may also
  go inside the visible token, but never into or after the comments. A backspace joining a line onto
  one with such an end puts the words before it. Joining two list items puts one space between
  their words when neither side has one.
- **The edges of a hidden marker** (round 2). A caret never rests inside a marker, its first
  character included. A tap to the right of a line resolves to the start of the next line, before
  its hidden marker. When the tap was above that line's first drawn glyph, or the caret came left
  from the words, the caret goes back to the end of the line above. Otherwise it goes to where the
  words start.
- **A change inside a line never reaches into its hidden marker** (round 6): a selection that
  starts in the marker and runs into the words starts where the words do, so `- [ ] ` survives a
  selection of all the words. UIKit's smart insert and delete are off: the space it removes as
  "left over" can be the one that makes a line a task. Typing at the end of the words when a
  reminder token follows with no space between puts the space back.
- **The editor's own edits never go through system text substitution** (round 7). Every change the
  editor makes itself (a typing rule, the bar, a tick, a join, a collapse on leaving a line, Undo)
  is written straight into the text storage, with the keyboard told before and after. None goes
  through UIKit's `replace(_:withText:)`, which substitutes punctuation in what it inserts: it
  turned a re-inserted reminder id's `--` into em dashes. Each such edit is checked by
  `NoteProtection` before it is applied (a tick on a protected line and Undo's restore are the
  allowed exceptions), and the save refuses a note whose desk ids changed since its base, whatever
  path the change took. Smart dashes, quotes and insert/delete are off for typing.
- **The tail hides one space** (round 7): the separating space before a line's trailing comments.
  Any extra spaces there stay text the caret can stand after, so a backspace never skips one.
- **Undo** (round 6): the bar's Undo goes back to the note as it stood before each burst of editing
  (a burst ends at a pause, a change of line or a dismissal), exactly, with or without the keyboard
  having gone away in between. A sync that changes the text under the editor clears the history,
  so Undo never takes back the desk's lines. The button is dimmed when there is nothing to undo.
- **Backspace is decided by the editor, not by UIKit**, whose range around zero-width glyphs can
  land after the caret. Right after a marker, the marker goes and the words stay. At a line's
  start, the line joins the one above. Otherwise the character (grapheme) before the caret goes,
  or the word or line for option- or command-backspace. Nothing after the caret is ever removed.
- **VoiceOver**: while the note is read (no keyboard), each line is one element with its words as
  drawn (`SyntaxLine.visibleText`). A task is a button whose value is *Done* or *Not done*
  (with *reminder Tomorrow 09:00* when it has one) and
  whose activation ticks it, and a heading has the header trait. Any other line puts the caret
  there. While writing, the text view's own reading of the source applies.
- Coming back from the background (the lock removes the canvas) puts the caret, the scroll and
  the keyboard back as they were.
- Protected lines (§7) take a tick and nothing else; typing there is refused with a toast, once.
  A change across lines (a selection, a paste) that touches one is refused whole: *Some of this is
  kept by the desk; nothing was deleted.*
- While the clock's line actions are open, the line they act on is tinted.

## 6. Interpreting what is typed (`NoteInput`, pure)

Interpretation happens on return, or when the cursor leaves a line the person changed. It only
rewrites the line being left.

1. **Markdown is already the shortcut.** `# `, `- `, `- [ ] `, `> `, `1. ` typed at the start of a
   line render as soon as they are complete. `[] ` and `[x] ` become `- [ ] ` / `- [x] `.
2. **Return continues a list**: `- [ ] ` (also after a done task), `- `, `* `, the next number,
   `> `, with the same indent. With the caret inside a hidden marker, the new item goes above.
   Return on an empty item ends the list and leaves a blank line. **Return in a paragraph starts a
   new one** (`\n\n`), as in Notes, and a split between two words drops the space at the break; in the Journal that is a new, stamped entry. Return on a
   heading or an empty line is a plain newline, and on an empty line right under a blank one it
   does nothing: the paragraph break is already there.
3. **Planner lines.** A line with no marker that *starts* the list, right under the planner
   heading, one of its groups (not Calendar or Reminders) or the hint, becomes a task:
   `Gym` → `- [ ] Gym`. Anywhere else in the planner a line without a marker is prose, because
   the person ended the list, wrote under a paragraph, or took the marker away. A leading time is written the
   way the desk writes it: `18:00 Gym`, `18.00 gym`, `18 gym`, `6pm gym`, `9-10:30 x` →
   `- [ ] 18:00 Gym` … `- [ ] 09:00 - 10:30 x`. A bare single digit (`3 calls`) is not a time.
   A typed `- [ ] 18:00 Gym` is left alone. The week's goals do the same without times.
4. **Journal stamps.** On today's note, the first character typed on a new paragraph of the
   Journal (an empty line after a blank line, the heading or the hint) is preceded by
   `**HH:MM** · `, **when it is a new moment**: the minute differs from the last entry's stamp
   above, or the caret just came into the Journal from elsewhere (the dock's *journal*, the label's *New entry*, a tap from
   another section, starting to edit there). Two thoughts typed in one minute stay one entry. It is ordinary text: backspace right after it removes it. Past days get no
   stamp; continuation lines and edits get none.
5. **Blank lines keep the file reading as the screen does.** When a changed line is left right
   under a line of another block kind, a blank line goes above it. That covers a paragraph under
   a list (otherwise the last item's lazy continuation), a paragraph under the hint (otherwise
   the hint's paragraph), a list under a paragraph, a heading under anything, and a `---` rule under text (which
   would otherwise underline the text into a setext heading). A soft break
   inside a paragraph, a list under a list and text right under a heading stay as typed.
6. **A paste** keeps at most one blank line where it meets the note. Spaces left before a line's
   trailing comments (a deleted token leaves two) collapse to one when the line is left.
7. **Nothing moves between sections.** A line lands where it was typed; interpretation chooses its
   form, never its place.

## 7. What can't be typed into

Computed from the text after every edit by `NoteProtection`, never stored:

- an agent section (`config.isAgentHeading` after the title), from its heading to the next
  level-1 heading;
- a calendar line (`<!--gcal:` or under `### Calendar`) and a line of the day's Reminders section;
- a desk id comment (`<!--rem:…-->`, `<!--gcal:…-->`) on any line: an edit must keep it whole,
  or remove it with its whole line. A changed line without it, or with part of it left, is refused
  (round 4);
- an edit is allowed when every protected run is still present, whole and in order, afterwards,
  and nothing was added inside or after a protected run that ends the note. Ticks go through the
  same path as typing, so a tick on a calendar line is allowed by an explicit exception for the
  checkbox character.

Read-only (Plus ended) makes the whole editor read-only; links still open.

## 8. Saving (`NoteDiff`, pure)

The editor keeps `base` (the file as last saved or merged) and the text it holds. A save happens
when the cursor leaves a line, 1.5 s after the last keystroke, on keyboard dismissal and on the way
to the background (the existing `setLeaving` hook). Same text, nothing sent.

1. Diff `base` and the new text by line (`CollectionDifference`), into hunks, sliding a pure
   insertion so it starts after a non-blank line. A hunk that keeps the same words in the same
   order (blank lines added, removed or moved across a line, two neighbouring hunks joined when
   only blank lines sit between them) is blank-only and writes nothing.
2. For each hunk, in order, try candidates from the narrowest to the widest:
   - one line for one line → `replace_line` under the deepest enclosing heading;
   - lines only inserted → `append` with `after:` the line above (V46's anchor), or plain
     `append` at the end of a section's body or own lines;
   - non-blank lines only removed → one `remove_line` each;
   - lines replaced by more or fewer lines: also tried as the old lines removed and the new ones
     appended after the line above, which reaches a line no write can address once emptied and,
     at the whole-file scope, carries a closing `---` a section's body leaves out (round 8);
   - otherwise `replace_section` of the deepest heading whose section holds the whole hunk and no
     new heading at or above its own level, then its parents.
3. **A candidate is taken only if `SyncCore.apply` on the running text gives exactly the expected
   text, and `effectPresent` holds afterwards** (so a rebase or a desk re-apply never duplicates
   it). The applier is the one both ends share through the fixtures, so the desk lands where the
   phone shows. **Last resort (council round 11):** a candidate whose result has every line with
   words in order but not every blank line. No write can address a blank line, so words typed onto
   the blank line beside a section's closing rule (a desk template's empty `# Journal`, a blank,
   `___`) land with that blank line kept; the words may also go straight under the line with words
   above (the rule, which only the whole file's scope can name). The hunks below are then placed by
   the first line with words after it. A hunk no candidate can express (an edit above the first
   heading of a note with no title) is not saved and the editor says so, once per stuck change and
   naming its line (*"First and second line" can't be saved from the phone yet.*): a change that
   only moved because a line was typed above it is not said again, and one with no words (an empty
   `- [ ] ` typed where the note already has one, which `effectPresent` cannot tell apart) loses
   nothing and is not said.
4. When the note was drawn from its template, `noteFromTemplate` goes first (unchanged).

**D2. No new write kinds.** V33 §14 lets the phone "replace one section's line range after
confirmation" on a daily note; on the phone the edit itself is the confirmation now, the same
reading V46 already took for prose sections. `replace_section`'s conflict rule (`kept_both` with
the marker) is what protects a desk edit made at the same time. Appends, the most common edit,
never conflict.

### 8.1 A sync while the editor is open

The store's text changes under the editor (a desk edit, a rebase). The editor three-way merges by
line (`LineMerge`: `base`, its own text, the store's): lines it did not touch take the store's
text, its own changed lines stay, overlapping changes keep the phone's lines and leave the conflict
to the write's own rule at the desk. The merged text replaces the storage only in the changed
paragraphs, the cursor stays on the same line by content, and `base` becomes the store's text.

## 9. The keyboard bar

44 pt icon buttons in rounded groups (council round 1), each with an accessibility label. One
definition (`BarStyle`, council round 2) serves both editors, which leave out only what can't
apply:

`☐ • Aa` (task / done / plain; bullet; the text style menu, the `textformat` glyph) · `🕘 [[`
(always a clock: a stamp in the Journal, and on a task a menu of *Set a time…* on a planner task
and *Remind me…* or *Reschedule…*; *Move to Soon* and *Remove* are in the line's own long-press
menu, council round 3; link, and the bar shows note names while one is open) · `⇤ ⇥` (*Outdent*
and *Indent* by two spaces as two buttons in one group, shown only on a list line that can change
depth: Outdent appears beside Indent while the line is nested, and Indent is dimmed unless the
line sits under an item at least as deep, council round 4; the arrow-to-line symbols, which read
better at the bar's size than the list-with-triangle ones, council round 8) · pictures; set apart on the right: `↶` undo,
`⌄` hide the keyboard. The groups sit 8 pt apart in both bars (`BarStyle.groupSpacing`, council
round 8). A short fade of the page (the dock's 12 pt) sits above the bar's own hairline, so a
section rule scrolled to the bar's edge goes under it instead of doubling the line (council round
9). The bar's controls are refreshed when the note takes focus, not only when the caret moves, so a
tap that leaves the caret where it was never shows Outdent on a line that is not nested (council
round 9).

On the note, the text style menu has *Heading* (`##`), *Subheading* (`###`) and *Body*, with no
glyphs (the checkmark marks the line's level), and *Bold* and *Italic*, always enabled: they wrap
the selection, or with none the word at the caret, or away from a word start the markers at the
caret (council round 9). In the capture editor (`RichTextEditor`) it has *Heading*, *Quote*,
*Bold* and *Italic*; the capture has no time or depth, and adds *Photo* and *Camera* (the camera
only on a device with one), which replace the capture sheet's picture tiles (council round 2).

## 10. The rest of the review

- *idea* in the dock opens the capture with Inbox chosen.
- The planner's "n of m" counts its own tasks, not the calendar's, and the week's goals read the
  same. Set-aside tasks are named, and `m` counts every row: "3 of 4 · 1 skipped" over four rows
  (council rounds 3 and 4). The count is amber while a task still waits; once every task is done or
  set aside it takes the section labels' muted colour.
- Amber is for actions and for counts of things still waiting (the Inbox and the Backlog's chips
  and their screens alike, an open planner count). A complete count, the Backlog's *Done* count
  and "written by Thock" use the section labels' muted colour. The smallest grey text (stamps,
  done dates, the eyebrow, the Backlog's *Done*) uses that token too, never the dim one (council
  round 4). A disabled sheet action (*Done* with nothing to save) stays amber at 40 % opacity, so
  it never reads as the quiet *Cancel* beside it.
- The Inbox sheet is titled *Inbox*: a *Waiting* group, each row openable, above a *Filed*
  group of what the desk has dealt with. As in the note, each group label is the note's section
  label with a hairline above it, and no rules run between rows (council rounds 4 and 5). A filed
  row's title is in ink like a waiting one's, and where it went (*Backlog · Soon*, *Archived*)
  shares the day's muted colour, so the metadata never outranks the content; it has no chevron
  (council round 7). A group label has more room above it than below it (council round 6). No status dots (council round 2). Its header is the
  sheets' one header (`SheetHeader`: a centred title between the leading and trailing words), as
  on the capture, and every sheet keeps the main 22 pt margin. A waiting row's source and time
  use the section labels' muted colour (council round 3).
- The capture sheet puts its destination chips and their hint right under the header, above the
  words, so they are never an empty sheet away (council round 3). Each is the same padded capsule
  in a 44 pt target, 8 pt apart, so the gaps are equal whichever is lit: the chosen one amber on
  the keyboard bar's soft amber band, the others muted inside a hairline outline in the section
  rules' colour, drawn inside the edge so it is as clear as a rule; the first capsule sits on the
  margin (council rounds 5, 6 and 7). The placeholder starts just past the caret, so the caret
  never covers its first letter (council round 7). The hint sits 2 pt above the words, nearer them
  than the capsules, so the two read as one group; a two-line hint moves the words down rather
  than every hint reserving a second line (council round 9).
- Reminders hides its *Done* row when nothing is done; the calendar sheet is as tall as its month,
  with about as much room under its footer as above the month (council round 7).
- The Backlog draws the day's checkbox (one definition, `Checkbox`, shared with the note's
  drawing: the same box, tick and place in the gutter, the words 30 pt in) and the day's section
  header: the rule above the label. No subtitle repeats the section counts (council round 3). The
  section label is the note's own (`NoteStyle.label()`, muted) with its count right after it, as a
  category's; open counts are amber, the *Done* count muted (council round 4). The header's amber
  *+* is the one way to add; sections and categories carry none. *Done* discloses as a category
  does, with its chevron after the count, so every label starts on the margin; a category's count
  is muted, under its section's amber one, and a section label sits low in its target, nearer its
  first row than the rule above (council rounds 5 and 6). A category's tasks sit on the same column
  as the section's other tasks: its label already groups them (council round 7). A category's
  label takes the note's sub-group label style, the planner's *Calendar* (13 pt semibold in its
  palette colour), adding only its muted count and chevron, so it sits under its section's label
  rather than outranking it; the whole row is its target, and it sits nearer its own rows than the
  ones above (council rounds 8 and 9). Task rows share the note's pitch, about 31 pt (council
  round 8).
- The calendar sheet's day letters and legend use the section labels' muted colour; the week
  numbers are in the ink, one step up, so they are not the faintest text on the sheet, and a week
  with a note is semibold (council round 9).
  The week numbers have no tick beside them, and *Today* dims (amber at 40 %, disabled) while
  today is already open (council round 7). The legend is a caption on its own line under the grid,
  so the footer holds only *Today* and *This week*, at one size and weight, *Today* dimmed only by
  its opacity; the week numbers are 12 pt, and today's dot is the page colour, a little larger
  (council round 8). The caption also says what a week number does: "A dot is a day with a note.
  Tap a week number for its week." (council round 9).
- The capture editor's heading no longer makes the next line bold.
- Follow-up, not in V64: writing on a future day (*plan tomorrow tonight*). The editor already
  creates today's note from its template on the first keystroke. Doing the same for days ahead
  creates a file the write contract (V33 §14) doesn't list for the phone today, so it wants its own
  small spec and contract line.
- Follow-up, not in V64: the capture editor (`RichTextEditor`) still escapes Markdown typed as
  characters (`**x**` is saved as `\**x**`). It needs its own change to that serialiser.
- Not taken: the emoji gap (`Idea 💡 :`) is the emoji glyph's own side bearing and shows in one
  attributed run too; inbox swipe hints and per-day cursor memory wait for a later round.

## 11. Tests

- `NoteSyntaxTests`: kinds, markers and syntax ranges per line kind; protected runs (agent,
  calendar, reminders); the journal stamp; the hint.
- `NoteInputTests`: every rule in §6, including `- [ ] 18:00 Gym` unchanged and `3 calls`.
- `NoteDiffTests`: each hunk shape gives the expected kinds; applying the writes to `base` gives
  the new text, byte for byte; a desk edit in another section still merges; a typed heading;
  an edit in an untitled preamble is refused; `effectPresent` after each write.
- `LineMergeTests`: disjoint edits merge; the phone wins an overlap.
- `script/smoke`: `-thock-type` against today's note types a heading then a task (no `**` in the
  file), `18 gym` under the planner (`- [ ] 18:00 gym`), and a line between two planner lines
  (lands between them at the practice desk). `-thock-tap-end` places the caret the way a tap
  does (the closest position to a point right of the line), then: return and a new task between
  two tasks; backspace through a task, its marker and into the line above; a list then prose after
  return-return (a blank line between); prose under an ended planner list stays prose. On a desk
  template's shape (`-thock-script desk-template`: an empty task, a bare time, an agent
  sub-section in the planner), words typed into the empty task and after the bare time reach the
  practice desk (council round 11).
- `NoteEditorTests` on the desk template's shape: words in the empty task, after the bare time, a
  new last task, a tick, and words, an indented note or a task under each task line are each
  written byte for byte; the first Journal paragraph above its rule lands with its words in order
  and the next save writes nothing; a stuck change is told once and named.

## 12. Decisions

- **D1** the active line shows all its source, block markers included, on a raised band 6 pt
  past the text column; the markers fill the gutter so the words never move (§4).
- **D2** no new write kinds; every write is checked against the shared applier (§8).
- **D3** the ten-minute "continue the last entry" rule goes: continuing an entry is a tap on its end.
- **D4** the template's hint stays in the file and renders dim; typing never replaces it.
- **D5** a paragraph's soft line breaks stay in the file; off the active paragraph they are drawn
  as spaces, so the phone wraps for display only. The whole paragraph reveals together.
- **D7** hidden characters are zero-advance control glyphs, not null glyphs. TextKit hung null
  glyphs that start a line on the line above, which cost list rows their paragraph spacing and
  put the caret on the wrong line at a marker's edge.
- **D8** known limit: the whole note is restyled on every keystroke. That is fine for a day's
  note; a long note would want only the changed lines restyled.
- **D6** saving happens on leaving a line, dismissing the keyboard, going to the background and
  after 4 s idle, not on every pause: each save of the same line is another `replace_line`, and a
  rebase over a snapshot that already holds a later edit of it can show a kept-both copy until the
  ack prunes it (V34 §8.4).
