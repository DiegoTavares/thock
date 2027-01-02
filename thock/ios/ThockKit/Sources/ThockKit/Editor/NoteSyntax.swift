import Foundation

/// A run of one line, in UTF-16 code units from the line's start: what the
/// text view counts in.
public struct LineRange: Equatable, Hashable, Sendable {
    public var start: Int
    public var length: Int

    public init(_ start: Int, _ length: Int) {
        self.start = start
        self.length = length
    }

    public var end: Int { start + length }
}

public enum SpanStyle: Equatable, Hashable, Sendable {
    case bold
    case italic
    case code
    case strike
    case link(LinkTarget)
    /// The hour at the start of a task.
    case time
    /// The journal's `HH:MM`.
    case stamp
    case comment
}

public struct StyleSpan: Equatable, Hashable, Sendable {
    public var range: LineRange
    public var style: SpanStyle

    public init(_ range: LineRange, _ style: SpanStyle) {
        self.range = range
        self.style = style
    }
}

extension LineKind {
    public var isListItem: Bool {
        switch self {
        case .task, .bullet, .numbered: return true
        default: return false
        }
    }
}

public enum LineKind: Equatable, Hashable, Sendable {
    case paragraph
    /// A line that is only italic: the template's prompt.
    case hint
    case blank
    case rule
    case heading(level: Int)
    case task(done: Bool)
    case bullet
    case numbered(String)
    case quote
    /// A fence line or a line inside one.
    case code
    case table
    /// A line that is only an HTML comment.
    case comment
}

/// What the section a line sits in is for.
public enum LineRole: Equatable, Hashable, Sendable {
    case plain
    case journal
    /// The day's planner, or one of its groups the person writes in.
    case planner
    /// The week's goals.
    case goals
    /// The planner's `Calendar` group, which the desk's calendar sync keeps.
    case calendar
    /// The day's Reminders group (V45 §7), which the desk keeps.
    case reminders
    /// A level-1 section the agent writes (`VaultConfig.agentHeadings`).
    case agent
}

/// One line of a note as the editor draws it (V64 §4). The text is never
/// changed by reading it: `marker` and `syntax` are the characters to hide,
/// the gutter or the styles standing for them.
public struct SyntaxLine: Equatable, Sendable {
    public var text: String
    public var kind: LineKind
    public var role: LineRole
    /// List nesting, from the indent.
    public var depth: Int = 0
    /// Hidden whether or not the cursor is on the line: a list marker, the
    /// stamp's asterisks. The gutter draws what they stand for.
    public var marker: [LineRange] = []
    /// Hidden only while the cursor is elsewhere.
    public var syntax: [LineRange] = []
    public var spans: [StyleSpan] = []
    /// The agent's words, a calendar line, a copy the desk keeps: a tick at
    /// most, never typing (V64 §7).
    public var isProtected = false
    /// UTF-16 offset of the checkbox's state character (`x` or space).
    public var checkbox: Int?
    /// Where the words start: after a list marker, a quote's `>`, or the
    /// journal's stamp. Backspace there takes the marker away.
    public var contentStart = 0
    /// Where the person's words end: before the trailing comments (a
    /// reminder's id, a calendar marker) and a reminder token right before
    /// them. The end of the line, for the caret and for typing (V64 §5).
    public var wordsEnd: Int?
    /// A rule that draws its hairline: one not next to a level-2 heading,
    /// which draws its own.
    public var drawsRule = false
    /// What a reminder token or a carried copy draws as, after the words:
    /// *Tomorrow 09:00*, *from Tue* (V45 §7.1, §10.4).
    public var chip: LineChip?

    /// An open task whose words are all struck (`- [ ] ~~Gym~~`): set
    /// aside, not done. Drawn apart from a done line, so it doesn't read as
    /// one whose tick went missing.
    public var isDropped: Bool {
        guard kind == .task(done: false) else { return false }
        let units = Array(text.utf16)
        let end = min(wordsEnd ?? units.count, units.count)
        guard contentStart < end else { return false }
        var struck = false
        for index in contentStart..<end where units[index] != 32 {
            if syntax.contains(where: { index >= $0.start && index < $0.end }) { continue }
            guard spans.contains(where: { $0.style == .strike && index >= $0.range.start && index < $0.range.end }) else { return false }
            struck = true
        }
        return struck
    }

