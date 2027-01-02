import Foundation
import XCTest
@testable import ThockKit

/// The day as one document (V64): reading lines for the editor, what typing
/// means, and turning the editor's text into writes.
final class NoteEditorTests: XCTestCase {
    let config = VaultConfig(config: nil)

    static let note = """
    # Thursday, December 24, 2026

    ___

    ## Journal

    _What happened, what you noticed, how it went._

    Slept badly, but the morning walk fixed it. Coffee with **Ana**, who is
    thinking about changing jobs.

    **13:02** · Noticed I keep saying yes to things on Thursdays.

    ___

    ## Day planner

    - [x] 08:00 - 08:30 Morning walk
    - [ ] Buy a birthday card for Dad
    - [ ] Read 20 pages

    ### Calendar

    - [x] 10:00 - 10:30 Standup <!--gcal:9f2c1ab4e7d0-->

    ___

    ## Personal

    - Groceries: eggs, spinach
    > "The days are long."

    # Daily Closure

    You closed three of four planned lines.

    """

    func lines(_ text: String = note) -> [SyntaxLine] {
        NoteSyntax.read(text, config: config).lines
    }

    func line(_ prefix: String, in text: String = note) -> SyntaxLine? {
        lines(text).first { $0.text.hasPrefix(prefix) }
    }

    func cut(_ line: SyntaxLine, _ range: LineRange) -> String {
        String(decoding: Array(line.text.utf16)[range.start..<range.end], as: UTF16.self)
    }

    // MARK: Reading

    func testTheTitleIsNotInTheBody() {
        let reading = NoteSyntax.read(Self.note, config: config)
        XCTAssertEqual(reading.bodyStart, 1)
        XCTAssertEqual(NoteSyntax.read("---\ntags: x\n---\n\nHello\n", config: config).bodyStart, 3)
        XCTAssertEqual(NoteSyntax.read("Hello\n# Later\n", config: config).bodyStart, 0)
    }

    func testRolesFollowTheSections() throws {
        XCTAssertEqual(line("Slept")?.role, .journal)
        XCTAssertEqual(line("- [ ] Buy")?.role, .planner)
        XCTAssertEqual(line("- [x] 10:00")?.role, .calendar)
        XCTAssertEqual(line("- Groceries")?.role, .plain)
        XCTAssertEqual(line("You closed")?.role, .agent)
        XCTAssertEqual(line("# Daily Closure")?.role, .agent)
    }

    func testTaskMarkerTimeAndCheckbox() throws {
        let task = try XCTUnwrap(line("- [x] 08:00"))
        XCTAssertEqual(task.kind, .task(done: true))
        XCTAssertEqual(task.marker.map { cut(task, $0) }, ["- [x] "])
        XCTAssertEqual(task.checkbox.map { Array(task.text.utf16)[$0] }, UInt16(UInt8(ascii: "x")))
        let time = try XCTUnwrap(task.spans.first { $0.style == .time })
        XCTAssertEqual(cut(task, time.range), "08:00 - 08:30")
        XCTAssertEqual(task.syntax.prefix(2).map { cut(task, $0) }, [" ", " "], "the spaces around the range's dash are syntax")
        XCTAssertEqual(task.visibleText, "08:00 - 08:30 Morning walk", "read aloud, the range keeps its spaces")
    }

    func testAnOpenTaskWithAllItsWordsStruckIsDropped() {
        func read(_ text: String) -> SyntaxLine { NoteSyntax.line(text, role: .planner, isHeading: false) }
        XCTAssertTrue(read("- [ ] ~~Gym~~").isDropped)
        XCTAssertTrue(read("- [ ] ~~Gym~~ ~~run~~").isDropped)
        XCTAssertFalse(read("- [x] ~~Gym~~").isDropped, "a done task is done, not dropped")
        XCTAssertFalse(read("- [ ] ~~Gym~~ instead").isDropped)
        XCTAssertFalse(read("- [ ] 18:00 ~~Gym~~").isDropped, "the time is not struck")
        XCTAssertFalse(read("- [ ] ").isDropped)
        XCTAssertFalse(read("- [ ] Gym").isDropped)
    }

    func testADoneLinesStrikeEndsAtItsLastWord() {
        func end(_ text: String) -> String {
            let line = NoteSyntax.line(text, role: .planner, isHeading: false)
            return String(decoding: Array(text.utf16)[line.contentStart..<line.strikeEnd], as: UTF16.self)
        }
        XCTAssertEqual(end("- [x] 08:00 - 08:30 Morning walk 🧑‍🦯"), "08:00 - 08:30 Morning walk")
        XCTAssertEqual(end("- [x] Call the dentist ☎️"), "Call the dentist")
        XCTAssertEqual(end("- [x] Read 20 pages"), "Read 20 pages", "digits are words")
        XCTAssertEqual(end("- [x] Standup <!--gcal:9f2c1ab4e7d0-->"), "Standup", "the comment is not struck")
        XCTAssertEqual(end("- [x] 🎂 cake"), "🎂 cake", "only a trailing emoji is left out")
    }

    func testADroppedTaskIsNotCountedAsOpen() {
        let note = Self.note.replacingOccurrences(of: "- [ ] Read 20 pages", with: "- [ ] ~~Read 20 pages~~")
        let reading = NoteSyntax.read(note, config: config)
        XCTAssertEqual(reading.plannerTotal, 2, "set aside is neither open nor done")
        XCTAssertEqual(reading.plannerDone, 1)
        XCTAssertEqual(reading.plannerSkipped, 1)
        XCTAssertEqual(reading.plannerCount, "1 of 3 · 1 skipped", "every row counts in m")
        XCTAssertFalse(reading.plannerComplete)
        XCTAssertEqual(NoteSyntax.read(Self.note, config: config).plannerCount, "1 of 3", "nothing skipped, nothing named")
        let finished = note.replacingOccurrences(of: "- [ ] ", with: "- [x] ").replacingOccurrences(of: "- [x] ~~", with: "- [ ] ~~")
        XCTAssertTrue(NoteSyntax.read(finished, config: config).plannerComplete, "done or set aside is complete")
    }

