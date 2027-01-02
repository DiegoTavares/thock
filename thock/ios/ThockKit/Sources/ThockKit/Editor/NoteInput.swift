import Foundation

/// What the person typed, read for where it is (V64 §6). Each rule rewrites
/// only the line being typed on, and only when the person presses return or
/// leaves a line they changed.
public enum NoteInput {
    /// A line's new text and where the cursor goes, in UTF-16 from the
    /// start of the replaced range.
    public struct Edit: Equatable, Sendable {
        public var text: String
        public var cursor: Int

        public init(text: String, cursor: Int) {
            self.text = text
            self.cursor = cursor
        }
    }

    /// What the rules need to know about where a line sits.
    public struct Context: Equatable, Sendable {
        public var role: LineRole
        /// The nearest line above with something on it, or `nil` at the top.
        public var above: LineKind?
        /// The line right above is blank.
        public var blankAbove: Bool

        public init(role: LineRole, above: LineKind? = nil, blankAbove: Bool = false) {
            self.role = role
            self.above = above
            self.blankAbove = blankAbove
        }

        /// A line in the planner (or the goals) becomes a task only when it
        /// starts the list: right under the heading, a group's heading or
        /// the hint. Anywhere else the person chose prose: they ended the
        /// list, wrote under a paragraph, or took the marker away.
        var startsTask: Bool {
            guard role == .planner || role == .goals else { return false }
            switch above {
            case .heading?, .hint?, nil: return true
            default: return false
            }
        }
    }

    /// Return pressed at `cursor` (UTF-16, within the line). The edit
    /// replaces the whole line; `nil` lets the newline go in as typed.
    public static func returnKey(line: String, cursor: Int, context: Context) -> Edit? {
        let units = Array(line.utf16)
        guard cursor <= units.count else { return nil }
        // A caret inside a hidden marker is at the start of the words: the
        // new item goes above, never through the marker.
        let markerEnd = (Blocks.listItem(line) ?? quote(line)).map { units.count - $0.text.utf16.count } ?? 0
        let cursor = max(cursor, markerEnd)
        let before = String(decoding: units[0..<cursor], as: UTF16.self)
        var after = String(decoding: units[cursor...], as: UTF16.self)
        // A split between two words: the space at the break goes, so the new
        // line starts with its word.
        if after.first == " ", let last = before.last, !last.isWhitespace {
            after.removeFirst()
        }
        let shaped = context.startsTask ? (planned(before, role: context.role) ?? before) : before
        // Return on an empty line under a blank one: the paragraph break is
        // already there, and a second blank line means nothing in Markdown.
        if line.trimmingCharacters(in: .whitespaces).isEmpty, context.blankAbove {
            return Edit(text: line, cursor: cursor)
        }
        guard let item = Blocks.listItem(shaped) ?? quote(shaped) else {
            if TextFile.heading(in: shaped) != nil || shaped.trimmingCharacters(in: .whitespaces).isEmpty {
                guard shaped != before else { return nil }
                return Edit(text: shaped + "\n" + after, cursor: shaped.utf16.count + 1)
            }
            // Return in a paragraph starts a new one, as in Notes: a blank
            // line between, so the file reads as the screen does. A soft
            // break is the edit menu's *Line break*.
            return Edit(text: shaped + "\n\n" + after, cursor: shaped.utf16.count + 2)
        }
        if item.text.trimmingCharacters(in: .whitespaces).isEmpty, after.trimmingCharacters(in: .whitespaces).isEmpty {
            // Return on an empty item ends the list, as in Notes, and leaves
            // the blank line that keeps what comes next out of the list.
            return Edit(text: "\n", cursor: 1)
        }
        let next = continuation(of: shaped, item: item)
        return Edit(text: shaped + "\n" + next + after, cursor: shaped.utf16.count + 1 + next.utf16.count)
    }

    /// The marker a new line under this one starts with.
    static func continuation(of line: String, item: Blocks.ListItem) -> String {
        switch item.kind {
        case .task: return item.indent + String(line.dropFirst(item.indent.count).prefix(1)) + " [ ] "
        case .bullet: return item.indent + String(line.dropFirst(item.indent.count).prefix(1)) + " "
        case .numbered(let marker):
            let number = Int(marker.dropLast()) ?? 0
            return item.indent + "\(number + 1)\(marker.suffix(1)) "
        case .quote: return item.indent + "> "
        default: return item.indent
        }
    }