    /// Where a done line's strike ends: after the last word, so a trailing
    /// emoji is only dimmed, never crossed out (council round 4). UTF-16.
    public var strikeEnd: Int {
        let end = min(wordsEnd ?? text.utf16.count, text.utf16.count)
        var offset = 0
        var last = contentStart
        for character in text {
            let width = character.utf16.count
            defer { offset += width }
            guard offset >= contentStart, offset + width <= end else { continue }
            if character.isWhitespace || character.isEmoji { continue }
            if syntax.contains(where: { offset >= $0.start && offset < $0.end }) { continue }
            if spans.contains(where: { $0.style == .comment && offset >= $0.range.start && offset < $0.range.end }) { continue }
            last = offset + width
        }
        return last
    }

    /// The line as it reads off the cursor, with every hidden character
    /// gone: what VoiceOver says.
    public var visibleText: String {
        let units = Array(text.utf16)
        var hidden = [Bool](repeating: false, count: units.count)
        for range in marker + syntax where range.start >= 0 && range.end <= units.count {
            for index in range.start..<range.end { hidden[index] = true }
        }
        if kind == .rule || kind == .comment { return "" }
        // A hidden run that held a space (the stamp's ` · `) still parts
        // the words on either side.
        var kept: [UInt16] = []
        var gap = false
        for index in units.indices {
            if hidden[index] {
                if units[index] == 32 { gap = true }
                continue
            }
            if gap, let last = kept.last, last != 32, units[index] != 32 { kept.append(32) }
            gap = false
            kept.append(units[index])
        }
        return String(decoding: kept, as: UTF16.self).trimmingCharacters(in: .whitespaces)
    }
}

/// The words a reminder line shows in place of its token.
public struct LineChip: Equatable, Sendable {
    public var label: String
    public var state: ReminderChipState

    public init(label: String, state: ReminderChipState) {
        self.label = label
        self.state = state
    }
}

/// A whole note read for the editor.
public struct NoteReading: Equatable, Sendable {
    public var lines: [SyntaxLine]
    /// The first line the editor shows: everything above it is the title and
    /// front matter, which the header stands for and the phone never writes.
    public var bodyStart: Int
    /// Runs of protected lines, as file line ranges. Each must survive an
    /// edit whole and in order (V64 §7).
    public var protectedRuns: [Range<Int>]
    /// The planner's own tasks and how many are done, without the calendar's
    /// meetings or the desk's reminder copies.
    public var plannerDone = 0
    public var plannerTotal = 0
    /// Tasks set aside (`- [ ] ~~Gym~~`): neither open nor done, named
    /// apart in the count.
    public var plannerSkipped = 0

    /// The planner's (or the goals') count as the heading shows it: "n of m",
    /// with the set-aside ones named when there are any. `m` counts every
    /// row, so "3 of 4 · 1 skipped" over four rows adds up (council round 4).
    public var plannerCount: String? {
        guard plannerTotal + plannerSkipped > 0 else { return nil }
        let count = "\(plannerDone) of \(plannerTotal + plannerSkipped)"
        return plannerSkipped > 0 ? count + " · \(plannerSkipped) skipped" : count
    }
    /// Every open row is done or set aside: nothing is still waiting.
    public var plannerComplete: Bool { plannerTotal + plannerSkipped > 0 && plannerDone == plannerTotal }
    /// The file line of the planner's (or the goals') heading.
    public var plannerHeading: Int?

    public init(lines: [SyntaxLine] = [], bodyStart: Int = 0, protectedRuns: [Range<Int>] = [], plannerHeading: Int? = nil) {
        self.lines = lines
        self.bodyStart = bodyStart
        self.protectedRuns = protectedRuns
        self.plannerHeading = plannerHeading
    }
}