    func testInlineSyntaxIsHiddenNotRemoved() throws {
        let paragraph = try XCTUnwrap(line("Slept"))
        XCTAssertEqual(paragraph.kind, .paragraph)
        XCTAssertEqual(paragraph.syntax.map { cut(paragraph, $0) }, ["**", "**"])
        let bold = try XCTUnwrap(paragraph.spans.first { $0.style == .bold })
        XCTAssertEqual(cut(paragraph, bold.range), "Ana")
        XCTAssertEqual(paragraph.visibleText, "Slept badly, but the morning walk fixed it. Coffee with Ana, who is")

        let linked = NoteSyntax.line("See [[Budget 2027|the budget]] and [the post](https://x.org) `code` ~~old~~ <!--c-->", role: .plain, isHeading: false)
        XCTAssertEqual(linked.spans.map { cut(linked, $0.range) }, ["the budget", "the post", "code", "old", "<!--c-->"])
        XCTAssertFalse(linked.syntax.contains { cut(linked, $0) == "<!--c-->" }, "a comment in the words is shown, never hidden")
        XCTAssertEqual(linked.spans.first?.style, .link(.note("Budget 2027")))
        XCTAssertEqual(linked.spans[1].style, .link(.web("https://x.org")))
        XCTAssertEqual(linked.syntax.map { cut(linked, $0) }, ["[[Budget 2027|", "]]", "[", "](https://x.org)", "`", "`", "~~", "~~"])

        let snake = NoteSyntax.line("a snake_case_name and 2 * 3 * 4", role: .plain, isHeading: false)
        XCTAssertTrue(snake.spans.isEmpty)
        XCTAssertTrue(snake.syntax.isEmpty)
    }

    func testJournalStampIsAMarker() throws {
        let entry = try XCTUnwrap(line("**13:02**"))
        XCTAssertEqual(entry.marker.map { cut(entry, $0) }, ["**", "** · "])
        XCTAssertEqual(entry.spans.first.map { cut(entry, $0.range) }, "13:02")
        XCTAssertEqual(entry.contentStart, 12, "backspace after the stamp takes it away")
        XCTAssertEqual(entry.visibleText, "13:02 Noticed I keep saying yes to things on Thursdays.")
    }

    func testAReminderTokenIsSyntaxDrawnAsItsChip() throws {
        let today = VaultDay(year: 2026, month: 12, day: 24)
        let note = "# Day\n\n## Day planner\n\n- [ ] Buy a birthday card for Dad (@2026-12-25 09:00) <!--rem:eb4ea7f34aaf-->\n"
        let line = try XCTUnwrap(NoteSyntax.read(note, config: config, day: today, today: today).lines.first { $0.text.hasPrefix("- [ ] Buy") })
        XCTAssertEqual(line.chip, LineChip(label: "Tomorrow 09:00", state: .upcoming))
        XCTAssertTrue(line.syntax.map { cut(line, $0) }.contains(" (@2026-12-25 09:00)"), "the token and the space before it are syntax")
        XCTAssertEqual(line.visibleText, "Buy a birthday card for Dad")
        XCTAssertEqual(line.wordsEnd, "- [ ] Buy a birthday card for Dad".utf16.count, "the end of the line is before the token")
        XCTAssertTrue(line.marker.map { cut(line, $0) }.contains(" <!--rem:eb4ea7f34aaf-->"), "the id is a marker: never revealed, even while editing")
        XCTAssertFalse(line.syntax.contains { cut(line, $0).contains("rem:") })
    }

    func testAnIdWithoutItsTokenAsksWhichDay() throws {
        let today = VaultDay(year: 2026, month: 12, day: 24)
        let note = "# Day\n\n## Day planner\n\n- [ ] Buy a card <!--rem:d5c8c0bc3b38-->\n"
        let line = try XCTUnwrap(NoteSyntax.read(note, config: config, day: today, today: today).lines.first { $0.text.hasPrefix("- [ ] Buy") })
        XCTAssertEqual(line.chip, LineChip(label: "which day?", state: .noDay))
        XCTAssertEqual(line.wordsEnd, "- [ ] Buy a card".utf16.count)
        XCTAssertEqual(NoteSyntax.read("- [ ] Plain <!--thock:also-->\n", config: config).lines.first?.chip, nil, "a comment that is not an id is not a reminder")
    }

    func testDeletingAReminderTasksWordsKeepsItATask() throws {
        let today = VaultDay(year: 2026, month: 12, day: 24)
        let text = "- [ ] Buy a card (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->"
        let note = "# Day\n\n## Day planner\n\n" + text + "\n"
        let line = try XCTUnwrap(NoteSyntax.read(note, config: config, day: today, today: today).lines.first { $0.text == text })
        func delete(_ start: Int, _ end: Int) -> String {
            let range = NoteInput.clamped(start: start, end: end, in: line)
            let units = Array(text.utf16)
            return String(decoding: Array(units[0..<range.start]) + Array(units[range.end...]), as: UTF16.self)
        }
        let tokenStart = "- [ ] Buy a card ".utf16.count
        // A selection whose anchor sat inside the hidden marker, through the
        // space before the token.
        XCTAssertEqual(delete(5, tokenStart), "- [ ] (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->")
        XCTAssertEqual(delete(6, tokenStart), "- [ ] (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->")
        XCTAssertNotNil(Blocks.listItem(delete(0, tokenStart)), "from the line's start too: still a task")
        XCTAssertEqual(NoteInput.clamped(start: 2, end: 4, in: line).start, 2, "a change inside the marker alone is not a words change")

        let emptied = "- [ ] (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->"
        let read = try XCTUnwrap(NoteSyntax.read("# Day\n\n## Day planner\n\n" + emptied + "\n", config: config, day: today, today: today).lines.first { $0.text == emptied })
        XCTAssertEqual(read.kind, .task(done: false))
        XCTAssertEqual(read.wordsEnd, 6, "the words end where they start; the token can't take the marker's space")
        XCTAssertEqual(read.marker.first.map { cut(read, $0) }, "- [ ] ")
        XCTAssertEqual(NoteInput.typedAtWordsEnd("W", offset: 6, in: read), "W ", "typing into the emptied task keeps a space before the token")
        XCTAssertEqual(NoteInput.typedAtWordsEnd("W", offset: 6, in: line), "W", "a line whose token already has its space")
    }