    /// A quote read like a list item, so return continues it.
    static func quote(_ line: String) -> Blocks.ListItem? {
        let indent = String(line.prefix { $0 == " " || $0 == "\t" })
        let rest = line.dropFirst(indent.count)
        guard rest.first == ">" else { return nil }
        return Blocks.ListItem(kind: .quote, text: String(rest.dropFirst().trimmingLeadingWhitespace()), indent: indent)
    }

    /// The line as it should stand once the person leaves it, or `nil` when
    /// it reads as it is. A leading newline puts a blank line above it.
    public static func leave(line: String, context: Context) -> String? {
        var line = line
        var changed = false
        if let shortcut = checkboxShortcut(line) {
            line = shortcut
            changed = true
        }
        if context.startsTask, let task = planned(line, role: context.role) {
            line = task
            changed = true
        } else if context.role == .planner, Blocks.listItem(line) != nil, let task = planned(line, role: context.role) {
            // A task's loose time is written the desk's way wherever it is.
            line = task
            changed = true
        }
        if let tidied = collapsingSpaceBeforeTail(line) {
            line = tidied
            changed = true
        }
        if !context.blankAbove, let above = context.above, needsBlankLine(NoteSyntax.line(line, role: context.role, isHeading: TextFile.heading(in: line) != nil).kind, below: above) {
            return "\n" + line
        }
        return changed ? line : nil
    }

    /// Spaces left in front of the trailing comments (a deleted reminder
    /// token leaves two) collapse to one, so the file stays tidy for the
    /// desk. The comments themselves are untouched.
    static func collapsingSpaceBeforeTail(_ line: String) -> String? {
        guard line.hasSuffix("-->"), let open = line.range(of: " <!--", options: .backwards) else { return nil }
        var start = open.lowerBound
        while start > line.startIndex, line[line.index(before: start)] == " " {
            start = line.index(before: start)
        }
        guard start < open.lowerBound else { return nil }
        return String(line[..<start]) + String(line[open.lowerBound...])
    }

    /// Whether a line of this kind right under a line of that kind would
    /// read differently at the desk than on the phone: a paragraph under a
    /// list is part of its last item, a paragraph under the hint is the
    /// hint's, a heading wants air above it.
    public static func needsBlankLine(_ kind: LineKind, below above: LineKind) -> Bool {
        func family(_ kind: LineKind) -> Int? {
            switch kind {
            case .paragraph: return 0
            case .hint: return 1
            case .task, .bullet, .numbered: return 2
            case .quote: return 3
            case .heading: return 4
            case .code, .table: return 5
            case .blank, .rule, .comment: return nil
            }
        }
        // `---` right under text is a setext heading's underline: the desk
        // would read the text above as a heading.
        if kind == .rule {
            switch above {
            case .paragraph, .hint, .task, .bullet, .numbered, .quote: return true
            default: return false
            }
        }
        guard let line = family(kind), let upper = family(above) else { return false }
        if case .heading = above { return false }
        if case .heading = kind { return true }
        if line == 5 || upper == 5 { return false }
        return line != upper || line == 1
    }

    /// `[] x` and `[x] x` at the start of a line, as Notes' checklist
    /// shortcut, become `- [ ] x` and `- [x] x`.
    static func checkboxShortcut(_ line: String) -> String? {
        let indent = String(line.prefix { $0 == " " || $0 == "\t" })
        let rest = line.dropFirst(indent.count)
        for (typed, written) in [("[] ", "- [ ] "), ("[ ] ", "- [ ] "), ("[x] ", "- [x] "), ("[X] ", "- [x] ")] where rest.hasPrefix(typed) {
            return indent + written + String(rest.dropFirst(typed.count))
        }
        return nil
    }

    /// A line typed in the planner with no marker is a task, and a loose
    /// leading time is written the way the desk writes it (rule 3). The
    /// week's goals take no time. `nil` when the line is already a block
    /// of its own, or empty.
    public static func planned(_ line: String, role: LineRole) -> String? {
        if let shortcut = checkboxShortcut(line) {
            return planned(shortcut, role: role) ?? shortcut
        }
        let indent = String(line.prefix { $0 == " " || $0 == "\t" })
        var words = line.dropFirst(indent.count).trimmingCharacters(in: .whitespaces)
        if let item = Blocks.listItem(line) {
            guard case .task = item.kind, role == .planner, TimePrefix.parse(item.text) == nil,
                  let time = looseTime(item.text)
            else { return nil }
            let head = String(line.prefix(line.count - item.text.count))
            return head + time.formatted + " " + time.rest
        }
        guard !words.isEmpty, !words.hasPrefix("#"), !words.hasPrefix(">"), !words.hasPrefix("|"), !words.hasPrefix("<!--"),
              !TextFile.isThematicBreak(words), !NoteView.isItalicOnly(words)
        else { return nil }
        if role == .planner, let time = looseTime(words) {
            words = time.formatted + " " + time.rest
        }
        return indent + "- [ ] " + words
    }