public enum NoteSyntax {
    /// `day` is the note's own day, for a token that names only a time;
    /// `today` is what the chips are relative to.
    public static func read(_ text: String, kind: NoteKind = .daily, config: VaultConfig, day: VaultDay? = nil, today: VaultDay = .today()) -> NoteReading {
        let file = TextFile(text)
        let mask = file.contentMask()
        let headings = file.headings()
        let checklistNames = kind == .weekly ? config.goalsHeadings : config.plannerHeadings
        let planner = file.resolve(names: checklistNames)
        let journal = kind == .weekly ? nil : file.resolve(names: config.journalHeadings)
        // A desk template can open on its sections (`# Journal`, then
        // `# Day planner`) with no date line: a first heading that names a
        // section is that section, shown and written like any other, not a
        // title to hide.
        let sections = Set([planner?.index, journal?.index].compactMap { $0 })
        let title = headings.first.flatMap { $0.level == 1 && !sections.contains($0.index) ? $0 : nil }

        var bodyStart = 0
        if let title, (0..<title.index).allSatisfy({ !mask[$0] || file.lines[$0].isBlank }) {
            bodyStart = title.index + 1
        } else if let first = mask.firstIndex(of: true), first > 0 {
            bodyStart = first
        } else if mask.allSatisfy({ !$0 }) {
            bodyStart = file.lines.count
        }

        var lines: [SyntaxLine] = []
        var stack: [HeadingLine] = []
        var reading = NoteReading(lines: [], bodyStart: bodyStart, protectedRuns: [], plannerHeading: planner?.index)
        let headingLines = Set(headings.map(\.index))

        for (index, line) in file.lines.enumerated() {
            let text = line.text
            if let heading = headings.first(where: { $0.index == index }) {
                while let top = stack.last, top.level >= heading.level { stack.removeLast() }
                stack.append(heading)
            }
            var role = LineRole.plain
            if let agent = stack.first(where: { $0.level == 1 && $0.index != title?.index }), config.isAgentHeading(agent.text) {
                role = .agent
            } else if let planner, stack.contains(where: { $0.index == planner.index }) {
                role = kind == .weekly ? .goals : .planner
                if kind == .daily, let group = stack.first(where: { $0.level == planner.level + 1 && $0.index > planner.index }) {
                    if SyncCore.headingKey(Inline.plainText(group.text)) == "calendar" {
                        role = .calendar
                    } else if config.reminders.dayHeadings.contains(where: { Reminders.headingMatches(group.text, $0) }) {
                        role = .reminders
                    }
                }
            } else if let journal, stack.contains(where: { $0.index == journal.index }) {
                role = .journal
            }

            var syntax: SyntaxLine
            if !mask[index] {
                // Front matter and fenced code are kept as written.
                syntax = SyntaxLine(text: text, kind: .code, role: role)
            } else {
                syntax = Self.line(text, role: role, isHeading: headingLines.contains(index))
            }
            switch role {
            case .agent:
                syntax.isProtected = true
            case .calendar:
                if case .heading = syntax.kind { syntax.isProtected = true }
            case .reminders:
                switch syntax.kind {
                case .heading, .task: syntax.isProtected = true
                default: break
                }
            default:
                break
            }
            if text.contains("<!--gcal:") { syntax.isProtected = true }
            if mask[index] {
                Self.concealTail(&syntax)
                Self.readReminder(&syntax, day: kind == .daily ? day : nil, today: today)
            }
            // A task set aside (`- [ ] ~~Gym~~`) is neither open nor done.
            if case .task(let done) = syntax.kind, role == .planner || role == .goals {
                if syntax.isDropped {
                    reading.plannerSkipped += 1
                } else {
                    reading.plannerTotal += 1
                    if done { reading.plannerDone += 1 }
                }
            }
            lines.append(syntax)
        }

        for index in lines.indices where lines[index].kind == .rule {
            func neighbour(_ step: Int) -> LineKind? {
                var probe = index + step
                while lines.indices.contains(probe), lines[probe].kind == .blank { probe += step }
                return lines.indices.contains(probe) ? lines[probe].kind : nil
            }
            lines[index].drawsRule = neighbour(-1) != .heading(level: 2) && neighbour(1) != .heading(level: 2)
        }

        var runStart: Int?
        for index in lines.indices {
            // An agent section is one run with its blank lines; every other
            // protected line is a run of its own.
            let protected = lines[index].isProtected
            let continuesAgent = runStart.map { lines[$0].role == .agent && lines[index].role == .agent } ?? false
            if let start = runStart, !(protected && continuesAgent) {
                reading.protectedRuns.append(start..<index)
                runStart = nil
            }
            if protected, runStart == nil {
                runStart = index
            }
        }
        if let start = runStart {
            reading.protectedRuns.append(start..<lines.count)
        }
        reading.lines = lines
        return reading
    }

