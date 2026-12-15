import CryptoKit
import Foundation

public enum NoteKind: String, Codable, Sendable {
    case daily
    case weekly
    /// `health/log/YYYY-MM.md` for the month of the seed's day (V59 §11.3),
    /// made from its title line.
    case healthLog
}

/// The template a write may create its note from. Device-local: the write
/// document only says `create_from_template`, the phone remembers which day.
public struct SeedInfo: Equatable, Codable, Sendable {
    public var kind: NoteKind
    public var day: VaultDay
    public var time: String
}

public struct PlannedWrite: Equatable, Sendable {
    public var document: WriteDocument
    public var seed: SeedInfo?
}

/// The three decisions the inbox screen makes without a ritual (V40 §4).
public enum InboxGesture: String, Sendable {
    case today
    case backlog
    case archive
}

public enum CaptureDestination: String, Codable, CaseIterable, Sendable {
    case today
    case inbox
    case backlog
    /// A task in `reminders.md` that rings (V45 §10.2). Chosen per capture
    /// and never remembered as the entry's chip.
    case reminder

    /// Whether saving with this chip makes it the entry's next one.
    public var isRemembered: Bool { self != .reminder }

    /// The chip an entry opens with, from what was last remembered for it:
    /// Today when nothing was, and never Reminder.
    public static func remembered(_ stored: String?) -> CaptureDestination {
        guard let chip = stored.flatMap(CaptureDestination.init(rawValue:)), chip.isRemembered else { return .today }
        return chip
    }
}

// MARK: What a capture says (V33 §6, V45 §10.2, V48 §8.2)

/// The phone's and the watch's words for a capture, kept in one place so the
/// wrist says exactly what the phone does.
extension CaptureDestination {
    public var title: String {
        switch self {
        case .inbox: return "Inbox"
        case .today: return "Today"
        case .backlog: return "Backlog"
        case .reminder: return "Reminder"
        }
    }

    /// The confirmation once saved; a reminder says when it rings.
    public func savedSentence(due: ReminderDue?, today: VaultDay, now: ClockTime, dateOnlyAt: ClockTime) -> String {
        switch self {
        case .inbox: return "Saved to your inbox"
        case .today: return "Added to today"
        case .backlog: return "Added to Backlog · Soon"
        case .reminder: return due.map { $0.ringsSentence(today: today, now: now, dateOnlyAt: dateOnlyAt) } ?? "Reminder saved"
        }
    }

    /// The hint under the chips. `oneParagraph` is a capture that can only
    /// be one paragraph, as a watch's is: Today then needs only its first
    /// sentence.
    public func hint(due: ReminderDue?, settings: ReminderSettings, today: VaultDay, now: ClockTime, oneParagraph: Bool = false) -> String {
        switch self {
        case .inbox: return "Lands in your inbox. Triage sorts it at the desk."
        case .today: return oneParagraph ? "One line joins today's plan." : "One line joins today's plan. More than one lands in today's note as written."
        case .backlog: return "Goes under Soon in your backlog."
        case .reminder:
            guard let due else { return "Rings when you choose and waits in \(settings.index)." }
            guard due.stillRings(today: today, now: now, dateOnlyAt: settings.dateOnlyAt) else {
                return "Waits in Today, in \(settings.index)."
            }
            return "\(due.ringsSentence(today: today, now: now, dateOnlyAt: settings.dateOnlyAt)) and waits in \(settings.index)."
        }
    }
}

/// When a reminder capture rings, and the id its line gets.
public struct ReminderCapture: Equatable, Sendable {
    public var due: ReminderDue
    public var id: String

    public init(due: ReminderDue, id: String) {
        self.due = due
        self.id = id
    }
}

public enum CaptureKind: String, Codable, Sendable {
    case idea
    case link
}

/// The phone's own record of a capture (V33 §14), so receipts can say what
/// became of it even when it left no inbox note.
public struct CaptureRecord: Equatable, Identifiable, Sendable {
    public var id: Int64 = 0
    public var digest: String
    public var title: String
    public var kind: CaptureKind
    public var destination: CaptureDestination
    public var madeAt: Date
    public var inboxPath: String?
    /// How many pictures the capture carried (V39 §7.5).
    public var imageCount: Int = 0
}

public struct TaskLineParts: Equatable, Sendable {
    /// Indent, bullet, checkbox and the space after it.
    public var head: String
    public var time: String?
    public var text: String
    /// A reminder token closing the words, with the space before it (V45
    /// §4.2), kept apart so an edit of the words never loses it.
    public var token: String?
    /// Trailing comments with the space before them.
    public var tail: String

    public init?(_ raw: String) {
        let indent = raw.prefix { $0 == " " || $0 == "\t" }
        var rest = raw.dropFirst(indent.count)
        guard let marker = rest.first, "-*+".contains(marker) else { return nil }
        rest = rest.dropFirst()
        let gap = rest.prefix { $0 == " " || $0 == "\t" }
        guard !gap.isEmpty else { return nil }
        rest = rest.dropFirst(gap.count)
        guard rest.hasPrefix("[ ]") || rest.hasPrefix("[x]") || rest.hasPrefix("[X]") else { return nil }
        let box = rest.prefix(3)
        rest = rest.dropFirst(3)
        let space = rest.prefix { $0 == " " || $0 == "\t" }
        rest = rest.dropFirst(space.count)
        head = String(indent) + String(marker) + String(gap) + String(box) + (space.isEmpty ? " " : String(space))
        let body = NoteView.strippingTrailingComments(String(rest))
        tail = String(rest.dropFirst(body.count))
        if let time = TimePrefix.parse(body) {
            self.time = time.raw
            text = String(time.rest)
        } else {
            text = body
        }
        // Only a token that ends the words is set apart: one in their middle
        // stays where the person put it.
        let bytes = Array(text.utf8)
        if let range = Reminders.parseLine(text, day: nil)?.token?.range, Bytes.trimmed(bytes[range.upperBound...]).isEmpty {
            let words = Bytes.trimEnd(bytes[..<range.lowerBound])
            token = Bytes.string(bytes[words.endIndex...])
            text = Bytes.string(words)
        }
    }