    func testOnlyOneSpaceGoesWithTheTail() throws {
        let text = "- [ ] Read (@2026-12-25  <!--rem:d5c8c0bc3b38-->"
        let read = try XCTUnwrap(NoteSyntax.read("# Day\n\n## Day planner\n\n" + text + "\n", config: config).lines.first { $0.text == text })
        XCTAssertEqual(read.wordsEnd, "- [ ] Read (@2026-12-25 ".utf16.count, "the second space is still text the caret can stand after")
        XCTAssertEqual(read.marker.last.map { cut(read, $0) }, " <!--rem:d5c8c0bc3b38-->")
    }

    func testATypedCommentStaysWhereItWasTyped() throws {
        let text = "After <!-- a note --> the rule"
        let read = try XCTUnwrap(NoteSyntax.read("# Day\n\n## Personal\n\n" + text + "\n", config: config).lines.first { $0.text == text })
        XCTAssertNil(read.wordsEnd, "the comment is the person's, not a tail")
        let trailing = "After <!-- a note -->"
        XCTAssertNil(try XCTUnwrap(NoteSyntax.read("# Day\n\n## Personal\n\n" + trailing + "\n", config: config).lines.first { $0.text == trailing }).wordsEnd,
                     "even at the end of the line, so typing after it goes after it")
        XCTAssertEqual(line("- [x] 10:00")?.wordsEnd, "- [x] 10:00 - 10:30 Standup".utf16.count, "the desk's calendar marker is still the tail")
    }

    func testARuleDrawsItsHairlineAwayFromSections() throws {
        let note = "# Day\n\n## Personal\n\nPlan\n\n---\n\nAfter\n\n___\n\n## Next\n"
        let rules = NoteSyntax.read(note, config: config).lines.filter { $0.kind == .rule }
        XCTAssertEqual(rules.map(\.drawsRule), [true, false], "the section closer before a heading draws nothing; the heading has its own")
        XCTAssertTrue(NoteInput.needsBlankLine(.rule, below: .paragraph), "`---` under text would underline it into a heading")
        XCTAssertFalse(NoteInput.needsBlankLine(.rule, below: .heading(level: 2)))
    }

    func testTrailingCommentsEndTheWords() throws {
        let calendar = try XCTUnwrap(line("- [x] 10:00"))
        XCTAssertEqual(calendar.wordsEnd, "- [x] 10:00 - 10:30 Standup".utf16.count)
        XCTAssertEqual(line("- [ ] Read")?.wordsEnd, nil, "a line with nothing after its words ends at its end")
    }

    func testAReminderIdCanOnlyGoWithItsLine() {
        let note = "# Day\n\n## Day planner\n\n- [ ] Buy a card (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->\n- [ ] Read\n"
        func allows(_ after: String) -> Bool {
            NoteProtection.allows(before: note, after: after, kind: .daily, config: config)
        }
        XCTAssertFalse(allows(note.replacingOccurrences(of: "<!--rem:d5c8c0bc3b38-->", with: "<!--red5c8c0bc3b38-->")), "a broken id")
        XCTAssertFalse(allows(note.replacingOccurrences(of: "(@2026-12-25 09:00) <!--rem:", with: "(@2026-1rem:")), "half a comment")
        XCTAssertTrue(allows(note.replacingOccurrences(of: "Buy a card", with: "Buy a nice card")), "the words stay the person's")
        XCTAssertTrue(allows(note.replacingOccurrences(of: "(@2026-12-25 09:00)", with: "(@2026-12-26 09:00)")), "the token is editable")
        XCTAssertTrue(allows(note.replacingOccurrences(of: "- [ ] Buy a card (@2026-12-25 09:00) <!--rem:d5c8c0bc3b38-->\n", with: "")), "the whole line can go")
    }

    func testACarriedCopyShowsWhereItCameFrom() throws {
        let today = VaultDay(year: 2026, month: 12, day: 24)
        let note = "# Day\n\n## Day planner\n\n### Reminders\n\n- [ ] Pay rent · 2026-12-22 · [[backlog]] <!--rem:a1b2c3d4e5f6-->\n"
        let line = try XCTUnwrap(NoteSyntax.read(note, config: config, day: today, today: today).lines.first { $0.text.hasPrefix("- [ ] Pay") })
        XCTAssertEqual(line.role, .reminders)
        XCTAssertEqual(line.chip, LineChip(label: "from Tue", state: .overdue))
        XCTAssertEqual(line.visibleText, "Pay rent")
    }

    func testHintHeadingRuleAndBlank() throws {
        XCTAssertEqual(line("_What happened")?.kind, .hint)
        let heading = try XCTUnwrap(line("## Personal"))
        XCTAssertEqual(heading.kind, .heading(level: 2))
        XCTAssertEqual(heading.syntax.map { cut(heading, $0) }, ["## "])
        XCTAssertEqual(line("___")?.kind, .rule)
        XCTAssertEqual(lines()[1].kind, .blank)
        XCTAssertEqual(line("> \"The")?.kind, .quote)
        XCTAssertEqual(line("    - nested", in: "- top\n    - nested\n")?.depth, 2)
    }

    func testProtectedRuns() {
        let reading = NoteSyntax.read(Self.note, config: config)
        let runs = reading.protectedRuns.map { Array(reading.lines[$0].map(\.text)) }
        XCTAssertEqual(runs.first, ["### Calendar"])
        XCTAssertEqual(runs[1], ["- [x] 10:00 - 10:30 Standup <!--gcal:9f2c1ab4e7d0-->"])
        XCTAssertEqual(runs.last?.first, "# Daily Closure")
        XCTAssertEqual(runs.last?.last, "You closed three of four planned lines.")
        XCTAssertEqual(reading.plannerTotal, 3, "the calendar's meetings are not the plan's lines")
        XCTAssertEqual(reading.plannerDone, 1)
    }