    /// One line outside front matter and fences.
    static func line(_ text: String, role: LineRole, isHeading: Bool) -> SyntaxLine {
        let units = Array(text.utf16)
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty {
            return SyntaxLine(text: text, kind: .blank, role: role)
        }
        if TextFile.opensFence(text) != nil {
            return SyntaxLine(text: text, kind: .code, role: role)
        }
        if isHeading, let heading = TextFile.heading(in: text) {
            var hashes = 0
            while hashes < units.count, units[hashes] == UInt16(UInt8(ascii: "#")) { hashes += 1 }
            var end = hashes
            while end < units.count, units[end] == 32 || units[end] == 9 { end += 1 }
            var line = SyntaxLine(text: text, kind: .heading(level: heading.level), role: role)
            line.syntax = [LineRange(0, end)]
            line.spans = inline(units, from: end, syntax: &line.syntax)
            return line
        }
        if TextFile.isThematicBreak(text) {
            return SyntaxLine(text: text, kind: .rule, role: role, syntax: [LineRange(0, units.count)])
        }
        if trimmed.hasPrefix("|") {
            return SyntaxLine(text: text, kind: .table, role: role)
        }
        if trimmed.hasPrefix("<!--"), trimmed.hasSuffix("-->") {
            var line = SyntaxLine(text: text, kind: .comment, role: role, syntax: [LineRange(0, units.count)])
            line.spans = [StyleSpan(LineRange(0, units.count), .comment)]
            return line
        }
        let indent = units.prefix { $0 == 32 || $0 == 9 }.count
        let depth = units.prefix(indent).reduce(0) { $0 + ($1 == 9 ? 4 : 1) } / 2
        if units.dropFirst(indent).first == UInt16(UInt8(ascii: ">")) {
            var end = indent + 1
            if end < units.count, units[end] == 32 { end += 1 }
            var line = SyntaxLine(text: text, kind: .quote, role: role, depth: depth, marker: [LineRange(0, end)])
            line.contentStart = end
            line.spans = inline(units, from: end, syntax: &line.syntax)
            return line
        }
        if let item = Blocks.listItem(text) {
            let contentStart = units.count - item.text.utf16.count
            var line = SyntaxLine(text: text, kind: .paragraph, role: role, depth: depth, marker: [LineRange(0, contentStart)])
            line.contentStart = contentStart
            switch item.kind {
            case .task(let done):
                line.kind = .task(done: done)
                // `- [x]`: the state is the character after the bracket.
                if let open = units.prefix(contentStart).firstIndex(of: UInt16(UInt8(ascii: "["))) {
                    line.checkbox = open + 1
                }
            case .numbered(let marker): line.kind = .numbered(marker)
            default: line.kind = .bullet
            }
            var start = contentStart
            if case .task = line.kind, let time = TimePrefix.parse(item.text) {
                let raw = Array(time.raw.utf16)
                line.spans.append(StyleSpan(LineRange(contentStart, raw.count), .time))
                // `09:30 - 11:00` draws as `09:30-11:00`: the spaces around a
                // range's dash are syntax.
                if time.endMinutes != nil, let dash = raw.firstIndex(where: { $0 == 0x2D || $0 == 0x2013 || $0 == 0x2014 }) {
                    var left = dash
                    while left > 0, raw[left - 1] == 32 { left -= 1 }
                    var right = dash + 1
                    while right < raw.count, raw[right] == 32 { right += 1 }
                    if left < dash { line.syntax.append(LineRange(contentStart + left, dash - left)) }
                    if right > dash + 1 { line.syntax.append(LineRange(contentStart + dash + 1, right - dash - 1)) }
                }
                start = contentStart + raw.count
            }
            line.spans += inline(units, from: start, syntax: &line.syntax)
            return line
        }
        var line = SyntaxLine(text: text, kind: .paragraph, role: role)
        var start = 0
        if role == .journal, let stamp = stamp(units) {
            line.marker = [LineRange(0, 2), LineRange(stamp.timeEnd, stamp.end - stamp.timeEnd)]
            line.spans.append(StyleSpan(LineRange(2, stamp.timeEnd - 2), .stamp))
            start = stamp.end
            line.contentStart = stamp.end
        }
        line.spans += inline(units, from: start, syntax: &line.syntax)
        if line.marker.isEmpty, isOnlyItalic(units, spans: line.spans, syntax: line.syntax) {
            line.kind = .hint
        }
        return line
    }