    /// A time at the start of a planner line in one of the forms people type:
    /// `18:00`, `18.00`, `18`, `6pm`, `6:30pm`, `9-10:30`, `9am-10`. A bare
    /// single digit (`3 calls`) is a count, not a time.
    public static func looseTime(_ text: String) -> (formatted: String, rest: String)? {
        let words = text.trimmingCharacters(in: .whitespaces)
        if let strict = TimePrefix.parse(words) {
            guard !strict.rest.isEmpty else { return nil }
            return (TimePrefix.format(startMinutes: strict.startMinutes, endMinutes: strict.endMinutes), String(strict.rest))
        }
        var scanner = Substring(words)
        let bare = words.prefix { $0.isASCII && $0.isNumber }.count == 1 && !(words.dropFirst().first.map { ":.ap".contains($0.lowercased()) } ?? false)
        guard let start = clock(&scanner, bareNeedsTwoDigits: false) else { return nil }
        var end: Int?
        var probe = scanner.trimmingLeadingWhitespace()
        for separator in ["–", "—", "-", "to "] where probe.hasPrefix(separator) {
            probe = probe.dropFirst(separator.count).trimmingLeadingWhitespace()
            var rest = probe
            if let minutes = clock(&rest, bareNeedsTwoDigits: false, meridiemFrom: start.meridiem) {
                end = minutes.minutes
                scanner = rest
            }
            break
        }
        // `3 calls` is a count; `9-10:30` is a range.
        if bare, end == nil { return nil }
        guard scanner.first == " " else { return nil }
        let rest = scanner.trimmingLeadingWhitespace()
        guard !rest.isEmpty else { return nil }
        // An end before the start was not a range the person meant.
        if let finish = end, finish <= start.minutes { end = nil }
        return (TimePrefix.format(startMinutes: start.minutes, endMinutes: end), String(rest))
    }

    private static func clock(_ text: inout Substring, bareNeedsTwoDigits: Bool, meridiemFrom: Bool? = nil) -> (minutes: Int, meridiem: Bool?)? {
        let hourDigits = text.prefix(2).prefix { $0.isASCII && $0.isNumber }
        guard !hourDigits.isEmpty, var hours = Int(hourDigits) else { return nil }
        var rest = text.dropFirst(hourDigits.count)
        var minutes = 0
        var explicitMinutes = false
        if let separator = rest.first, separator == ":" || separator == "." {
            let digits = rest.dropFirst().prefix(2)
            guard digits.count == 2, digits.allSatisfy({ $0.isASCII && $0.isNumber }), let value = Int(digits) else { return nil }
            minutes = value
            explicitMinutes = true
            rest = rest.dropFirst(3)
        }
        var meridiem: Bool?
        let lowered = rest.lowercased()
        for (suffix, pm) in [("am", false), ("pm", true), ("a", false), ("p", true)] where lowered.hasPrefix(suffix) {
            let after = rest.dropFirst(suffix.count)
            guard after.isEmpty || after.first == " " || after.first == "-" || after.first == "–" else { continue }
            meridiem = pm
            rest = after
            break
        }
        if meridiem == nil, rest.first?.isLetter == true { return nil }
        if meridiem == nil, !explicitMinutes, bareNeedsTwoDigits, hourDigits.count < 2 { return nil }
        if let pm = meridiem ?? (meridiemFrom ?? nil) {
            guard hours >= 1, hours <= 12 else { return nil }
            if pm, hours != 12 { hours += 12 }
            if !pm, hours == 12 { hours = 0 }
        }
        guard hours <= 23, minutes <= 59 else { return nil }
        text = rest
        return (hours * 60 + minutes, meridiem)
    }

    /// The journal's stamp for a new entry typed now (rule 4).
    public static func stamp(clock: String) -> String {
        "**\(clock)** · "
    }

    /// Whether the first character typed on an empty line starts a new
    /// journal entry: the line above is blank, the heading or the hint.
    public static func startsJournalEntry(previous: SyntaxLine?) -> Bool {
        guard let previous else { return true }
        switch previous.kind {
        case .blank, .heading, .hint, .rule: return true
        default: return false
        }
    }