    /// The `<!--rem:…-->` id among the trailing comments, if any.
    public var reminderID: String? {
        Reminders.parseLine(tail, day: nil)?.id
    }

    public var done: Bool {
        head.contains("[x]") || head.contains("[X]")
    }

    public func line(done: Bool? = nil) -> String {
        var head = head
        if let done {
            for box in ["[ ]", "[x]", "[X]"] {
                if let range = head.range(of: box) {
                    head.replaceSubrange(range, with: done ? "[x]" : "[ ]")
                    break
                }
            }
        }
        return head + (time.map { text.isEmpty ? $0 : $0 + " " } ?? "") + text + (token ?? "") + tail
    }
}

/// Builds the writes the phone is allowed to make (V33 §14) from what the
/// person did. Pure: the store applies and queues what these return.
public struct PhoneWrites: Sendable {
    public var config: VaultConfig
    public var deviceID: String
    public var now: Date
    public var calendar: Calendar

    public init(config: VaultConfig, deviceID: String, now: Date = Date(), calendar: Calendar = .current) {
        self.config = config
        self.deviceID = deviceID
        self.now = now
        self.calendar = calendar
    }

    public var today: VaultDay { VaultDay(now, calendar: calendar) }

    public var clock: String {
        let parts = calendar.dateComponents([.hour, .minute], from: now)
        return String(format: "%02d:%02d", parts.hour ?? 0, parts.minute ?? 0)
    }