    /// Trailing HTML comments, with the spaces before them, are the desk's:
    /// a reminder's `<!--rem:…-->` id, a calendar marker, the conflict
    /// marker. They are hidden even on the active line, so the caret never
    /// lands in one and typing never splits one (V64 §7).
    static func concealTail(_ line: inout SyntaxLine) {
        switch line.kind {
        case .paragraph, .task, .bullet, .numbered, .quote, .heading: break
        default: return
        }
        let units = Array(line.text.utf16)
        var start = units.count
        var probe = start
        while true {
            while probe > 0, units[probe - 1] == 32 || units[probe - 1] == 9 { probe -= 1 }
            guard probe >= 3, Array(units[(probe - 3)..<probe]) == Array("-->".utf16),
                  let open = NoteSyntax.lastOpen(units, before: probe - 3),
                  // Only the desk's own comments are its tail; one the person
                  // types is their text, kept where it was typed (round 8).
                  tailPrefixes.contains(where: { String(decoding: units[open...], as: UTF16.self).hasPrefix($0) })
            else { break }
            probe = open
            start = open
        }
        guard start < units.count, start >= line.contentStart else { return }
        // One separating space goes with the tail. Any more are still the
        // person's (a deleted token leaves two, collapsed when the line is
        // left): hiding them made the caret skip one, and a backspace took the
        // character before it instead (round 7).
        if start > line.contentStart, units[start - 1] == 32 || units[start - 1] == 9 { start -= 1 }
        line.syntax.removeAll { $0.start >= start }
        line.marker.append(LineRange(start, units.count - start))
        line.wordsEnd = start
    }

    /// The trailing comments the desk writes and pairs lines by.
    static let tailPrefixes = ["<!--rem:", "<!--gcal:", "<!--thock:"]

    static func lastOpen(_ units: [UInt16], before end: Int) -> Int? {
        let open = Array("<!--".utf16)
        var index = end - open.count
        while index >= 0 {
            if Array(units[index..<(index + open.count)]) == open { return index }
            index -= 1
        }
        return nil
    }

    /// A reminder's `(@…)` token is syntax, drawn as its chip off the active
    /// line; a copy the desk keeps in the day's Reminders section hides its
    /// ` · due · [[note]]` tail and shows *from Tue* when it was carried.
    static func readReminder(_ line: inout SyntaxLine, day: VaultDay?, today: VaultDay) {
        switch line.kind {
        case .paragraph, .task, .bullet, .numbered, .quote: break
        default: return
        }
        let text = line.text
        if line.role == .reminders, let mirror = MirrorLine(parsing: text) {
            let tail = mirror.carried.map { Reminders.mirrorSeparator + $0.description } ?? Reminders.mirrorSeparator + "[["
            if let found = text.range(of: tail, options: .backwards) {
                let start = text.utf16.distance(from: text.utf16.startIndex, to: found.lowerBound)
                line.marker.append(LineRange(start, text.utf16.count - start))
            }
            if mirror.mark == nil, let carried = mirror.carried {
                line.chip = LineChip(label: "from \(carried.date.formatted("ddd"))", state: .overdue)
            }
            return
        }
        guard let reminder = Reminders.parseLine(text, day: day) else { return }
        guard let token = reminder.token else {
            // An id whose token was deleted: still a reminder, waiting for
            // a day.
            if reminder.id != nil { line.chip = LineChip(label: "which day?", state: .noDay) }
            return
        }
        let utf8 = text.utf8
        guard token.range.lowerBound >= 0, token.range.upperBound <= utf8.count else { return }
        let lower = utf8.index(utf8.startIndex, offsetBy: token.range.lowerBound)
        let upper = utf8.index(utf8.startIndex, offsetBy: token.range.upperBound)
        var start = text.utf16.distance(from: text.utf16.startIndex, to: lower)
        let end = text.utf16.distance(from: text.utf16.startIndex, to: upper)
        // The space before the token goes with it, so the words end clean.
        let units = Array(text.utf16)
        // Never the marker's own space: an emptied task keeps `- [ ] `.
        if start > line.contentStart, units[start - 1] == 32 { start -= 1 }
        line.syntax.append(LineRange(start, end - start))
        // A token right before the trailing comments, or at the end, is not
        // where the words end; typing at the end goes before it.
        if end == (line.wordsEnd ?? units.count) {
            line.wordsEnd = start
        }
        line.chip = ReminderChip(reminder, today: today).map { LineChip(label: $0.label, state: $0.state) }
    }