    func testProtection() {
        let note = Self.note
        func allows(_ after: String) -> Bool {
            NoteProtection.allows(before: note, after: after, kind: .daily, config: config)
        }
        XCTAssertTrue(allows(note.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages")))
        XCTAssertFalse(allows(note.replacingOccurrences(of: "Standup", with: "Stand-up")))
        XCTAssertFalse(allows(note.replacingOccurrences(of: "three of four", with: "all")))
        XCTAssertFalse(allows(note.replacingOccurrences(of: "# Daily Closure\n\n", with: "# Daily Closure\n\nMine\n")))
        XCTAssertFalse(allows(note + "Typed after the agent\n"), "nothing goes below the agent's section")
        XCTAssertTrue(allows(note.replacingOccurrences(of: "> \"The days are long.\"\n", with: "> \"The days are long.\"\nNew line\n")))
        XCTAssertFalse(allows(note.replacingOccurrences(of: "### Calendar\n\n- [x] 10:00", with: "### Calendar\n- [x] 10:00").replacingOccurrences(of: "### Calendar", with: "")))
    }

    // MARK: Typing

    let plain = NoteInput.Context(role: .plain, above: .paragraph)
    let freshPlanner = NoteInput.Context(role: .planner, above: .heading(level: 2), blankAbove: true)

    func testReturnContinuesAndEndsLists() {
        XCTAssertEqual(NoteInput.returnKey(line: "- [x] Milk", cursor: 10, context: plain), .init(text: "- [x] Milk\n- [ ] ", cursor: 17))
        XCTAssertEqual(NoteInput.returnKey(line: "  - eggs", cursor: 8, context: plain), .init(text: "  - eggs\n  - ", cursor: 13))
        XCTAssertEqual(NoteInput.returnKey(line: "3. three", cursor: 8, context: plain), .init(text: "3. three\n4. ", cursor: 12))
        XCTAssertEqual(NoteInput.returnKey(line: "> quoted", cursor: 8, context: plain), .init(text: "> quoted\n> ", cursor: 11))
        XCTAssertEqual(NoteInput.returnKey(line: "- [ ] ", cursor: 6, context: plain), .init(text: "\n", cursor: 1), "return on an empty item ends the list and leaves a blank line")
        XCTAssertEqual(NoteInput.returnKey(line: "- [ ] Buy milk", cursor: 9, context: plain), .init(text: "- [ ] Buy\n- [ ] milk", cursor: 16), "the space at the break goes")
        XCTAssertNil(NoteInput.returnKey(line: "## Errands", cursor: 10, context: plain))
        XCTAssertNil(NoteInput.returnKey(line: "", cursor: 0, context: plain))
        XCTAssertEqual(NoteInput.returnKey(line: "", cursor: 0, context: NoteInput.Context(role: .plain, above: .paragraph, blankAbove: true)), .init(text: "", cursor: 0),
                       "a second return after a paragraph adds no second blank line")
    }

    func testReturnInAParagraphStartsANewOne() {
        XCTAssertEqual(NoteInput.returnKey(line: "Plain words", cursor: 11, context: plain), .init(text: "Plain words\n\n", cursor: 13))
        XCTAssertEqual(NoteInput.returnKey(line: "Plain words", cursor: 5, context: plain), .init(text: "Plain\n\nwords", cursor: 7))
        XCTAssertEqual(NoteInput.returnKey(line: "_A hint._", cursor: 9, context: plain), .init(text: "_A hint._\n\n", cursor: 11))
    }

    func testReturnWithTheCaretInAHiddenMarkerAddsAnItemAbove() {
        let expected = NoteInput.Edit(text: "- [ ] \n- [ ] Buy milk", cursor: 13)
        XCTAssertEqual(NoteInput.returnKey(line: "- [ ] Buy milk", cursor: 0, context: plain), expected, "never through the marker")
        XCTAssertEqual(NoteInput.returnKey(line: "- [ ] Buy milk", cursor: 3, context: plain), expected)
        XCTAssertEqual(NoteInput.returnKey(line: "- [ ] Buy milk", cursor: 6, context: plain), expected)
    }

    func testBlankLinesKeepTheFileReadingAsTheScreen() {
        func leave(_ line: String, above: LineKind, blank: Bool = false, role: LineRole = .plain) -> String? {
            NoteInput.leave(line: line, context: NoteInput.Context(role: role, above: above, blankAbove: blank))
        }
        XCTAssertEqual(leave("Plain words", above: .bullet), "\nPlain words", "a paragraph under a list would be its last item")
        XCTAssertEqual(leave("Plain words", above: .task(done: false)), "\nPlain words")
        XCTAssertEqual(leave("Good week overall.", above: .hint), "\nGood week overall.", "a paragraph under the hint would be the hint's")
        XCTAssertEqual(leave("## Evening", above: .quote), "\n## Evening", "a heading wants air above it")
        XCTAssertEqual(leave("## Evening", above: .paragraph), "\n## Evening")
        XCTAssertEqual(leave("- milk", above: .paragraph), "\n- milk")
        XCTAssertNil(leave("More words", above: .paragraph), "a soft break inside a paragraph stays")
        XCTAssertNil(leave("- bread", above: .bullet))
        XCTAssertNil(leave("Words", above: .heading(level: 2)), "text right under a heading is fine")
        XCTAssertNil(leave("Plain words", above: .bullet, blank: true))
        XCTAssertNil(leave("", above: .bullet))
    }

    func testCollapsingSpacesKeepsTheIdByteForByte() throws {
        let id = "<!--rem:61426ebe459d-->"
        let collapsed = try XCTUnwrap(NoteInput.collapsingSpaceBeforeTail("- [ ] Buy a card for Dad 🎂  " + id))
        XCTAssertEqual(Array(collapsed.utf8), Array(("- [ ] Buy a card for Dad 🎂 " + id).utf8))
        XCTAssertTrue(collapsed.hasSuffix(id))
    }

    func testTheLastGuardRefusesAChangedId() {
        let base = "# Day\n\n- [ ] Buy <!--rem:61426ebe459d-->\n"
        XCTAssertFalse(NoteProtection.keepsIDs(before: base, after: base.replacingOccurrences(of: "<!--rem:61426ebe459d-->", with: "<!\u{2014}rem:61426ebe459d\u{2014}>")), "em dashes in place of the comment's dashes")
        XCTAssertTrue(NoteProtection.keepsIDs(before: base, after: base.replacingOccurrences(of: "Buy", with: "Buy a card")))
    }

    func testADeletedTokenLeavesOneSpaceBeforeTheId() {
        let context = NoteInput.Context(role: .planner, above: .task(done: false))
        XCTAssertEqual(NoteInput.leave(line: "- [ ] Buy a card  <!--rem:d5c8c0bc3b38-->", context: context), "- [ ] Buy a card <!--rem:d5c8c0bc3b38-->")
        XCTAssertNil(NoteInput.leave(line: "- [ ] Buy a card <!--rem:d5c8c0bc3b38-->", context: context))
    }

    func testPlannerAfterAnEndedListIsProse() {
        let ended = NoteInput.Context(role: .planner, above: .task(done: false), blankAbove: true)
        XCTAssertNil(NoteInput.leave(line: "A plain note under the plan.", context: ended), "the person ended the list")
        let stripped = NoteInput.Context(role: .planner, above: .task(done: false))
        XCTAssertEqual(NoteInput.leave(line: "Not a task", context: stripped), "\nNot a task", "a marker taken away stays away; the line is kept out of the list")
        let underProse = NoteInput.Context(role: .planner, above: .paragraph, blankAbove: true)
        XCTAssertNil(NoteInput.leave(line: "More notes", context: underProse))
        XCTAssertEqual(NoteInput.leave(line: "- [ ] 6pm gym", context: ended), "- [ ] 18:00 gym", "a task's loose time is still written the desk's way")
    }

    func testPlannerLinesBecomeTasks() {
        XCTAssertEqual(NoteInput.returnKey(line: "Gym", cursor: 3, context: freshPlanner), .init(text: "- [ ] Gym\n- [ ] ", cursor: 16))
        XCTAssertEqual(NoteInput.planned("18 gym", role: .planner), "- [ ] 18:00 gym")
        XCTAssertEqual(NoteInput.planned("18:00 Gym", role: .planner), "- [ ] 18:00 Gym")
        XCTAssertEqual(NoteInput.planned("18.30 Gym", role: .planner), "- [ ] 18:30 Gym")
        XCTAssertEqual(NoteInput.planned("6pm gym", role: .planner), "- [ ] 18:00 gym")
        XCTAssertEqual(NoteInput.planned("9-10:30 deep work", role: .planner), "- [ ] 09:00 - 10:30 deep work")
        XCTAssertEqual(NoteInput.planned("9am-10 standup", role: .planner), "- [ ] 09:00 - 10:00 standup")
        XCTAssertEqual(NoteInput.planned("3 calls to make", role: .planner), "- [ ] 3 calls to make", "a bare digit is a count")
        XCTAssertEqual(NoteInput.planned("- [ ] 6pm gym", role: .planner), "- [ ] 18:00 gym")
        XCTAssertNil(NoteInput.planned("- [ ] 18:00 Gym", role: .planner), "a task typed in full is left alone")
        XCTAssertNil(NoteInput.planned("- a note", role: .planner))
        XCTAssertNil(NoteInput.planned("### Work", role: .planner))
        XCTAssertNil(NoteInput.planned("_a hint_", role: .planner))
        XCTAssertNil(NoteInput.planned("", role: .planner))
        XCTAssertEqual(NoteInput.planned("18 friends over", role: .goals), "- [ ] 18 friends over", "goals take no time")
        XCTAssertEqual(NoteInput.leave(line: "18 gym", context: freshPlanner), "- [ ] 18:00 gym")
        XCTAssertEqual(NoteInput.leave(line: "[] milk", context: NoteInput.Context(role: .plain, above: .bullet)), "- [ ] milk")
        XCTAssertNil(NoteInput.leave(line: "milk", context: plain))
    }

    func testTheJournalStampsANewMomentOnly() throws {
        let blank = SyntaxLine(text: "", kind: .blank, role: .journal)
        XCTAssertTrue(NoteInput.stampsNewEntry(previous: blank, lastStamp: "13:48", now: "13:49", arrived: false))
        XCTAssertFalse(NoteInput.stampsNewEntry(previous: blank, lastStamp: "13:49", now: "13:49", arrived: false), "two thoughts in one minute stay one entry")
        XCTAssertTrue(NoteInput.stampsNewEntry(previous: blank, lastStamp: "13:49", now: "13:49", arrived: true), "coming into the Journal from elsewhere is a new moment")
        XCTAssertTrue(NoteInput.stampsNewEntry(previous: blank, lastStamp: nil, now: "13:49", arrived: false))
        XCTAssertFalse(NoteInput.stampsNewEntry(previous: line("Slept"), lastStamp: nil, now: "13:49", arrived: true), "a continuation line is never stamped")
    }

    func testANewJournalEntryGoesAfterTheLastEntryAboveTheRule() throws {
        let all = lines()
        let heading = try XCTUnwrap(all.firstIndex { $0.text == "## Journal" })
        let entry = try XCTUnwrap(all.firstIndex { $0.text.hasPrefix("**13:02**") })
        XCTAssertEqual(NoteInput.newJournalEntry(in: all, heading: heading), .init(after: entry, insertion: "\n\n"))
    }

    func testANewJournalEntryInAnEmptyJournal() throws {
        let empty = "# Thursday, December 24, 2026\n\n## Journal\n\n___\n\n## Day planner\n\n- [ ] Gym\n"
        let bare = lines(empty)
        let heading = try XCTUnwrap(bare.firstIndex { $0.text == "## Journal" })
        XCTAssertEqual(NoteInput.newJournalEntry(in: bare, heading: heading), .init(after: heading, insertion: "\n"), "right under the heading, above the template's closing rule")

        let hinted = "# Thursday, December 24, 2026\n\n## Journal\n\n_What happened, what you noticed, how it went._\n\n___\n\n## Day planner\n"
        let withHint = lines(hinted)
        let hintHeading = try XCTUnwrap(withHint.firstIndex { $0.text == "## Journal" })
        let hint = try XCTUnwrap(withHint.firstIndex { $0.kind == .hint })
        XCTAssertEqual(NoteInput.newJournalEntry(in: withHint, heading: hintHeading), .init(after: hint, insertion: "\n\n"), "a blank line keeps the entry out of the hint's paragraph")
    }

    func testADeskTemplateThatOpensOnItsJournalShowsTheJournal() throws {
        // The owner's template: no date line, the Journal first, its entries
        // under the rule.
        let text = "# Journal\n\n___\n**18:30** · Walked home the long way.\n\n# Day planner\n\n- [ ] Gym\n\n# Daily Closure\n\nA quiet day.\n"
        let reading = NoteSyntax.read(text, config: config)
        XCTAssertEqual(reading.bodyStart, 0, "a section's heading is not a title to hide")
        XCTAssertEqual(reading.lines[0].kind, .heading(level: 1))
        XCTAssertEqual(reading.lines[0].role, .journal)
        XCTAssertEqual(reading.lines[3].role, .journal)
        XCTAssertEqual(reading.lines.first { $0.text == "A quiet day." }?.role, .agent, "the agent's section is still the agent's without a title")
        XCTAssertEqual(NoteInput.newJournalEntry(in: reading.lines, heading: 0), .init(after: 3, insertion: "\n\n"), "the new entry goes next to the last one")

        let empty = NoteSyntax.read("# Journal\n\n___\n\n# Day planner\n", config: config)
        XCTAssertEqual(empty.bodyStart, 0)
        XCTAssertEqual(NoteInput.newJournalEntry(in: empty.lines, heading: 0), .init(after: 0, insertion: "\n"))
        XCTAssertEqual(NoteSyntax.read(Self.note, config: config).bodyStart, 1, "a date line is still the title")
    }

    func testANewJournalEntryLineTakesAStamp() throws {
        let hinted = "# Thursday, December 24, 2026\n\n## Journal\n\n_What happened, what you noticed, how it went._\n\n___\n\n## Day planner\n"
        var fileLines = hinted.components(separatedBy: "\n")
        let all = lines(hinted)
        let heading = try XCTUnwrap(all.firstIndex { $0.text == "## Journal" })
        let spot = NoteInput.newJournalEntry(in: all, heading: heading)
        let added = spot.insertion.components(separatedBy: "\n").dropFirst()
        fileLines.insert(contentsOf: added, at: spot.after + 1)
        let after = lines(fileLines.joined(separator: "\n"))
        let newLine = spot.after + added.count
        XCTAssertEqual(after[newLine].role, .journal)
        XCTAssertEqual(after[newLine].kind, .blank)
        XCTAssertTrue(NoteInput.stampsNewEntry(previous: after[newLine - 1], lastStamp: nil, now: "21:40", arrived: true))
        XCTAssertEqual(after[newLine + 2].kind, .rule, "the closing rule stays below the entry")
    }

    func testAPasteLeavesOneBlankLineAtEachEdge() {
        XCTAssertEqual(NoteInput.pasted("\n\n## Errands\n- milk", before: "> quote\n\n", after: ""), "## Errands\n- milk")
        XCTAssertEqual(NoteInput.pasted("\n## Errands", before: "> quote\n", after: ""), "\n## Errands")
        XCTAssertEqual(NoteInput.pasted("- milk\n\n\n", before: "", after: "\nNext"), "- milk\n")
        XCTAssertEqual(NoteInput.pasted("one word", before: "a\n\n", after: ""), "one word", "a one-line paste is left alone")
    }

    func testJoiningListItemsKeepsTheWordsApart() throws {
        let task = try XCTUnwrap(line("- [ ] Buy"))
        XCTAssertEqual(NoteInput.joinGap(above: task, words: task.text, joined: "Read 20 pages"), " ")
        XCTAssertEqual(NoteInput.joinGap(above: task, words: task.text, joined: " already spaced"), "")
        XCTAssertEqual(NoteInput.joinGap(above: try XCTUnwrap(line("Slept")), words: "who is", joined: "thinking"), "", "a paragraph joins as typed, as in Notes")
    }

    func testJournalEntriesAndBackspace() throws {
        XCTAssertEqual(NoteInput.stamp(clock: "09:05"), "**09:05** · ")
        let all = lines()
        let blank = try XCTUnwrap(all.firstIndex { $0.text.hasPrefix("**13:02**") }) - 1
        XCTAssertTrue(NoteInput.startsJournalEntry(previous: all[blank]))
        XCTAssertFalse(NoteInput.startsJournalEntry(previous: line("Slept")))
        let task = try XCTUnwrap(line("- [ ] Buy"))
        XCTAssertEqual(NoteInput.backspace(line: task, cursor: 6), "Buy a birthday card for Dad")
        let entry = try XCTUnwrap(line("**13:02**"))
        XCTAssertEqual(NoteInput.backspace(line: entry, cursor: 12), "Noticed I keep saying yes to things on Thursdays.")
        XCTAssertNil(NoteInput.backspace(line: task, cursor: 7))
    }

    // MARK: Writes

    func make(_ kind: WriteKind) -> WriteDocument {
        WriteDocument(clientID: UUID().uuidString, kind: kind, path: "daily/2026-12-24.md", madeAt: "2026-12-24T10:00:00Z", deviceID: "phone")
    }

    /// The plan's writes applied to `base` one by one give `current` exactly.
    @discardableResult
    func assertRoundTrip(_ base: String, _ current: String, kinds: [WriteKind], file: StaticString = #filePath, line: UInt = #line) -> NoteDiff.Plan {
        let plan = NoteDiff.plan(base: base, current: current, make: make)
        XCTAssertEqual(plan.writes.map(\.kind), kinds, file: file, line: line)
        XCTAssertTrue(plan.refused.isEmpty, file: file, line: line)
        var text = base
        for write in plan.writes {
            text = SyncCore.apply(existing: text, write: write).text
            XCTAssertTrue(SyncCore.effectPresent(content: text, write: write), "a rebase would apply it twice", file: file, line: line)
        }
        XCTAssertEqual(text, current, file: file, line: line)
        XCTAssertEqual(plan.text, current, file: file, line: line)
        return plan
    }

    func testNothingChangedNothingWritten() {
        assertRoundTrip(Self.note, Self.note, kinds: [])
    }

    func testOneWordIsOneLine() {
        let plan = assertRoundTrip(Self.note, Self.note.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages"), kinds: [.replaceLine])
        XCTAssertEqual(plan.writes.first?.heading?.text, "Day planner")
    }

    func testAWrappedParagraphKeepsItsLines() {
        let current = Self.note.replacingOccurrences(of: "thinking about changing", with: "thinking about switching")
        let plan = assertRoundTrip(Self.note, current, kinds: [.replaceLine])
        XCTAssertEqual(plan.writes.first?.newLine, "thinking about switching jobs.")
    }

    func testALineBetweenTwoPlannerLines() {
        let current = Self.note.replacingOccurrences(of: "- [ ] Buy a birthday card for Dad\n", with: "- [ ] Buy a birthday card for Dad\n- [ ] 18:00 Gym\n")
        let plan = assertRoundTrip(Self.note, current, kinds: [.append])
        XCTAssertEqual(plan.writes.first?.after?.lineHash, SyncCore.lineHash("- [ ] Buy a birthday card for Dad"))
    }

    func testANewJournalEntry() {
        let current = Self.note.replacingOccurrences(of: "on Thursdays.\n", with: "on Thursdays.\n\n**15:00** · A walk after lunch.\n")
        let plan = assertRoundTrip(Self.note, current, kinds: [.append])
        XCTAssertEqual(plan.writes.first?.lines, ["", "**15:00** · A walk after lunch."])
    }

    func testATickOnACalendarLine() {
        assertRoundTrip(Self.note, Self.note.replacingOccurrences(of: "- [x] 10:00", with: "- [ ] 10:00"), kinds: [.replaceLine])
    }

    func testRemovingALine() {
        assertRoundTrip(Self.note, Self.note.replacingOccurrences(of: "- [ ] Read 20 pages\n", with: ""), kinds: [.removeLine])
    }

    func testRemovingAParagraphAndItsBlankLine() {
        let current = Self.note.replacingOccurrences(of: "**13:02** · Noticed I keep saying yes to things on Thursdays.\n\n", with: "")
        assertRoundTrip(Self.note, current, kinds: [.replaceSection])
    }

    func testSplittingALine() {
        let current = Self.note.replacingOccurrences(of: "- Groceries: eggs, spinach\n", with: "- Groceries: eggs\n- spinach\n")
        assertRoundTrip(Self.note, current, kinds: [.replaceLine, .append])
    }

    func testATypedHeadingStartsASectionWhereItWasTyped() {
        let current = Self.note.replacingOccurrences(of: "> \"The days are long.\"\n", with: "> \"The days are long.\"\n\n## Errands\n\n- [ ] Pay the rent\n")
        let plan = assertRoundTrip(Self.note, current, kinds: [.append])
        XCTAssertEqual(plan.writes.first?.heading?.level, 1, "a level-2 heading is written under the title, so its section is whole")
        XCTAssertFalse(plan.text.contains("**Pay"))
    }

    func testEditsInTwoSections() {
        let current = Self.note
            .replacingOccurrences(of: "Coffee with", with: "Tea with")
            .replacingOccurrences(of: "- Groceries: eggs, spinach\n", with: "- Groceries: eggs, spinach\n- Flowers\n")
        assertRoundTrip(Self.note, current, kinds: [.replaceLine, .append])
    }

    func testIntoAnEmptySection() {
        let base = "# Day\n\n## Journal\n\n## Day planner\n"
        assertRoundTrip(base, "# Day\n\n## Journal\n\nFirst words.\n\n## Day planner\n", kinds: [.append])
    }

    func testDuplicateLinesUseTheirOrdinal() {
        let base = "# Day\n\n## Day planner\n\n- [ ] Call\n- [ ] Call\n"
        let plan = assertRoundTrip(base, "# Day\n\n## Day planner\n\n- [ ] Call\n- [x] Call\n", kinds: [.replaceLine])
        XCTAssertEqual(plan.writes.first?.ordinal, 1)
    }

    func testARuleTypedAtTheEndOfASection() {
        let current = Self.note.replacingOccurrences(of: "> \"The days are long.\"\n", with: "> \"The days are long.\"\n\nPlan -- maybe\n\n---\n")
        assertRoundTrip(Self.note, current, kinds: [.append])
        // The last section of a note, with the empty quote line return left.
        let base = "# Day\n\n## Personal\n\n> \"Short.\"\n> \n"
        let plan = NoteDiff.plan(base: base, current: "# Day\n\n## Personal\n\n> \"Short.\"\n\nPlan -- maybe\n\n---\n", make: make)
        XCTAssertEqual(plan.refused, [], "a rule at the end of the note is still the person's line")
    }

    func testAnEmptyTaskTurnedIntoProse() {
        let base = Self.note.replacingOccurrences(of: "- [ ] Read 20 pages\n", with: "- [ ] Read 20 pages\n- [ ] \n")
        let current = Self.note.replacingOccurrences(of: "- [ ] Read 20 pages\n", with: "- [ ] Read 20 pages\n\nA note\n")
        let plan = assertRoundTrip(base, current, kinds: plannedKinds(base, current))
        XCTAssertTrue(plan.text.contains("\nA note\n"))
    }

    func plannedKinds(_ base: String, _ current: String) -> [WriteKind] {
        NoteDiff.plan(base: base, current: current, make: make).writes.map(\.kind)
    }

    /// A desk template's shape (council round 11): the title is the
    /// Journal, which a rule closes while it is empty; the planner holds an
    /// empty task, a task that is only a time, and an agent sub-section.
    static let deskTemplate = """
    # Journal

    ___

    # Day planner

    - [ ] Stretch
    - [ ] Read a psalm
    - [ ] 09:00 - 11:40\u{20}
    - [ ]\u{20}

    ## From your agents

    - agent · one line

    """

    func testEveryPlannerEditOnTheDeskTemplateIsWritten() {
        let base = Self.deskTemplate
        let edits = [
            base.replacingOccurrences(of: "- [ ] \n\n", with: "- [ ] Call the bank\n\n"),
            base.replacingOccurrences(of: "11:40 \n", with: "11:40 Deep work\n"),
            base.replacingOccurrences(of: "- [ ] \n\n", with: "- [ ] \n- [ ] Call the bank\n\n"),
            base.replacingOccurrences(of: "- [ ] Stretch", with: "- [x] Stretch"),
        ] + ["- [ ] Stretch\n", "- [ ] Read a psalm\n", "- [ ] 09:00 - 11:40 \n", "- [ ] \n"].flatMap { task in
            ["a few words\n", "  a note under it\n", "- [ ] another task\n"].map { base.replacingOccurrences(of: task, with: task + $0) }
        }
        for current in edits {
            assertRoundTrip(base, current, kinds: plannedKinds(base, current))
            XCTAssertFalse(plannedKinds(base, current).isEmpty)
        }
    }

    /// Words typed onto the blank line beside the Journal's closing rule land
    /// with the blank line kept: no write can remove a blank line. The next
    /// save then has nothing left to write.
    func testTheFirstJournalParagraphAboveItsRule() {
        let base = Self.deskTemplate
        let words = { (text: String) in TextFile(text).lines.map(\.text).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty } }
        for current in [
            base.replacingOccurrences(of: "# Journal\n\n___", with: "# Journal\nSlept well.\n___"),
            base.replacingOccurrences(of: "# Journal\n\n___", with: "# Journal\n\nSlept well.\n___"),
            base.replacingOccurrences(of: "___\n\n# Day", with: "___\nSlept well.\n# Day"),
            base.replacingOccurrences(of: "# Journal\n\n___", with: "# Journal\nSlept well.\n___").replacingOccurrences(of: "- [ ] \n\n", with: "- [ ] Call the bank\n\n"),
        ] {
            let plan = NoteDiff.plan(base: base, current: current, make: make)
            XCTAssertEqual(plan.refused, [])
            let landed = plan.writes.reduce(base) { SyncCore.apply(existing: $0, write: $1).text }
            XCTAssertEqual(landed, plan.text)
            XCTAssertEqual(words(landed), words(current))
            let again = NoteDiff.plan(base: plan.text, current: current, make: make)
            XCTAssertEqual(again.writes, [])
            XCTAssertEqual(again.refused, [])
        }
    }

    /// Short notes of blank lines, words and empty tasks, edited into one
    /// another: a slid hunk can start inside the one before it, which once
    /// trapped while joining blank-line moves (council round 11). Whatever
    /// is written lands as the plan says.
    func testShortNotesPlanIntoOneAnother() {
        let pieces = ["", "a", "b", "- [ ] ", "- [ ] a"]
        var seed: UInt64 = 11
        func next(_ bound: Int) -> Int {
            seed = seed &* 6364136223846793005 &+ 1442695040888963407
            return Int((seed >> 33) % UInt64(bound))
        }
        func note() -> String {
            "# Day\n\n## Plan\n\n" + (0..<next(7)).map { _ in pieces[next(pieces.count)] + "\n" }.joined() + "## After\n\nz\n"
        }
        for _ in 0..<800 {
            let base = note()
            let current = note()
            let plan = NoteDiff.plan(base: base, current: current, make: make)
            let landed = plan.writes.reduce(base) { SyncCore.apply(existing: $0, write: $1).text }
            XCTAssertEqual(landed, plan.text, "\(base.debugDescription) -> \(current.debugDescription)")
        }
    }

    func testAStuckChangeIsToldOnceAndNamed() {
        let stuck = NoteDiff.Hunk(start: 2, old: ["First line", "", "Second line"], new: ["First and second line"])
        let first = NoteDiff.news(refused: [stuck], told: [])
        XCTAssertEqual(first.sentence, "\u{201C}First and second line\u{201D} can't be saved from the phone yet.")
        var moved = stuck
        moved.start = 5
        XCTAssertNil(NoteDiff.news(refused: [moved], told: first.told).sentence, "a line typed above moves it, and it is not said again")
        let other = NoteDiff.Hunk(start: 9, old: ["Gone"], new: [])
        XCTAssertEqual(NoteDiff.news(refused: [moved, other], told: first.told).sentence, "Removing \u{201C}Gone\u{201D} can't be saved from the phone yet.")
        XCTAssertNil(NoteDiff.news(refused: [NoteDiff.Hunk(start: 1, old: [], new: ["- [ ] "])], told: []).sentence, "an empty task loses nothing")
        XCTAssertEqual(NoteDiff.news(refused: [NoteDiff.Hunk(start: 1, old: [], new: ["- [ ] 09:00 - 11:40"])], told: []).sentence, "\u{201C}09:00 - 11:40\u{201D} can't be saved from the phone yet.")
    }

    func testBlankOnlyChangesWriteNothing() {
        let current = Self.note.replacingOccurrences(of: "- [ ] Read 20 pages\n", with: "- [ ] Read 20 pages\n\n")
        let plan = NoteDiff.plan(base: Self.note, current: current, make: make)
        XCTAssertTrue(plan.writes.isEmpty)
        XCTAssertEqual(plan.blankOnly, 1)
    }

    func testAnUntitledPreambleCannotBeRewrittenWhole() {
        let base = "First line\n\nSecond line\n\n## Journal\n"
        let current = "First and second line\n\n## Journal\n"
        let plan = NoteDiff.plan(base: base, current: current, make: make)
        XCTAssertEqual(plan.refused.count, 1)
        XCTAssertTrue(plan.writes.isEmpty)
        XCTAssertEqual(plan.text, base)
    }

    func testFromTheTemplateSeed() {
        let seed = Template.expand(Template.defaultDaily, day: VaultDay(year: 2026, month: 12, day: 24), time: "10:00", title: "2026-12-24")
        let current = seed.replacingOccurrences(of: "## Day planner\n", with: "## Day planner\n\n- [ ] 18:00 gym\n")
        let plan = NoteDiff.plan(base: seed, current: current, make: make)
        XCTAssertTrue(plan.refused.isEmpty)
        XCTAssertEqual(plan.text, current)
    }

    func testADeskEditInAnotherSectionStillApplies() {
        let current = Self.note.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages")
        let plan = NoteDiff.plan(base: Self.note, current: current, make: make)
        let desk = Self.note.replacingOccurrences(of: "Coffee with", with: "Tea with")
        let landed = plan.writes.reduce(desk) { SyncCore.apply(existing: $0, write: $1).text }
        XCTAssertEqual(landed, desk.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages"))
    }

    // MARK: Merging

    func testMergeTakesBothSidesWhereTheyDoNotMeet() {
        let mine = Self.note.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages")
        let theirs = Self.note.replacingOccurrences(of: "Coffee with", with: "Tea with")
        XCTAssertEqual(LineMerge.merge(base: Self.note, mine: mine, theirs: theirs),
                       Self.note.replacingOccurrences(of: "Read 20 pages", with: "Read 30 pages").replacingOccurrences(of: "Coffee with", with: "Tea with"))
    }

    func testMergeInsertionBesideAChange() {
        let base = "a\nb\nc\n"
        XCTAssertEqual(LineMerge.merge(base: base, mine: "a\nnew\nb\nc\n", theirs: "a\nB\nc\n"), "a\nnew\nB\nc\n")
    }

    func testMergeKeepsBothVersionsOfOneLine() {
        let base = "a\nb\nc\n"
        XCTAssertEqual(LineMerge.merge(base: base, mine: "a\nmine\nc\n", theirs: "a\ntheirs\nc\n"), "a\nmine\ntheirs\nc\n")
        XCTAssertEqual(LineMerge.merge(base: base, mine: "a\nsame\nc\n", theirs: "a\nsame\nc\n"), "a\nsame\nc\n")
    }

    func testMergeWithNoLocalChangeIsTheirs() {
        let theirs = Self.note + "\nMore from the desk\n"
        XCTAssertEqual(LineMerge.merge(base: Self.note, mine: Self.note, theirs: theirs), theirs)
    }
}