    var madeAt: String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.string(from: now)
    }

    /// Local time with its offset, as the desk stamps `captured:`.
    var capturedAt: String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        formatter.timeZone = calendar.timeZone
        return formatter.string(from: now)
    }

    func document(_ kind: WriteKind, path: String) -> WriteDocument {
        WriteDocument(clientID: UUID().uuidString.lowercased(), kind: kind, path: path, madeAt: madeAt, deviceID: deviceID)
    }

    public func dailySeed(_ day: VaultDay) -> SeedInfo {
        SeedInfo(kind: .daily, day: day, time: clock)
    }

    /// What a note is created from when a write reaches it before it exists:
    /// the daily template for a day, the weekly one for a week.
    public func seed(for note: NoteID) -> SeedInfo {
        switch note {
        case .day(let day): return dailySeed(day)
        case .week(let week): return SeedInfo(kind: .weekly, day: week.monday, time: clock)
        }
    }

    /// Creates a note from its template and adds nothing to it. Only an
    /// append can carry the template, so this goes ahead of a tick, an edit
    /// or a removal made on a note the phone drew from the template before
    /// anything had created it. Where the note exists it is a no-op.
    public func noteFromTemplate(_ note: NoteID) -> PlannedWrite {
        var write = document(.append, path: config.path(note))
        write.createFromTemplate = true
        return PlannedWrite(document: write, seed: seed(for: note))
    }

    /// The first 12 hex of `sha256(device ‖ 0 ‖ "thock-ios" ‖ 0 ‖ instant)`:
    /// the desk's capture digest (V13 §6) with the device as the account and
    /// the capture instant as the item id.
    public func captureDigest(salt: String = "") -> String {
        var data = Data(deviceID.utf8)
        data.append(0)
        data.append(Data("thock-ios".utf8))
        data.append(0)
        data.append(Data((String(format: "%.6f", now.timeIntervalSince1970) + salt).utf8))
        return String(SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined().prefix(12))
    }

    // MARK: Capture

    public struct InboxFields {
        public var title: String
        public var body: String
        public var url: String?
        public var kind: String?

        public init(title: String, body: String, url: String? = nil, kind: String? = nil) {
            self.title = title
            self.body = body
            self.url = url
            self.kind = kind
        }
    }

    /// One inbox note in the V13 §6 format, `source: thock-ios`.
    public func inboxNote(_ fields: InboxFields, captureKind: CaptureKind, taken: (String) -> Bool) -> (PlannedWrite, CaptureRecord) {
        let digest = captureDigest()
        let title = Slug.sanitizedTitle(fields.title)
        let parts = calendar.dateComponents([.hour, .minute], from: now)
        let stamp = today.iso + "-" + String(format: "%02d%02d", parts.hour ?? 0, parts.minute ?? 0)
        let base = VaultConfig.join(config.inboxDir, "\(stamp)-\(Slug.make(title))")
        let path = [base, "\(base)-\(digest.prefix(4))", "\(base)-\(digest)"].first { !taken($0 + ".md") } ?? "\(base)-\(digest)"

        var note = "---\n"
        func field(_ key: String, _ value: String) {
            note += (key + ":").padding(toLength: 9, withPad: " ", startingAt: 0) + " " + value + "\n"
        }
        field("source", "thock-ios")
        field("capture", digest)
        field("captured", capturedAt)
        field("title", title)
        if let url = fields.url {
            field("url", url.split(whereSeparator: \.isWhitespace).joined(separator: " "))
        }
        if let kind = fields.kind {
            field("kind", kind)
        }
        note += "---\n\n# \(title)\n"
        let body = fields.body.trimmingCharacters(in: .whitespacesAndNewlines)
        if !body.isEmpty {
            note += "\n" + body + "\n"
        }

        var write = document(.create, path: path + ".md")
        write.content = note
        let record = CaptureRecord(digest: digest, title: title, kind: captureKind, destination: .inbox, madeAt: now, inboxPath: path + ".md")
        return (PlannedWrite(document: write), record)
    }

    // MARK: Pictures (V39 §7)

    /// The link a note carries for a picture: alt text first, a vault-root
    /// path with a leading slash, so the line keeps working when it moves.
    public static func imageLine(path: String, alt: String) -> String {
        "![\(alt)](/\(path))"
    }

    /// Where a picture is filed (V39 §4.1): `images/<day>-<HHmm>-<slug>.<ext>`,
    /// suffixed when the phone already holds that name.
    public func imagePath(for attachment: ImageAttachment, taken: (String) -> Bool) -> String {
        let parts = calendar.dateComponents([.hour, .minute], from: now)
        let stamp = today.iso + "-" + String(format: "%02d%02d", parts.hour ?? 0, parts.minute ?? 0)
        let base = VaultConfig.join(config.imagesDir, "\(stamp)-\(String(Slug.make(attachment.name, fallback: "photo").prefix(40)))")
        let first = "\(base).\(attachment.fileExtension)"
        if !taken(first) { return first }
        for index in 2...99 {
            let candidate = "\(base)-\(index).\(attachment.fileExtension)"
            if !taken(candidate) { return candidate }
        }
        return "\(base)-\(captureDigest().prefix(6)).\(attachment.fileExtension)"
    }

    /// The `put_file` that carries a picture's bytes (V39 §6.2).
    public func putFile(path: String, bytes: Data) -> PlannedWrite {
        var write = document(.putFile, path: path)
        write.contentBase64 = bytes.base64EncodedString()
        write.contentHash = SyncCore.sha256Hex(bytes)
        return PlannedWrite(document: write)
    }

    /// The pictures' writes and the lines that link them, paths chosen so
    /// no two in one capture collide.
    func placeImages(_ images: [ImageAttachment], taken: (String) -> Bool) -> (writes: [PlannedWrite], lines: [String]) {
        var chosen: Set<String> = []
        var writes: [PlannedWrite] = []
        var lines: [String] = []
        for image in images {
            let path = imagePath(for: image) { chosen.contains($0) || taken($0) }
            chosen.insert(path)
            writes.append(putFile(path: path, bytes: image.bytes))
            lines.append(Self.imageLine(path: path, alt: Slug.make(image.name, fallback: "photo")))
        }
        return (writes, lines)
    }

    /// Pictures shared to Thock with no link (V39 §7.3): one inbox note whose
    /// title is the text's first line or `Photo`, the pictures under it.
    public func photoCapture(images: [ImageAttachment], text: String, taken: (String) -> Bool) -> (writes: [PlannedWrite], record: CaptureRecord)? {
        guard !images.isEmpty else { return nil }
        let placed = placeImages(images, taken: taken)
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        var textLines = trimmed.isEmpty ? [] : trimmed.components(separatedBy: "\n")
        let title = textLines.isEmpty ? (images.count == 1 ? "Photo" : "\(images.count) photos") : Inline.plainText(textLines.removeFirst())
        var body = textLines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        body += (body.isEmpty ? "" : "\n\n") + placed.lines.joined(separator: "\n")
        let (note, captured) = inboxNote(InboxFields(title: title, body: body), captureKind: .idea, taken: taken)
        var record = captured
        record.imageCount = images.count
        return (placed.writes + [note], record)
    }

    /// A capture, routed by its destination chip (V33 §6.2). `blocks` is what
    /// the editor produced; `todayNote` is today's note as the phone has it.
    /// Pictures (V39 §7.1) are written first, then linked at the end of the
    /// capture: as the task's continuation when the capture is one task,
    /// otherwise as lines of their own.
    public func capture(blocks: [Block], destination: CaptureDestination, images: [ImageAttachment] = [], reminder: ReminderCapture? = nil, indexText: String? = nil, todayNote: String?, template: String?, taken: (String) -> Bool) -> (writes: [PlannedWrite], record: CaptureRecord)? {
        var content = blocks.filter { $0.kind != .blank }
        if content.allSatisfy({ $0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.kind != .rule }) {
            guard !images.isEmpty else { return nil }
            // Pictures alone: the capture is the picture, named as such.
            content = [Block(id: 0, kind: .paragraph, text: images.count == 1 ? "Photo" : "\(images.count) photos", touched: true)]
        }
        guard let first = content.first else { return nil }
        let placed = placeImages(images, taken: taken)
        let firstLines = first.text.components(separatedBy: "\n")
        let title = Inline.plainText(firstLines[0])
        let single = content.count == 1 && firstLines.count == 1

        switch destination {
        case .inbox:
            var body = Self.inboxBody(content).joined(separator: "\n")
            if !placed.lines.isEmpty {
                body += (body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "" : "\n\n") + placed.lines.joined(separator: "\n")
            }
            let (write, captured) = inboxNote(InboxFields(title: title, body: body), captureKind: .idea, taken: taken)
            var record = captured
            record.imageCount = images.count
            return (placed.writes + [write], record)

        case .today:
            let path = config.dailyPath(today)
            var record = CaptureRecord(digest: captureDigest(), title: title, kind: .idea, destination: .today, madeAt: now, inboxPath: nil)
            record.imageCount = images.count
            let view = NoteView(text: todayNote ?? template.map { Template.expand($0, day: today, time: clock, title: today.formatted(config.daily.filename)) } ?? "", config: config)
            if single {
                var write = document(.append, path: path)
                write.heading = view.planner.heading
                switch first.kind {
                case .task:
                    write.lines = first.markdownLines() + placed.lines.map { "  " + $0 }
                case .paragraph, .heading:
                    // Only a capture that asked for a checkbox becomes a task;
                    // anything else is a note, set apart from the tasks above it.
                    write.lines = [first.text] + placed.lines
                    write.blankLineBefore = true
                default:
                    write.lines = first.markdownLines() + placed.lines
                    write.blankLineBefore = true
                }
                write.placement = .beforeChildren
                write.createFromTemplate = true
                return (placed.writes + [PlannedWrite(document: write, seed: dailySeed(today))], record)
            }
            var write = document(.append, path: path)
            write.heading = proseHeading(in: view)
            write.lines = EditorDocument(blocks: content.map { var block = $0; block.touched = true; return block }).lines()
            if !placed.lines.isEmpty {
                write.lines += [""] + placed.lines
            }
            write.blankLineBefore = true
            write.createFromTemplate = true
            return (placed.writes + [PlannedWrite(document: write, seed: dailySeed(today))], record)

        case .reminder:
            // A reminder needs its time; the sheet sets it before Save shows.
            guard let reminder else { return nil }
            var lines = [reminderLine(firstLines[0], due: reminder.due, id: reminder.id)]
            for line in firstLines.dropFirst() {
                lines.append("  " + line)
            }
            for block in content.dropFirst() {
                var block = block
                block.touched = true
                lines += block.markdownLines().map { "  " + $0 }
            }
            lines += placed.lines.map { "  " + $0 }
            var record = CaptureRecord(digest: captureDigest(), title: title, kind: .idea, destination: .reminder, madeAt: now, inboxPath: nil)
            record.imageCount = images.count
            return (placed.writes + [indexAppend(lines, indexText: indexText)], record)

        case .backlog:
            var write = document(.append, path: config.backlogFile)
            write.heading = HeadingRef(text: config.soonHeading, level: 2)
            var lines = ["- [ ] " + firstLines[0]]
            // Extra lines stay with their task as its indented continuation.
            for line in firstLines.dropFirst() {
                lines.append("  " + line)
            }
            for block in content.dropFirst() {
                var block = block
                block.touched = true
                lines += block.markdownLines().map { "  " + $0 }
            }
            lines += placed.lines.map { "  " + $0 }
            write.lines = lines
            write.placement = .beforeChildren
            var record = CaptureRecord(digest: captureDigest(), title: title, kind: .idea, destination: .backlog, madeAt: now, inboxPath: nil)
            record.imageCount = images.count
            return (placed.writes + [PlannedWrite(document: write)], record)
        }
    }

    /// `## Personal`, or the last of the user's sections when the note has
    /// no such heading, so prose never lands under the agent's voice.
    func proseHeading(in view: NoteView) -> HeadingRef {
        let userCards = view.cards.filter { $0.kind != .agent && $0.kind != .preamble }
        for name in config.personalHeadings {
            let key = SyncCore.headingKey(name)
            if let card = userCards.first(where: { SyncCore.headingKey($0.heading?.text ?? "") == key }), let heading = card.heading {
                return heading
            }
        }
        if let last = userCards.last(where: { $0.kind == .prose })?.heading ?? userCards.last?.heading {
            return last
        }
        return HeadingRef(text: config.personalHeadings.first ?? "Personal", level: 2)
    }

    /// What follows an inbox note's title: everything the editor produced
    /// after the first line, which is the title.
    static func inboxBody(_ content: [Block]) -> [String] {
        guard let first = content.first else { return [] }
        let firstLines = first.text.components(separatedBy: "\n")
        var rest = Array(content.dropFirst())
        if firstLines.count > 1 {
            var remainder = first
            remainder.text = firstLines.dropFirst().joined(separator: "\n")
            rest.insert(remainder, at: 0)
        }
        return EditorDocument(blocks: rest.map { var block = $0; block.touched = true; return block }).lines()
    }

    // MARK: Inbox edits

    /// A waiting inbox note as the capture editor opens it: the title line,
    /// then the body. `nil` when the note has no level-1 heading, which is
    /// what an edit is anchored on.
    public static func inboxEditorText(_ note: String) -> String? {
        let file = TextFile(note)
        guard let heading = file.headings().first(where: { $0.level == 1 }) else { return nil }
        let body = file.lines[file.section(of: heading).body].map(\.text)
        let trimmed = body.drop { $0.trimmingCharacters(in: .whitespaces).isEmpty }
        return ([heading.text] + (trimmed.isEmpty ? [] : [""] + trimmed)).joined(separator: "\n")
    }

    /// Rewrites a waiting inbox note's title and body, leaving its front
    /// matter as captured (the contract has no write that reaches it). The
    /// body is guarded by its hash, so an edit made at the desk meanwhile is
    /// kept beside this one rather than lost. `blocks` are the editor's, so
    /// a block the person left alone is copied through as it was.
    public func inboxEdit(path: String, note: String, blocks: [Block], images: [ImageAttachment] = [], taken: (String) -> Bool = { _ in false }) -> (writes: [PlannedWrite], title: String)? {
        let file = TextFile(note)
        let headings = file.headings()
        guard let heading = headings.first(where: { $0.level == 1 }) else { return nil }
        let content = blocks.filter { $0.kind != .blank }
        guard let titleIndex = blocks.firstIndex(where: { EditorKind(displaying: $0.kind) != nil }),
              !content.allSatisfy({ $0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.kind != .rule })
        else { return nil }
        let first = blocks[titleIndex]
        let title = Slug.sanitizedTitle(Inline.plainText(first.text.components(separatedBy: "\n")[0]))

        var writes: [PlannedWrite] = []
        let section = file.section(of: heading)
        let oldBody = file.lines[section.body].map(\.text)
        var rest = blocks
        rest.remove(at: titleIndex)
        let firstLines = first.text.components(separatedBy: "\n")
        if firstLines.count > 1 {
            rest.insert(Block(id: 0, kind: first.kind, text: firstLines.dropFirst().joined(separator: "\n"), touched: true), at: titleIndex)
        }
        // Blank lines are kept only as they were read; the document puts
        // its own between new blocks.
        rest.removeAll { $0.kind == .blank && $0.source.isEmpty }
        var newBody = Array(EditorDocument(blocks: rest).lines().drop { $0.trimmingCharacters(in: .whitespaces).isEmpty })
        while newBody.last?.trimmingCharacters(in: .whitespaces).isEmpty == true {
            newBody.removeLast()
        }
        // New pictures join the body after what was written (V39 §7.2).
        let placed = placeImages(images, taken: taken)
        if !placed.lines.isEmpty {
            if !newBody.isEmpty { newBody.append("") }
            newBody += placed.lines
        }
        if !newBody.isEmpty {
            newBody.insert("", at: 0)
        }
        writes += placed.writes
        if newBody != oldBody {
            var write = document(.replaceSection, path: path)
            write.heading = NoteView.reference(heading, in: headings)
            write.baseHash = SyncCore.sectionHash(lines: oldBody)
            write.lines = newBody
            writes.append(PlannedWrite(document: write))
        }
        // The heading is renamed last: the section write above names it by
        // its old text.
        if title != Slug.sanitizedTitle(Inline.plainText(heading.text)) {
            let line = file.lines[heading.index].text
            let hash = SyncCore.lineHash(line)
            let mask = file.contentMask()
            let twins = file.wholeFile().body.filter { mask[$0] && SyncCore.lineHash(file.lines[$0].text) == hash }
            var write = document(.replaceLine, path: path)
            write.lineHash = hash
            write.ordinal = twins.firstIndex(of: heading.index) ?? 0
            write.newLine = "# " + title
            writes.append(PlannedWrite(document: write))
        }
        return (writes, title)
    }

    // MARK: Inbox gestures (V40)

    /// Where an inbox note goes once the phone is done with it: the same
    /// name, under the archive folder beside the triage log.
    public static func archivePath(for inboxPath: String) -> String {
        "archives/inbox/" + (inboxPath.split(separator: "/").last.map(String.init) ?? inboxPath)
    }

    /// Whether a note says more than its title: any non-blank line after
    /// the front matter and the first line of content (V40 §5).
    static func inboxHasBody(_ note: String) -> Bool {
        let lines = TextFile(note).lines.map(\.text)
        var index = 0
        if lines.first?.trimmingTrailingWhitespace() == "---" {
            index = 1
            while index < lines.count {
                let trimmed = lines[index].trimmingTrailingWhitespace()
                index += 1
                if trimmed == "---" || trimmed == "..." { break }
            }
        }
        var content = lines[min(index, lines.count)...].filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        if !content.isEmpty { content.removeFirst() }
        return !content.isEmpty
    }

    /// One of the inbox screen's three gestures (V40 §5), as writes in the
    /// order the desk must drain them: the task line first, then the note
    /// into the archive, then the triage log's line.
    public func inboxGesture(_ gesture: InboxGesture, path: String, note: String, todayNote: String?, template: String?) -> [PlannedWrite] {
        let inbox = InboxNote(path: path, content: note)
        let title = Slug.sanitizedTitle(inbox.title)
        let stem = (path.split(separator: "/").last.map(String.init) ?? path).replacingOccurrences(of: ".md", with: "")
        let task = "- [ ] " + title + (Self.inboxHasBody(note) ? " [[\(stem)]]" : "")
        var writes: [PlannedWrite] = []
        let destination: String
        switch gesture {
        case .today:
            let view = NoteView(text: todayNote ?? template.map { Template.expand($0, day: today, time: clock, title: today.formatted(config.daily.filename)) } ?? "", config: config)
            var append = document(.append, path: config.dailyPath(today))
            append.heading = view.planner.heading
            append.lines = [task]
            append.placement = .beforeChildren
            append.createFromTemplate = true
            writes.append(PlannedWrite(document: append, seed: dailySeed(today)))
            destination = "Today · " + view.planner.heading.text
        case .backlog:
            var append = document(.append, path: config.backlogFile)
            append.heading = HeadingRef(text: config.soonHeading, level: 2)
            append.lines = [task]
            append.placement = .beforeChildren
            writes.append(PlannedWrite(document: append))
            destination = "Backlog · " + config.soonHeading
        case .archive:
            destination = "Archived"
        }
        var move = document(.moveFile, path: path)
        move.toPath = Self.archivePath(for: path)
        writes.append(PlannedWrite(document: move))
        // The ritual's own line (V13 §9.5), so both ends' receipts agree.
        var log = document(.append, path: VaultConfig.triageLogPath)
        log.lines = ["- \(today.iso) · \(title) → \(destination)" + (inbox.digest.map { " <!--inbox:\($0)-->" } ?? "")]
        writes.append(PlannedWrite(document: log))
        return writes
    }

    // MARK: Ask

    public static let memoryInboxPath = "memory/inbox.md"
    public static let keptHeading = "Asked on the go"

    /// Facts the agent wants kept, one dated line each, for Reflect to file
    /// at the desk (V28 §5.3, V35 decision 5).
    public func memoryNote(_ text: String) -> PlannedWrite? {
        let lines = text.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
            .prefix(5)
            .map { line -> String in
                let fact = line.hasPrefix("- ") ? String(line.dropFirst(2)) : line
                // The model is asked to date the line; a line it forgot to
                // date still needs one for Reflect.
                let dated = fact.range(of: #"^\d{4}-\d{2}-\d{2}"#, options: .regularExpression) != nil
                return "- " + (dated ? fact : "\(today.iso) · \(fact)")
            }
        guard !lines.isEmpty else { return nil }
        var write = document(.append, path: Self.memoryInboxPath)
        write.lines = Array(lines)
        return PlannedWrite(document: write)
    }

    /// An answer the person chose to keep, under the agent's own heading in
    /// today's note so it never reads as their words (V33 §11).
    public func keptAnswer(question: String, answer: String, todayNote: String?) -> PlannedWrite? {
        let asked = question.split(whereSeparator: \.isNewline).joined(separator: " ").trimmingCharacters(in: .whitespaces)
        var body = answer.trimmingCharacters(in: .whitespacesAndNewlines).components(separatedBy: "\n").map { line -> String in
            // A heading inside the answer would start a new section of the note.
            let trimmed = line.drop { $0 == " " }
            guard trimmed.hasPrefix("#") else { return line }
            let title = trimmed.drop { $0 == "#" }.trimmingCharacters(in: .whitespaces)
            return title.isEmpty ? "" : "**\(title)**"
        }
        while body.last?.trimmingCharacters(in: .whitespaces).isEmpty == true {
            body.removeLast()
        }
        guard !asked.isEmpty, !body.isEmpty else { return nil }
        var write = document(.append, path: config.dailyPath(today))
        let heading = HeadingRef(text: Self.keptHeading, level: 1)
        write.heading = heading
        write.lines = ["**\(clock)** · \(asked)", ""] + body
        if TextFile(todayNote ?? "").resolve(heading) == nil {
            // The first kept answer of the day also makes the heading, and a
            // new heading gets no blank line under it on its own.
            write.lines.insert("", at: 0)
        }
        write.blankLineBefore = true
        write.createFromTemplate = true
        return PlannedWrite(document: write, seed: dailySeed(today))
    }

    // MARK: Health (V59 §11)

    /// The check-in's `## Health` section for `day`, built by the shared
    /// builder: a `replace_section` when the note has one, else an `append`
    /// that adds it (creating the note from its template). `note` is the
    /// phone's copy of the day's note; the section's unknown lines are
    /// taken from it, so a line written there is kept.
    public func healthCheckIn(_ entry: HealthEntry, day: VaultDay, note: String?) -> Result<PlannedWrite, HealthPlacementError> {
        var entry = entry
        entry.other = note.flatMap(Health.parseSection)?.other ?? []
        return Health.sectionOperation(note: note, lines: Health.sectionLines(entry)).map { operation in
            let write = operation.document(clientID: UUID().uuidString.lowercased(), path: config.dailyPath(day), madeAt: madeAt, deviceID: deviceID)
            return PlannedWrite(document: write, seed: write.createFromTemplate ? dailySeed(day) : nil)
        }
    }

    /// One line of the Apple Health log per record, each its own `append`
    /// to its month's file, so a line already there is a no-op on its own.
    public func healthLog(_ records: [HealthLogLine]) -> [PlannedWrite] {
        records.map { record in
            var write = document(.append, path: Health.logPath(record.date))
            write.lines = [Health.formatLogLine(record)]
            write.createFromTemplate = true
            return PlannedWrite(document: write, seed: SeedInfo(kind: .healthLog, day: record.date, time: clock))
        }
    }

    // MARK: Journal

    /// A new timestamped entry at the end of today's Journal (V33 §9).
    public func journalAppend(blocks: [Block], journal: Journal) -> PlannedWrite? {
        let content = blocks.filter { $0.kind != .blank }.map { block -> Block in
            var block = block
            block.touched = true
            return block
        }
        var lines = EditorDocument(blocks: content).lines()
        guard let first = lines.first, !lines.joined().trimmingCharacters(in: .whitespaces).isEmpty else { return nil }
        lines[0] = "**\(clock)** · " + first
        var write = document(.append, path: config.dailyPath(today))
        write.heading = journal.heading
        write.lines = lines
        write.blankLineBefore = true
        write.createFromTemplate = true
        return PlannedWrite(document: write, seed: dailySeed(today))
    }

    /// Replaces one earlier paragraph. A one-line paragraph is a single-line
    /// replacement; a wrapped one needs the section's lines rewritten around
    /// it, guarded by the section's hash.
    public func journalReplace(entry: JournalEntry, newText: String, day: VaultDay, note: String, journal: Journal) -> PlannedWrite? {
        let prefix = entry.time.map { "**\($0)** · " } ?? ""
        return replaceParagraph(at: entry.line, source: entry.source, with: prefix + newText, heading: journal.heading, path: config.dailyPath(day), note: note)
    }

    // MARK: Prose

    /// Replaces one paragraph of a user's section in place (V37 §6, §8). A
    /// one-line paragraph is a single-line replacement; a wrapped one needs
    /// the section's lines rewritten around it, guarded by the section's
    /// hash, so a desk edit in between becomes a conflict, never a loss.
    public func replaceParagraph(at line: Int, source: [String], with newText: String, heading: HeadingRef, path: String, note: String) -> PlannedWrite? {
        let newLines = newText.components(separatedBy: "\n")
        if source.count == 1, newLines.count == 1 {
            guard !SyncCore.lineIdentity(source[0]).isEmpty else { return nil }
            var write = document(.replaceLine, path: path)
            write.heading = heading
            write.lineHash = SyncCore.lineHash(source[0])
            write.ordinal = ordinal(of: line, hash: SyncCore.lineHash(source[0]), in: note, heading: heading)
            write.newLine = newLines[0]
            return PlannedWrite(document: write)
        }
        let file = TextFile(note)
        guard let found = file.resolve(heading) else { return nil }
        let section = file.section(of: found)
        var body = file.lines[section.body].map(\.text)
        // The lines the editor opened may have moved since (a sync landed
        // while it was open): find them again by what they say, or write
        // nothing rather than replace whatever sits there now. Of two copies
        // of the same words, the one nearer where it was opened is it.
        let current = body
        let opened = line - section.start
        let fits = { (start: Int) in start >= 0 && start + source.count <= current.count && Array(current[start..<(start + source.count)]) == source }
        guard let start = current.indices.filter(fits).min(by: { abs($0 - opened) < abs($1 - opened) }) else { return nil }
        var write = document(.replaceSection, path: path)
        write.heading = heading
        write.baseHash = SyncCore.sectionHash(lines: body)
        body.replaceSubrange(start..<(start + source.count), with: newLines)
        write.lines = body
        return PlannedWrite(document: write)
    }

    /// Replaces the paragraph drawn as `block` in a note's prose section.
    public func replaceParagraph(_ block: Block, with newText: String, heading: HeadingRef, note: NoteID, text: String) -> PlannedWrite? {
        replaceParagraph(at: block.line, source: block.source, with: newText, heading: heading, path: config.path(note), note: text)
    }

    /// Appends what the editor holds at the end of a prose section, before
    /// the next heading. The note is created from its template when missing.
    public func appendParagraph(blocks: [Block], heading: HeadingRef, placement: Placement = .end, note: NoteID) -> PlannedWrite? {
        let content = blocks.filter { $0.kind != .blank }.map { block -> Block in
            var block = block
            block.touched = true
            return block
        }
        let lines = EditorDocument(blocks: content).lines()
        guard !lines.joined().trimmingCharacters(in: .whitespaces).isEmpty else { return nil }
        var write = document(.append, path: config.path(note))
        write.heading = heading
        write.placement = placement
        write.lines = lines
        write.blankLineBefore = true
        write.createFromTemplate = true
        return PlannedWrite(document: write, seed: seed(for: note))
    }

    func ordinal(of line: Int, hash: String, in note: String, heading: HeadingRef) -> Int {
        let file = TextFile(note)
        guard let found = file.resolve(heading) else { return 0 }
        let section = file.section(of: found)
        let mask = file.contentMask()
        let twins = section.body.filter { mask[$0] && SyncCore.lineHash(file.lines[$0].text) == hash }
        return twins.firstIndex(of: line) ?? 0
    }

    // MARK: Plan

    // A checklist line is written through the section it was read from
    // (`item.heading`): the planner, the week's goals, or any prose section
    // of the user's own (V37 §8).
    func replace(_ item: PlannerItem, with line: String, note: NoteID) -> PlannedWrite {
        var write = document(.replaceLine, path: config.path(note))
        write.heading = item.heading
        write.lineHash = item.hash
        write.ordinal = item.ordinal
        write.newLine = line
        return PlannedWrite(document: write)
    }

    public func tick(_ item: PlannerItem, note: NoteID) -> PlannedWrite? {
        guard let parts = TaskLineParts(item.raw) else { return nil }
        return replace(item, with: parts.line(done: !item.done), note: note)
    }

    public func setTime(_ item: PlannerItem, startMinutes: Int?, endMinutes: Int?, note: NoteID) -> PlannedWrite? {
        guard var parts = TaskLineParts(item.raw) else { return nil }
        parts.time = startMinutes.map { TimePrefix.format(startMinutes: $0, endMinutes: endMinutes) }
        return replace(item, with: parts.line(), note: note)
    }

    public func editText(_ item: PlannerItem, text: String, note: NoteID) -> PlannedWrite? {
        guard var parts = TaskLineParts(item.raw) else { return nil }
        let cleaned = text.split(whereSeparator: \.isNewline).joined(separator: " ").trimmingCharacters(in: .whitespaces)
        guard !cleaned.isEmpty else { return nil }
        parts.text = cleaned
        return replace(item, with: parts.line(), note: note)
    }

    public func remove(_ item: PlannerItem, note: NoteID) -> PlannedWrite {
        var write = document(.removeLine, path: config.path(note))
        write.heading = item.heading
        write.lineHash = item.hash
        write.ordinal = item.ordinal
        return PlannedWrite(document: write)
    }

    /// The line leaves its section and lands under Soon, as the desk's wrap
    /// flow does. It never creates tomorrow's note a day early (V33 §17 #14).
    public func moveToSoon(_ item: PlannerItem, note: NoteID) -> [PlannedWrite] {
        guard let parts = TaskLineParts(item.raw) else { return [] }
        var append = document(.append, path: config.backlogFile)
        append.heading = HeadingRef(text: config.soonHeading, level: 2)
        // A reminder travels with its token and id and stays one reminder
        // (V45 §13.2): the backlog line becomes its home. A time-only token
        // names no day outside the daily note, so it leaves with its date.
        var token = parts.token ?? ""
        if case .time? = item.reminder?.token?.when, let due = item.reminder?.due {
            token = " " + Reminders.tokenText(due, homeDay: nil)
        }
        append.lines = ["- [ ] " + parts.text + token + (parts.reminderID.map { " " + Reminders.idMarker($0) } ?? "")]
        append.placement = .beforeChildren
        return [remove(item, note: note), PlannedWrite(document: append)]
    }

    /// A new line at the end of the planner, or of the group it was added from.
    /// A new task in a planner group, right under the group's last task so
    /// it stays with the list rather than below text a capture left there
    /// (V46 §4.6). `text` is the note as it stands, for the anchor's ordinal.
    public func addLine(_ text: String, group: PlannerGroup?, planner: Planner, note: NoteID, noteText: String? = nil) -> PlannedWrite? {
        let cleaned = text.split(whereSeparator: \.isNewline).joined(separator: " ").trimmingCharacters(in: .whitespaces)
        guard !cleaned.isEmpty else { return nil }
        var write = document(.append, path: config.path(note))
        write.lines = ["- [ ] " + cleaned]
        let target: PlannerGroup?
        if let group, group.name != nil, let heading = group.heading {
            write.heading = heading
            write.placement = .end
            target = group
        } else {
            write.heading = planner.heading
            write.placement = .beforeChildren
            target = planner.groups.first
        }
        if let last = target?.items.last, let heading = write.heading {
            let ordinal = noteText.map { self.ordinal(of: last.line, hash: last.hash, in: $0, heading: heading) } ?? last.ordinal
            write.after = LineAnchor(lineHash: last.hash, ordinal: ordinal)
        }
        write.createFromTemplate = true
        return PlannedWrite(document: write, seed: seed(for: note))
    }

    // MARK: Clip

    public struct Clip: Sendable {
        public var title: String
        public var url: String
        public var why: String
        public var quote: String?
        /// The readable text, already extracted; `nil` when the person turned
        /// "keep the article text" off or extraction found nothing.
        public var article: String?
        public var makeTask: Bool

        public init(title: String, url: String, why: String, quote: String? = nil, article: String? = nil, makeTask: Bool = false) {
            self.title = title
            self.url = url
            self.why = why
            self.quote = quote
            self.article = article
            self.makeTask = makeTask
        }
    }

    /// An inbox link note plus the readable text under `reference/clips/`
    /// (V33 §10). A second clip of the same page writes only the inbox note.
    public func clip(_ clip: Clip, taken: (String) -> Bool) -> (writes: [PlannedWrite], record: CaptureRecord) {
        let title = Slug.sanitizedTitle(clip.title.isEmpty ? clip.url : clip.title)
        let slug = Slug.make(title, fallback: "clip")
        let clipPath = "\(VaultConfig.clipsDir)/\(slug).md"
        var writes: [PlannedWrite] = []
        var keptText = false
        if let article = clip.article?.trimmingCharacters(in: .whitespacesAndNewlines), !article.isEmpty {
            keptText = true
            if !taken(clipPath) {
                var note = "---\nsource: clip\n"
                note += "url: \(clip.url)\n"
                note += "title: \(title)\n"
                note += "clipped: \(capturedAt)\n---\n\n# \(title)\n\n\(article)\n"
                var write = document(.create, path: clipPath)
                write.content = note
                writes.append(PlannedWrite(document: write))
            }
        }
        var body: [String] = []
        let why = clip.why.trimmingCharacters(in: .whitespacesAndNewlines)
        if !why.isEmpty { body.append(why) }
        body.append(clip.url)
        if keptText { body.append("[[clips/\(slug)]]") }
        if let quote = clip.quote?.trimmingCharacters(in: .whitespacesAndNewlines), !quote.isEmpty {
            body.append(quote.components(separatedBy: "\n").map { $0.isEmpty ? ">" : "> " + $0 }.joined(separator: "\n"))
        }
        let fields = InboxFields(title: title, body: body.joined(separator: "\n\n"), url: clip.url, kind: clip.makeTask ? "read" : nil)
        let (write, record) = inboxNote(fields, captureKind: .link, taken: taken)
        writes.append(write)
        return (writes, record)
    }
}

public enum Receipts {
    /// What became of a capture, from the vault itself: the inbox note still
    /// there, a triage-log line carrying its digest, or neither.
    public static func state(of record: CaptureRecord, exists: (String) -> Bool, log: [TriageLogLine]) -> ReceiptState {
        switch record.destination {
        case .today: return .addedToToday
        case .backlog: return .addedToBacklog
        case .reminder: return .addedToReminders
        case .inbox: break
        }
        if let line = log.last(where: { $0.digest == record.digest }) {
            let key = SyncCore.headingKey(line.destination)
            if key.hasPrefix("discard") {
                return .discarded(day: line.day)
            }
            if key.hasPrefix("archiv") {
                return .archived(day: line.day)
            }
            return .filed(destination: line.destination, day: line.day)
        }
        if let path = record.inboxPath, exists(path) {
            return .waiting
        }
        return .gone
    }
}