    /// Whether a new journal paragraph takes a stamp (rule 4): it starts a
    /// paragraph, and it is a new moment. That is the minute differs from the
    /// last entry's stamp above it, or the person just came into the Journal
    /// from elsewhere. Two thoughts typed in the same minute stay one entry.
    public static func stampsNewEntry(previous: SyntaxLine?, lastStamp: String?, now: String, arrived: Bool) -> Bool {
        guard startsJournalEntry(previous: previous) else { return false }
        return arrived || lastStamp != now
    }

    /// Where the Journal's *New entry* writes: at the end of `after`, the
    /// section's last written line, `insertion` opens a fresh paragraph.
    public struct JournalEntrySpot: Equatable, Sendable {
        public var after: Int
        public var insertion: String
    }

    /// The spot for a new journal entry under the heading at `heading` (a
    /// line of `lines`): after the last line that is not blank or a rule, so
    /// a desk template's closing `___` stays below the entry instead of
    /// turning into a hairline above it. Right under the heading a plain
    /// newline is enough; after a paragraph or the hint, a blank line keeps
    /// the entry from joining it (rule 5).
    public static func newJournalEntry(in lines: [SyntaxLine], heading: Int) -> JournalEntrySpot {
        var last = heading
        var index = heading + 1
        while index < lines.count, lines[index].role == .journal {
            switch lines[index].kind {
            case .blank, .rule: break
            default: last = index
            }
            index += 1
        }
        let underHeading = lines.indices.contains(last) && { if case .heading = lines[last].kind { return true } else { return false } }()
        return JournalEntrySpot(after: last, insertion: underHeading ? "\n" : "\n\n")
    }

    /// A paste's text with the blank lines at its edges trimmed, so the
    /// boundary holds at most one blank line, as typing would leave it.
    public static func pasted(_ text: String, before: String, after: String) -> String {
        guard text.contains("\n") else { return text }
        var text = text
        let trailingBefore = before.reversed().prefix { $0 == "\n" }.count
        // One newline ends the line above; a second is the one blank line.
        var leading = text.prefix { $0 == "\n" }.count
        while leading > 0, trailingBefore + leading > 2 || (before.isEmpty && leading > 0) {
            text.removeFirst()
            leading -= 1
        }
        let leadingAfter = after.prefix { $0 == "\n" }.count
        var trailing = text.reversed().prefix { $0 == "\n" }.count
        while trailing > 0, trailing + leadingAfter > 2 {
            text.removeLast()
            trailing -= 1
        }
        return text
    }

    /// What goes between a line's words and the line joined onto it by a
    /// backspace: one space when the line above is a list item and neither
    /// side has one, so two items' words don't run together.
    public static func joinGap(above: SyntaxLine, words: String, joined: String) -> String {
        guard above.kind.isListItem, let last = words.last, !last.isWhitespace, let first = joined.first, !first.isWhitespace else { return "" }
        return " "
    }

    /// A change inside one line, kept out of the line's hidden marker: one
    /// that starts in the marker and runs into the words starts where the
    /// words do. The marker's own space can't go with a selection of words,
    /// so a task stays a task (round 6).
    public static func clamped(start: Int, end: Int, in line: SyntaxLine) -> (start: Int, end: Int) {
        guard start < line.contentStart, end > line.contentStart else { return (start, end) }
        return (line.contentStart, end)
    }

    /// Text typed at the end of a line's words when the reminder token
    /// follows with no space between (the words were deleted): the space goes
    /// in with it, so the words never glue to the token.
    public static func typedAtWordsEnd(_ text: String, offset: Int, in line: SyntaxLine) -> String {
        guard let wordsEnd = line.wordsEnd, offset == wordsEnd, !text.isEmpty, !text.contains("\n"),
              !(text.first?.isWhitespace ?? true), line.syntax.contains(where: { $0.start == wordsEnd }),
              Array(line.text.utf16).indices.contains(wordsEnd), Array(line.text.utf16)[wordsEnd] != 32
        else { return text }
        return text + " "
    }

    /// Backspace pressed right after a line's marker: the marker goes and the
    /// words stay. Returns the line without it, or `nil` when the cursor is
    /// not there.
    public static func backspace(line: SyntaxLine, cursor: Int) -> String? {
        let start = line.contentStart
        guard start > 0, cursor == start else { return nil }
        let units = Array(line.text.utf16)
        return String(decoding: units[start...], as: UTF16.self)
    }
}