    /// `**HH:MM** · ` at the start of a journal line: where the time ends and
    /// where the words start.
    static func stamp(_ units: [UInt16]) -> (timeEnd: Int, end: Int)? {
        let text = String(decoding: units, as: UTF16.self)
        guard text.hasPrefix("**") else { return nil }
        let rest = text.dropFirst(2)
        guard let close = rest.range(of: "**") else { return nil }
        let inner = rest[..<close.lowerBound]
        guard let time = TimePrefix.parse(inner), time.endMinutes == nil, time.rest.isEmpty else { return nil }
        let timeEnd = 2 + inner.utf16.count
        var end = timeEnd + 2
        while end < units.count, units[end] == 32 { end += 1 }
        if end < units.count, units[end] == 0xB7 {
            end += 1
            while end < units.count, units[end] == 32 { end += 1 }
        }
        return (timeEnd, end)
    }

    private static func isOnlyItalic(_ units: [UInt16], spans: [StyleSpan], syntax: [LineRange]) -> Bool {
        let italic = spans.filter { $0.style == .italic || $0.style == .code || $0.style == .comment }.map(\.range)
        guard !italic.isEmpty else { return false }
        for (offset, unit) in units.enumerated() where unit != 32 && unit != 9 {
            let covered = italic.contains { offset >= $0.start && offset < $0.end } || syntax.contains { offset >= $0.start && offset < $0.end }
            if !covered { return false }
        }
        return true
    }

    // MARK: Inline

    private static let star = UInt16(UInt8(ascii: "*"))
    private static let underscore = UInt16(UInt8(ascii: "_"))
    private static let backtick = UInt16(UInt8(ascii: "`"))
    private static let tilde = UInt16(UInt8(ascii: "~"))
    private static let open = UInt16(UInt8(ascii: "["))
    private static let close = UInt16(UInt8(ascii: "]"))
    private static let backslash = UInt16(UInt8(ascii: "\\"))
    private static let less = UInt16(UInt8(ascii: "<"))

