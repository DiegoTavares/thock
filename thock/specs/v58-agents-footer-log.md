# Thock V58 - The agents' log reads as a footer, not a section

**Status:** Shipped (2026-12-07): merged as #217, by-hand checks passed
**Owner:** Diego · **Date:** 2026-11-30
**Companion docs:** `v55-agents-bridge.md` §6.4 (the `## From your agents` section and its line
format), `v43-almanac.md` §7.2 (heading blocks), `v10-markdown-conceal.md` (folds,
highlights and the reveal rule), `v45-reminders.md` §8.4 (chips drawn as fold placeholders)

---

## 1. Summary

`note_today` (V55) appends one line per call under `## From your agents` in the daily note. Today
that section is drawn like any other H2, at full ink, with `claude-code@spimacp823 ·` leading every
line. It competes with what the person wrote themselves, and the identity prefix is the loudest
thing on each line.

V58 draws the section as a quiet appendix to the day:

- The heading becomes a hairline rule over a small uppercase label with the line count:
  `FROM YOUR AGENTS · 2`.
- Each line's `- harness@host · ` prefix folds into a small muted pill that reads the host.
- The line's words take the muted ink a ticked task takes, links and emphasis included.

Only the drawing changes. The file keeps the V55 shape, so the note reads the same in any other
editor, and the agent writes it the same way.

## 2. Goals

- **G1: Display-only.** No change to the Markdown, to `note_today`, or to the skills that read the
  section (Wrap Today, Wrap Yesterday).
- **G2: The vault's heading.** The section is found by the `today_heading` in
  `.thock/routines/agents/bridge.toml` (default `From your agents`), so a renamed heading
  (`Agentes`) is drawn the same way. A rename applies without reopening the note.
- **G3: The source is one cursor move away.** Like every concealed line, putting the cursor on a
  line or on the heading shows its source, and the source toggle shows the whole note as typed.
- **G4: Tolerant of hand edits.** A line in the section that isn't in the V55 shape is still
  muted; only the prefix fold needs the shape. A note with no such section is untouched.

## 3. Non-goals

- Collapsing the section (option C in the design review). The log stays in view.
- Styling the section on the phone. The iPhone renders the note as it always did.
- A setting to turn this off. `thock::ToggleMarkdownSource` already shows the source.

## 4. Design

### 4.1 Finding the section

The section is the `##` heading whose text matches `today_heading` (trimmed, case-insensitive),
through the line before the next ATX heading of any level, or the end of the note. Only lines
outside code fences and front matter count, as for every other conceal span. The first matching
heading wins.

The heading name comes from the running Agents service when there is one, and is followed on its
change notifications. Without a service (the Routine isn't installed or is paused) the editor
reads `bridge.toml` once through the project `Fs`. Missing or unreadable, it uses the default.

### 4.2 The heading

The heading's replace block (V43 §7.2) is drawn as two rows: the first holds a hairline rule in
the border colour, the second the heading's own words in uppercase at the UI's small size, in the
muted ink, followed by ` · N`, where N is the number of list items in the section. When a `___`
rule sits just above the heading, the drawn rule is dropped and the block takes one row, like an H1
after a rule. A revealed heading keeps its height with a one-row spacer, as a revealed H1 does.

### 4.3 The lines

For a list item `- <identity> · <words>`, where `<identity>` holds an `@` and no ` · `:

- `- <identity> · ` folds into a pill: the host (the part after the last `@`) in the muted ink, on
  a rounded border in the border colour. It replaces the bullet fold the line would otherwise get.
- `<words>` take the done-task highlight (muted, over every colour slot).

Any other non-blank line in the section takes the muted highlight over its whole text and keeps its
ordinary folds.

## 5. Tests

- A section in the V55 shape: the display text shows the pill text and the words; the heading is a
  two-row replace block.
- After a `___`: one row, no drawn rule.
- Cursor on a line: its source shows; the other line keeps its pill.
- A renamed heading (`Agentes`) is drawn as the footer; `## From your agents` is then an ordinary H2.
- A hand-typed line without an identity: muted, bullet drawn as usual.
- Parsing (in `markdown_syntax`): section bounds stop at the next heading, the count, an identity
  with no `@`, a fenced `## From your agents` is ignored.