    /// Bold, italic, code, strike, links and comments from `start` on. The
    /// delimiters go into `syntax`; what they style comes back as spans.
    static func inline(_ units: [UInt16], from start: Int, syntax: inout [LineRange]) -> [StyleSpan] {
        var spans: [StyleSpan] = []
        var index = start
        while index < units.count {
            let unit = units[index]
            if unit == backslash, index + 1 < units.count, isPunctuation(units[index + 1]) {
                syntax.append(LineRange(index, 1))
                index += 2
                continue
            }
            if unit == less, starts(units, at: index, with: "<!--"), let end = find(units, "-->", from: index + 4) {
                // A comment in the words is the person's text: drawn dim, never
                // hidden, so what is typed after it stays after it. The desk's
                // trailing comments are hidden as the line's tail instead.
                let range = LineRange(index, end + 3 - index)
                spans.append(StyleSpan(range, .comment))
                index = end + 3
                continue
            }
            if unit == backtick {
                var fence = 0
                while index + fence < units.count, units[index + fence] == backtick { fence += 1 }
                if let closeAt = findRun(units, of: backtick, length: fence, from: index + fence) {
                    syntax.append(LineRange(index, fence))
                    syntax.append(LineRange(closeAt, fence))
                    spans.append(StyleSpan(LineRange(index + fence, closeAt - index - fence), .code))
                    index = closeAt + fence
                    continue
                }
                index += fence
                continue
            }
            if unit == open, index + 1 < units.count, units[index + 1] == open,
               let end = find(units, "]]", from: index + 2), end > index + 2
            {
                let inner = String(decoding: units[(index + 2)..<end], as: UTF16.self)
                let pipe = inner.utf16.firstIndex(of: UInt16(UInt8(ascii: "|"))).map { inner.utf16.distance(from: inner.utf16.startIndex, to: $0) }
                let target = pipe.map { String(decoding: Array(inner.utf16)[0..<$0], as: UTF16.self) } ?? inner
                if let pipe {
                    syntax.append(LineRange(index, 2 + pipe + 1))
                } else {
                    syntax.append(LineRange(index, 2))
                }
                syntax.append(LineRange(end, 2))
                let labelStart = pipe.map { index + 2 + $0 + 1 } ?? index + 2
                spans.append(StyleSpan(LineRange(labelStart, end - labelStart), .link(.note(target))))
                index = end + 2
                continue
            }
            if unit == open, let labelEnd = find(units, "](", from: index + 1), let urlEnd = find(units, ")", from: labelEnd + 2), labelEnd > index + 1 {
                let url = String(decoding: units[(labelEnd + 2)..<urlEnd], as: UTF16.self)
                syntax.append(LineRange(index, 1))
                syntax.append(LineRange(labelEnd, urlEnd + 1 - labelEnd))
                let label = LineRange(index + 1, labelEnd - index - 1)
                spans.append(StyleSpan(label, .link(.web(url))))
                var inner: [LineRange] = []
                spans += inline(Array(units[0..<labelEnd]), from: index + 1, syntax: &inner)
                syntax += inner
                index = urlEnd + 1
                continue
            }
            if unit == star || unit == underscore || unit == tilde {
                var run = 0
                while index + run < units.count, units[index + run] == unit { run += 1 }
                let length: Int
                let style: SpanStyle
                if unit == tilde {
                    guard run >= 2 else {
                        index += run
                        continue
                    }
                    length = 2
                    style = .strike
                } else {
                    length = run >= 2 ? 2 : 1
                    style = length == 2 ? .bold : .italic
                }
                if opens(units, at: index, length: length, delimiter: unit),
                   let closeAt = closing(units, from: index + length, length: length, delimiter: unit), closeAt > index + length
                {
                    syntax.append(LineRange(index, length))
                    syntax.append(LineRange(closeAt, length))
                    spans.append(StyleSpan(LineRange(index + length, closeAt - index - length), style))
                    var inner: [LineRange] = []
                    spans += inline(Array(units[0..<closeAt]), from: index + length, syntax: &inner)
                    syntax += inner
                    index = closeAt + length
                    continue
                }
                index += run
                continue
            }
            index += 1
        }
        return spans
    }

    private static func isPunctuation(_ unit: UInt16) -> Bool {
        guard unit < 128 else { return false }
        return "\\`*_{}[]()#+-.!|~<>".utf16.contains(unit)
    }

    private static func isWordCharacter(_ unit: UInt16) -> Bool {
        guard let scalar = Unicode.Scalar(unit) else { return true }
        return CharacterSet.alphanumerics.contains(scalar)
    }

    private static func isSpace(_ unit: UInt16) -> Bool {
        unit == 32 || unit == 9
    }

    /// A delimiter opens when the next character is not a space, and an
    /// underscore also needs no word character right before it (`snake_case`).
    private static func opens(_ units: [UInt16], at index: Int, length: Int, delimiter: UInt16) -> Bool {
        let next = index + length
        guard next < units.count, !isSpace(units[next]) else { return false }
        if delimiter == underscore, index > 0, isWordCharacter(units[index - 1]) { return false }
        return true
    }

    private static func closing(_ units: [UInt16], from start: Int, length: Int, delimiter: UInt16) -> Int? {
        var index = start
        while index + length <= units.count {
            if units[index] == backslash {
                index += 2
                continue
            }
            if units[index] == backtick, let end = findRun(units, of: backtick, length: 1, from: index + 1) {
                index = end + 1
                continue
            }
            if (index..<(index + length)).allSatisfy({ units[$0] == delimiter }), index > start, !isSpace(units[index - 1]) {
                let after = index + length
                let runContinues = after < units.count && units[after] == delimiter
                if length == 1, runContinues {
                    index += 2
                    continue
                }
                if delimiter == underscore, after < units.count, isWordCharacter(units[after]) {
                    index += 1
                    continue
                }
                return index
            }
            index += 1
        }
        return nil
    }

    private static func starts(_ units: [UInt16], at index: Int, with text: String) -> Bool {
        let wanted = Array(text.utf16)
        return index + wanted.count <= units.count && Array(units[index..<(index + wanted.count)]) == wanted
    }

    private static func find(_ units: [UInt16], _ text: String, from start: Int) -> Int? {
        let wanted = Array(text.utf16)
        guard start <= units.count - wanted.count else { return nil }
        for index in start...(units.count - wanted.count) where Array(units[index..<(index + wanted.count)]) == wanted {
            return index
        }
        return nil
    }

    private static func findRun(_ units: [UInt16], of unit: UInt16, length: Int, from start: Int) -> Int? {
        var index = start
        while index < units.count {
            if units[index] == unit {
                var run = 0
                while index + run < units.count, units[index + run] == unit { run += 1 }
                if run == length { return index }
                index += run
                continue
            }
            index += 1
        }
        return nil
    }
}

// MARK: Protection

public enum NoteProtection {
    /// The comments the desk pairs a line by: a reminder's id, a calendar
    /// event's. Losing one cuts the line off from its reminder or event.
    static let idPrefixes = ["<!--rem:", "<!--gcal:"]

    /// Whether every id comment survives whole, or goes with its whole line
    /// (V64 §7). Editing a line's words or its reminder token keeps the id;
    /// a change that leaves part of one, or keeps the line without it, is
    /// refused.
    /// Whether `after` keeps every desk id `before` has, whole or with its
    /// whole line: the editor's last check before it saves.
    public static func keepsIDs(before: String, after: String) -> Bool {
        keepsIDs(old: TextFile(before).lines.map(\.text), new: TextFile(after).lines.map(\.text))
    }

    static func keepsIDs(old: [String], new: [String]) -> Bool {
        for hunk in NoteDiff.hunks(base: old, current: new) {
            let added = hunk.new.joined(separator: "\n")
            for line in hunk.old {
                for id in ids(in: line) where !added.contains(id) {
                    let value = id.dropFirst(4).dropLast(3).split(separator: ":").last.map(String.init) ?? ""
                    let lineGone = hunk.new.count < hunk.old.count
                    if !lineGone || (!value.isEmpty && added.contains(value)) { return false }
                }
            }
        }
        return true
    }

    static func ids(in line: String) -> [String] {
        var found: [String] = []
        var rest = line[...]
        while let open = rest.range(of: "<!--") {
            guard let close = rest.range(of: "-->", range: open.upperBound..<rest.endIndex) else { break }
            let comment = String(rest[open.lowerBound..<close.upperBound])
            if idPrefixes.contains(where: comment.hasPrefix) { found.append(comment) }
            rest = rest[close.upperBound...]
        }
        return found
    }

    /// Whether replacing the editor's text `before` with `after` keeps every
    /// protected run whole and in order, and adds nothing inside a run or
    /// after one that ends the note (V64 §7). Lines are file lines: both
    /// texts are whole notes.
    public static func allows(before: String, after: String, kind: NoteKind, config: VaultConfig) -> Bool {
        let reading = NoteSyntax.read(before, kind: kind, config: config)
        let old = reading.lines.map(\.text)
        let new = TextFile(after).lines.map(\.text)
        guard keepsIDs(old: old, new: new) else { return false }
        guard !reading.protectedRuns.isEmpty else { return true }
        var cursor = 0
        for run in reading.protectedRuns {
            let wanted = Array(old[run])
            var found: Int?
            var start = cursor
            while start + wanted.count <= new.count {
                if Array(new[start..<(start + wanted.count)]) == wanted {
                    found = start
                    break
                }
                start += 1
            }
            guard let at = found else { return false }
            cursor = at + wanted.count
            if run.upperBound == old.count, cursor != new.count { return false }
        }
        return true
    }
}

extension Character {
    /// Drawn as a picture: `📖`, `☎️`, `🧑‍🦯`. A digit or `#`, emoji only with
    /// a keycap after it, is not.
    var isEmoji: Bool {
        let scalars = unicodeScalars
        guard let first = scalars.first, first.properties.isEmoji else { return false }
        return first.properties.isEmojiPresentation || scalars.contains { $0.value == 0xFE0F || $0.value == 0x200D }
    }
}
