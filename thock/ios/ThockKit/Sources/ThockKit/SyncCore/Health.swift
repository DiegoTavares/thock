import Foundation

// The Health Routine's file grammars (V59 §6): the check-in definition
// (`health/check-in.md`), the medications note and when a medication is
// expected, the `## Health` section a check-in writes into the daily note,
// and the lines of `health/log/YYYY-MM.md`, energy readings among them, and
// when an energy prompt is open (V63 §5). A port of the desk's
// `thock_sync_core::health`, held to the same vectors (`health.json`), so
// both devices agree on every byte.
//
// Like the reminder port it reads UTF-8 bytes where the desk compares bytes,
// so a combining mark never changes what a line says.

/// A wall-clock minute with no time zone: when a check-in was answered, or
/// when a bedtime is due. Written `YYYY-MM-DD HH:MM`.
public struct LocalMinute: Hashable, Comparable, Sendable, CustomStringConvertible {
    public var day: VaultDay
    public var time: ClockTime

    public init(day: VaultDay, time: ClockTime) {
        self.day = day
        self.time = time
    }

    public init(_ date: Date, calendar: Calendar = .current) {
        let parts = calendar.dateComponents([.hour, .minute], from: date)
        self.init(day: VaultDay(date, calendar: calendar), time: ClockTime(clampingHour: parts.hour ?? 0, minute: parts.minute ?? 0))
    }

    /// `YYYY-MM-DD HH:MM` exactly, zero padded, one space: seconds, a `T`
    /// or `9:05` don't read.
    public init?(_ text: String) {
        let bytes = Array(text.utf8)
        guard bytes.count == 16, bytes[10] == UInt8(ascii: " "),
              let day = Reminders.parseISODate(bytes[0..<10]),
              bytes[11...].prefix(2).allSatisfy(Bytes.isDigit),
              let time = Reminders.parseClock(bytes[11...])
        else { return nil }
        self.init(day: day, time: time)
    }

    public var description: String { "\(day.iso) \(time)" }

    /// This minute moved by `minutes` of wall-clock time, across days.
    public func adding(minutes: Int) -> LocalMinute {
        let total = time.minutes + minutes
        let rest = (total % 1440 + 1440) % 1440
        let days = (total - rest) / 1440
        return LocalMinute(day: day.adding(days: days), time: ClockTime(clampingHour: rest / 60, minute: rest % 60))
    }

    /// This minute in `calendar`'s time zone.
    public func date(in calendar: Calendar = .current) -> Date? {
        calendar.date(from: DateComponents(year: day.year, month: day.month, day: day.day, hour: time.hour, minute: time.minute))
    }

    public static func < (left: LocalMinute, right: LocalMinute) -> Bool {
        (left.day, left.time) < (right.day, right.time)
    }
}

/// When the bedtime prompt rings (§6.1).
public enum Bedtime: Hashable, Sendable {
    case at(ClockTime)
    /// `Bedtime: off`: no prompt on either device; the check-in still works
    /// by hand.
    case off

    /// 21:30, used when the line is missing or can't be read.
    public static let defaultTime = ClockTime(clampingHour: 21, minute: 30)
}

/// One toggle of the check-in: the label as written and its key.
public struct CheckInItem: Hashable, Sendable {
    public var label: String
    public var key: String

    public init(label: String, key: String) {
        self.label = label
        self.key = key
    }
}

/// `health/check-in.md` read (§6.1).
public struct CheckInDefinition: Hashable, Sendable {
    public var bedtime: Bedtime = .at(Bedtime.defaultTime)
    public var symptoms: [CheckInItem] = []
    public var exposures: [CheckInItem] = []
    /// When to ask about energy, sorted, each once, at most four. Empty is no
    /// prompt (V63 §5.1).
    public var energy: [ClockTime] = []

    public init(bedtime: Bedtime = .at(Bedtime.defaultTime), symptoms: [CheckInItem] = [], exposures: [CheckInItem] = [], energy: [ClockTime] = []) {
        self.bedtime = bedtime
        self.symptoms = symptoms
        self.exposures = exposures
        self.energy = energy
    }
}

/// Monday first, as the desk's `chrono::Weekday` counts.
public enum Weekday: Int, Hashable, Sendable, CaseIterable {
    case mon, tue, wed, thu, fri, sat, sun

    public init(_ day: VaultDay) {
        // `VaultDay.weekday` is 1 for Sunday through 7 for Saturday.
        self = Weekday(rawValue: (day.weekday + 5) % 7) ?? .mon
    }

    static let names = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]

    public var short: String { String(Self.names[rawValue].prefix(3)) }
}

/// When a medication is taken (§6.2).
public enum Schedule: Hashable, Sendable {
    case daily
    case asNeeded
    /// The weekdays it is taken on, Monday first, each once.
    case days([Weekday])

    /// `daily`, `as needed`, `weekdays`, or a comma list of `mon`…`sun`
    /// (full names too). Anything else is `daily`, the default.
    public init(parsing value: String) {
        let value = Tags.lowercased(Bytes.trimmed(value))
        switch value {
        case "", "daily", "every day":
            self = .daily
            return
        case "as needed", "as-needed":
            self = .asNeeded
            return
        case "weekdays":
            self = .days([.mon, .tue, .wed, .thu, .fri])
            return
        default:
            break
        }
        var days: [Weekday] = []
        for part in Health.commaParts(value) {
            let text = Bytes.trimmed(part)
            guard text.utf8.count >= 3, let index = Weekday.names.firstIndex(where: { $0.hasPrefix(text) }),
                  let day = Weekday(rawValue: index)
            else {
                self = .daily
                return
            }
            if !days.contains(day) {
                days.append(day)
            }
        }
        self = .days(days.sorted { $0.rawValue < $1.rawValue })
    }

    func includes(_ day: Weekday) -> Bool {
        switch self {
        case .daily: return true
        case .asNeeded: return false
        case .days(let days): return days.contains(day)
        }
    }
}

/// One `##` section of `health/medications.md`.
public struct Medication: Hashable, Sendable {
    /// The heading as written.
    public var name: String
    /// `Health.key(name)`: what `Took:` and `Missed:` list.
    public var key: String
    public var dose: String?
    public var schedule: Schedule = .daily
    public var since: VaultDay?
    public var until: VaultDay?
    /// Every other `- Key: value` line, kept as written and ignored.
    public var other: [[String]] = []

    /// Taken in this period at all: `day` is within `Since:`…`Until:`.
    /// Active medications are offered in the check-in, `as needed` ones
    /// included.
    public func isActive(on day: VaultDay) -> Bool {
        (since.map { $0 <= day } ?? true) && (until.map { day <= $0 } ?? true)
    }

    /// Expected on `day`: active and scheduled for its weekday. `as needed`
    /// is never expected, so never missed.
    public func isExpected(on day: VaultDay) -> Bool {
        isActive(on: day) && schedule.includes(Weekday(day))
    }
}

/// The first answer of a check-in (§6.3).
public enum CheckIn: Hashable, Sendable {
    case nothingUnusual
    /// Symptom keys, in the order they were ticked or written.
    case symptoms([String])
}

/// A `## Health` section read (§6.3). `nil` on `had`/`took` means the line
/// is absent (the question wasn't asked, or no medication was active); an
/// empty list means `nothing`. Values are keys.
public struct HealthEntry: Hashable, Sendable {
    public var checkIn: CheckIn?
    public var had: [String]?
    public var took: [String]?
    public var note: String?
    public var answered: LocalMinute?
    /// Everything else in the section, as one block of lines as written,
    /// blank lines inside it included. Kept below the known lines, after one
    /// blank line, on rewrite.
    public var other: [String] = []

    public init(checkIn: CheckIn? = nil, had: [String]? = nil, took: [String]? = nil, note: String? = nil, answered: LocalMinute? = nil, other: [String] = []) {
        self.checkIn = checkIn
        self.had = had
        self.took = took
        self.note = note
        self.answered = answered
        self.other = other
    }
}

/// Why a check-in can't be placed in a note.
public enum HealthPlacementError: Error, Hashable, Sendable, CustomStringConvertible {
    /// The section would land where the note's own parse can't see it, such
    /// as inside a code fence that never closes (opened on this line,
    /// counting from 1), so every save would add another copy.
    case unreachable(Int)

    public var description: String {
        switch self {
        case .unreachable(let line):
            return "the note has a code block that never closes (line \(line)); close it, then check in again"
        }
    }
}

/// The write that puts a check-in's section in a note, before it has a
/// client id and a path (`Health.sectionOperation`).
public enum HealthOperation: Equatable, Sendable {
    case replaceSection(heading: HeadingRef, baseHash: String, lines: [String])
    case append(heading: HeadingRef?, lines: [String], createFromTemplate: Bool, after: LineAnchor?)

    public var kind: WriteKind {
        switch self {
        case .replaceSection: return .replaceSection
        case .append: return .append
        }
    }

    /// The operation as a write document. `placement` is `end` and there is
    /// no blank line before, as the desk builds it.
    public func document(clientID: String, path: String, madeAt: String, deviceID: String) -> WriteDocument {
        var write = WriteDocument(clientID: clientID, kind: kind, path: path, madeAt: madeAt, deviceID: deviceID)
        switch self {
        case .replaceSection(let heading, let baseHash, let lines):
            write.heading = heading
            write.baseHash = baseHash
            write.lines = lines
        case .append(let heading, let lines, let createFromTemplate, let after):
            write.heading = heading
            write.lines = lines
            write.createFromTemplate = createFromTemplate
            write.after = after
        }
        return write
    }
}

/// One line of `health/log/YYYY-MM.md` (§6.4).
public struct HealthLogLine: Hashable, Sendable {
    /// The day the record belongs to; a night's sleep is dated by the wake
    /// day.
    public var date: VaultDay
    public var record: HealthRecord
    /// The text of the trailing `<!--hk:…-->` marker, without `hk:`.
    public var marker: String?

    public init(date: VaultDay, record: HealthRecord, marker: String?) {
        self.date = date
        self.record = record
        self.marker = marker
    }
}

public enum HealthRecord: Hashable, Sendable {
    case sleep(Sleep)
    case workout(Workout)
    case vitals(Vitals)
    case energy(Energy)
}

/// A self-reported energy level at the minute it was answered (V63 §5.2).
public struct Energy: Hashable, Sendable {
    public var time: ClockTime
    /// From 1 (drained) to 5 (full).
    public var level: Int

    public init(time: ClockTime, level: Int) {
        self.time = time
        self.level = level
    }
}

/// Durations are whole minutes. Numbers fit in 32 bits, as on the desk.
public struct Sleep: Hashable, Sendable {
    public var start: ClockTime
    public var end: ClockTime
    public var asleep: UInt32
    public var deep: UInt32?
    public var rem: UInt32?
    public var core: UInt32?
    public var awake: UInt32?

    public init(start: ClockTime, end: ClockTime, asleep: UInt32, deep: UInt32? = nil, rem: UInt32? = nil, core: UInt32? = nil, awake: UInt32? = nil) {
        self.start = start
        self.end = end
        self.asleep = asleep
        self.deep = deep
        self.rem = rem
        self.core = core
        self.awake = awake
    }
}

public struct Workout: Hashable, Sendable {
    /// Lowercased and hyphenated: `cycling`, `traditional-strength-training`.
    public var activity: String
    public var start: ClockTime
    public var minutes: UInt32
    public var energyKcal: UInt32?

    public init(activity: String, start: ClockTime, minutes: UInt32, energyKcal: UInt32? = nil) {
        self.activity = activity
        self.start = start
        self.minutes = minutes
        self.energyKcal = energyKcal
    }
}

public struct Vitals: Hashable, Sendable {
    public var restingHeartRate: UInt32?
    public var heartRateVariability: UInt32?
    public var steps: UInt32?
    public var activeKcal: UInt32?

    public init(restingHeartRate: UInt32? = nil, heartRateVariability: UInt32? = nil, steps: UInt32? = nil, activeKcal: UInt32? = nil) {
        self.restingHeartRate = restingHeartRate
        self.heartRateVariability = heartRateVariability
        self.steps = steps
        self.activeKcal = activeKcal
    }

    public var isEmpty: Bool { self == Vitals() }
}

public enum Health {
    /// The heading a check-in owns in the daily note.
    public static let heading = "Health"
    public static let checkInPath = "health/check-in.md"
    public static let medicationsPath = "health/medications.md"
    public static let logDir = "health/log"
    /// The Routine's id in the vault's registry (`[[routines.installed]]`).
    public static let routineID = "health"
    public static let conventionsPath = "routines/health/conventions.md"
    /// Before this hour a check-in belongs to the previous day (§8.1).
    public static let dayRolloverHour = 4
    /// The most energy prompts a day: the earliest four times are kept.
    public static let maxEnergyTimes = 4
    /// Drained (1) to full (5).
    public static let energyLevels = 1...5
    /// How long an energy prompt stays open at most.
    static let energySlotMinutes = 120
    /// How long before its time a reading still answers a slot.
    static let energyEarlyMinutes = 30

    /// The desk's `CONFLICT_MARKER`, read with or without a space before it.
    static let conflictMarker = "<!--thock:also-->"
    static let nothingUnusual = "nothing unusual"
    static let nothing = "nothing"

    /// A label's key: lowercased, every run of characters that are not
    /// letters or digits turned into one `-`, with none at either end.
    public static func key(_ label: String) -> String {
        // Built and trimmed scalar by scalar: `String`'s `hasSuffix` and
        // `removeLast` see grapheme clusters, which a Prepend letter or a
        // combining mark would glue to the dash.
        var key = String.UnicodeScalarView()
        for scalar in label.unicodeScalars {
            if Tags.isAlphanumeric(scalar) {
                key.append(contentsOf: scalar.properties.lowercaseMapping.unicodeScalars)
            } else if let last = key.last, last != "-" {
                key.append("-")
            }
        }
        while key.last == "-" {
            key.removeLast()
        }
        return String(key)
    }

    /// Rust's `str ==`: the same bytes. Swift's `==` and `contains` use
    /// canonical equivalence, which would merge a precomposed letter with
    /// its decomposed spelling.
    static func sameBytes(_ left: String, _ right: String) -> Bool {
        left.utf8.elementsEqual(right.utf8)
    }

    /// `text` split on commas, by bytes: a comma followed by a combining
    /// mark is still a separator, as on the desk.
    static func commaParts(_ text: String) -> [String] {
        Array(text.utf8).split(separator: UInt8(ascii: ","), omittingEmptySubsequences: false).map { Bytes.string($0[...]) }
    }

    // MARK: check-in.md

    /// Reads `health/check-in.md`. A missing heading is an empty list; a
    /// missing or unreadable `Bedtime:` is 21:30.
    public static func parseCheckIn(_ text: String) -> CheckInDefinition {
        let file = TextFile(text)
        let content = file.contentMask()
        var bedtime: Bedtime?
        var energy: [ClockTime]?
        for (index, line) in file.lines.enumerated() where content[index] {
            if bedtime == nil, let value = fieldValue(line.text, key: "bedtime") {
                bedtime = parseBedtime(value)
            }
            if energy == nil, let value = fieldValue(line.text, key: "energy") {
                energy = parseEnergyTimes(value)
            }
            if bedtime != nil, energy != nil {
                break
            }
        }
        return CheckInDefinition(bedtime: bedtime ?? .at(Bedtime.defaultTime),
                                 symptoms: sectionItems(file, key: "symptoms"),
                                 exposures: sectionItems(file, key: "exposures"),
                                 energy: energy ?? [])
    }

    /// An `Energy:` value: comma-separated clock times, unreadable ones
    /// skipped, sorted, each once, the earliest four. `off` is none.
    static func parseEnergyTimes(_ value: String) -> [ClockTime] {
        if isASCIICaseInsensitiveEqual(value, "off") {
            return []
        }
        let times = commaParts(value).compactMap { Reminders.parseClock(Bytes.trimmed(Array($0.utf8)[...])) }
        return Array(Set(times).sorted().prefix(maxEnergyTimes))
    }

    static func parseBedtime(_ value: String) -> Bedtime {
        if isASCIICaseInsensitiveEqual(value, "off") {
            return .off
        }
        return Reminders.parseClock(Array(value.utf8)[...]).map(Bedtime.at) ?? .at(Bedtime.defaultTime)
    }

    /// The unindented bullets directly under the first heading whose key is
    /// `key`, each once by key, in file order.
    private static func sectionItems(_ file: TextFile, key: String) -> [CheckInItem] {
        guard let heading = file.headings().first(where: { SyncCore.headingKey($0.text) == key }) else { return [] }
        let section = file.section(of: heading)
        let content = file.contentMask()
        var items: [CheckInItem] = []
        for index in section.own where content[index] {
            guard let label = bulletText(file.lines[index].text) else { continue }
            let key = Health.key(label)
            if key.isEmpty || items.contains(where: { sameBytes($0.key, key) }) {
                continue
            }
            items.append(CheckInItem(label: label, key: key))
        }
        return items
    }

    /// The text of an unindented `-`, `*` or `+` bullet, without a checkbox
    /// or trailing comments, trimmed.
    static func bulletText(_ line: String) -> String? {
        guard let rest = stripBullet(Array(line.utf8)[...]) else { return nil }
        let item = Bytes.stripCheckbox(Bytes.trimStart(rest))
        let text = Bytes.trimmed(item.prefix(Reminders.trailingCommentsStart(item)))
        return text.isEmpty ? nil : Bytes.string(text)
    }

    private static func stripBullet(_ line: ArraySlice<UInt8>) -> ArraySlice<UInt8>? {
        for marker in ["- ", "* ", "+ "] where Bytes.hasPrefix(line, marker) {
            return line.dropFirst(2)
        }
        return nil
    }

    /// `Key: value` (optionally a list item), the key compared without case.
    private static func fieldValue(_ line: String, key: String) -> String? {
        let text = Bytes.stripListMarker(Bytes.trimStart(Array(line.utf8)[...]))
        guard let colon = text.firstIndex(of: UInt8(ascii: ":")) else { return nil }
        guard isASCIICaseInsensitiveEqual(Bytes.string(Bytes.trimmed(text[..<colon])), key) else { return nil }
        return Bytes.string(Bytes.trimmed(text[(colon + 1)...]))
    }

    /// Rust's `eq_ignore_ascii_case`: only ASCII letters fold.
    static func isASCIICaseInsensitiveEqual(_ left: String, _ right: String) -> Bool {
        func fold(_ byte: UInt8) -> UInt8 { (65...90).contains(byte) ? byte + 32 : byte }
        return left.utf8.count == right.utf8.count && zip(left.utf8, right.utf8).allSatisfy { fold($0) == fold($1) }
    }

    // MARK: medications.md

    /// Reads `health/medications.md`: one medication per level-2 heading,
    /// each once by key, in file order.
    public static func parseMedications(_ text: String) -> [Medication] {
        let file = TextFile(text)
        let content = file.contentMask()
        var medications: [Medication] = []
        for heading in file.headings() where heading.level == 2 {
            let key = Health.key(heading.text)
            if key.isEmpty || medications.contains(where: { sameBytes($0.key, key) }) {
                continue
            }
            var medication = Medication(name: Bytes.trimmed(heading.text), key: key)
            for index in file.section(of: heading).own where content[index] {
                guard let text = bulletText(file.lines[index].text) else { continue }
                let bytes = Array(text.utf8)[...]
                guard let colon = bytes.firstIndex(of: UInt8(ascii: ":")) else { continue }
                let name = Bytes.string(Bytes.trimmed(bytes[..<colon]))
                let value = Bytes.string(Bytes.trimmed(bytes[(colon + 1)...]))
                switch Tags.lowercased(name) {
                case "dose": medication.dose = value
                case "schedule": medication.schedule = Schedule(parsing: value)
                case "since": medication.since = Reminders.parseISODate(Array(value.utf8)[...])
                case "until": medication.until = Reminders.parseISODate(Array(value.utf8)[...])
                default: medication.other.append([name, value])
                }
            }
            medications.append(medication)
        }
        return medications
    }

    // MARK: The day and the bedtime

    /// The day a check-in made at `now` belongs to: the calendar day, or
    /// the one before it before 04:00.
    public static func checkInDay(_ now: LocalMinute) -> VaultDay {
        now.time.hour < dayRolloverHour ? now.day.adding(days: -1) : now.day
    }

    /// When the bedtime prompt for the check-in `day` is due: `time` on that
    /// day, or on the next calendar day when it is before 04:00.
    public static func bedtimeOn(_ day: VaultDay, time: ClockTime) -> LocalMinute {
        LocalMinute(day: time.hour < dayRolloverHour ? day.adding(days: 1) : day, time: time)
    }

    // MARK: The ## Health section

    /// The note's check-in heading: the first level-2 heading named `Health`
    /// that a V34 write naming `Health` can reach, with its ordinal among
    /// that write's matches.
    private static func checkInHeading(_ file: TextFile) -> (heading: HeadingLine, ordinal: Int)? {
        let matches = healthHeadingMatches(file.headings())
        guard let ordinal = matches.firstIndex(where: { $0.level == 2 }) else { return nil }
        return (matches[ordinal], ordinal)
    }

    /// The headings a write naming `Health` matches, as `TextFile.resolve`
    /// finds them: exact text first, else by heading key.
    private static func healthHeadingMatches(_ headings: [HeadingLine]) -> [HeadingLine] {
        let wanted = heading.lowercased()
        let exact = headings.filter { Tags.lowercased(Bytes.trimmed($0.text)) == wanted }
        if !exact.isEmpty {
            return exact
        }
        let key = SyncCore.headingKey(heading)
        return headings.filter { SyncCore.headingKey($0.text) == key }
    }

    /// The line a whole-note `append` lands after to sit where a new
    /// `## Health` heading would: the last line with words before the first
    /// level-1 heading that is not the note's first (`# Daily Closure`).
    private static func beforeAgentSection(_ file: TextFile) -> LineAnchor? {
        let headings = file.headings()
        guard let firstRow = headings.first?.index,
              let agent = headings.first(where: { $0.level == 1 && $0.index != firstRow })
        else { return nil }
        let content = file.contentMask()
        // When the last thing before the closure is a block the rules can't
        // anchor on (a fence, a comment), an anchor above it would pull the
        // person's block into the check-in's section: go to the end instead.
        guard let lastContent = (0..<agent.index).reversed().first(where: { !isBlank(file.lines[$0].text) }) else { return nil }
        let text = Bytes.trimEnd(Array(file.lines[lastContent].text.utf8)[...])
        let closesEarlier = Bytes.hasSuffix(text, "-->") && Bytes.firstRange(of: "<!--", in: text) == nil
        let onlyComment = Bytes.trimmed(text.prefix(Reminders.trailingCommentsStart(text))).isEmpty
        if !content[lastContent] || closesEarlier || onlyComment {
            return nil
        }
        let whole = file.wholeFile()
        let candidates = (whole.start..<whole.bodyEnd)
            .filter { content[$0] && $0 < agent.index && !SyncCore.lineIdentity(file.lines[$0].text).isEmpty }
        guard let last = candidates.last else { return nil }
        let hash = SyncCore.lineHash(file.lines[last].text)
        let ordinal = candidates.filter { SyncCore.lineHash(file.lines[$0].text) == hash }.count - 1
        return LineAnchor(lineHash: hash, ordinal: ordinal)
    }

    /// The note's `## Health` check-in, or `nil` when the note has no such
    /// heading. When sync kept two versions of the section, the one with the
    /// later `Answered:` wins, the later one in the file on a tie. Unknown
    /// lines are kept from every version.
    public static func parseSection(_ note: String) -> HealthEntry? {
        guard let versions = sectionVersions(note) else { return nil }
        var best: HealthEntry?
        var other: [String] = []
        for version in versions {
            var added = version.other.filter { line in isBlank(line) || !other.contains { sameBytes($0, line) } }
            trimBlankLines(&added)
            if !added.isEmpty {
                if !other.isEmpty {
                    other.append("")
                }
                other += added
            }
            if let current = best, !isAtLeast(version.answered, current.answered) {
                continue
            }
            best = version
        }
        best?.other = other
        return best
    }

    /// Rust's `Option` order: no answer is earlier than any answer.
    private static func isAtLeast(_ left: LocalMinute?, _ right: LocalMinute?) -> Bool {
        switch (left, right) {
        case (nil, nil): return true
        case (nil, _): return false
        case (_, nil): return true
        case let (left?, right?): return left >= right
        }
    }

    private static func trimBlankLines(_ lines: inout [String]) {
        while let last = lines.last, isBlank(last) {
            lines.removeLast()
        }
        let leading = lines.prefix { isBlank($0) }.count
        lines.removeFirst(leading)
    }

    /// Rust's `str::trim().is_empty()`: only Unicode White_Space.
    static func isBlank(_ text: String) -> Bool {
        text.unicodeScalars.allSatisfy(\.properties.isWhitespace)
    }

    /// Every version of the note's `## Health` section, in file order: one,
    /// or more when sync kept both sides of a conflict.
    public static func sectionVersions(_ note: String) -> [HealthEntry]? {
        let file = TextFile(note)
        guard let found = checkInHeading(file) else { return nil }
        let section = file.section(of: found.heading)
        let content = file.contentMask()
        var versions = [HealthEntry()]
        for index in section.body {
            let line = file.lines[index].text
            let isProtected = !content[index]
            if isBlank(line) {
                // Blank lines on both sides of a known line would meet once
                // it moves out of the block; one is kept.
                if let last = versions[versions.count - 1].other.last, !isBlank(last) || isProtected {
                    versions[versions.count - 1].other.append(line)
                }
                continue
            }
            var text = line
            var conflicted = false
            let trimmed = Bytes.trimEnd(Array(line.utf8)[...])
            if !isProtected, Bytes.hasSuffix(trimmed, conflictMarker) {
                text = Bytes.string(Bytes.trimEnd(trimmed.dropLast(conflictMarker.utf8.count)))
                conflicted = true
            }
            if conflicted, versions[versions.count - 1] != HealthEntry() {
                trimBlankLines(&versions[versions.count - 1].other)
                versions.append(HealthEntry())
            }
            // A repeated `- Check-in:` after `Answered:` begins a second
            // answer: a phone append that couldn't see this section lands
            // below it. Every built answer starts with that line; other
            // repeats are the person's.
            let known = Bytes.string(Bytes.trimEnd(Array(text.utf8)[...]))
            let current = versions[versions.count - 1]
            if !isProtected, current.answered != nil, current.checkIn != nil, startsAnAnswer(known) {
                trimBlankLines(&versions[versions.count - 1].other)
                versions.append(HealthEntry())
            }
            if isProtected || !readKnownLine(&versions[versions.count - 1], Bytes.string(Bytes.trimEnd(Array(text.utf8)[...]))) {
                versions[versions.count - 1].other.append(text)
            }
        }
        for index in versions.indices {
            trimBlankLines(&versions[index].other)
        }
        return versions
    }

    /// Whether `line` is a readable `- Check-in:` line.
    private static func startsAnAnswer(_ line: String) -> Bool {
        var entry = HealthEntry()
        return readKnownLine(&entry, line) && entry.checkIn != nil
    }

    /// Fills one known field of `entry` from `line`; `false` when the line
    /// is not a known field or the field is already set.
    private static func readKnownLine(_ entry: inout HealthEntry, _ line: String) -> Bool {
        guard let rest = stripBullet(Array(line.utf8)[...]), let colon = rest.firstIndex(of: UInt8(ascii: ":")) else { return false }
        let value = Bytes.string(Bytes.trimmed(rest[(colon + 1)...]))
        switch Tags.lowercased(Bytes.string(Bytes.trimmed(rest[..<colon]))) {
        case "check-in" where entry.checkIn == nil:
            entry.checkIn = isASCIICaseInsensitiveEqual(value, nothingUnusual) ? .nothingUnusual : .symptoms(readKeys(value))
        case "had" where entry.had == nil:
            entry.had = readKeys(value)
        case "took" where entry.took == nil:
            entry.took = readKeys(value)
        case "note" where entry.note == nil:
            entry.note = value
        case "answered" where entry.answered == nil:
            guard let answered = LocalMinute(value) else { return false }
            entry.answered = answered
        default:
            return false
        }
        return true
    }

    /// The comma-separated values folded to keys, each once, in order.
    private static func readKeys(_ value: String) -> [String] {
        if isASCIICaseInsensitiveEqual(value, nothing) {
            return []
        }
        var keys: [String] = []
        for part in commaParts(value) {
            let key = Health.key(part)
            if !key.isEmpty, !keys.contains(where: { sameBytes($0, key) }) {
                keys.append(key)
            }
        }
        return keys
    }

    /// The body of a `## Health` section for `entry`, starting with the
    /// blank line under the heading: the known lines in their fixed order,
    /// then, after one blank line, the unknown block as written.
    public static func sectionLines(_ entry: HealthEntry) -> [String] {
        var lines = [""]
        if let checkIn = entry.checkIn {
            switch checkIn {
            case .symptoms(let keys) where !keys.isEmpty: lines.append("- Check-in: " + keys.joined(separator: ", "))
            default: lines.append("- Check-in: " + nothingUnusual)
            }
        }
        for (name, keys) in [("Had", entry.had), ("Took", entry.took)] {
            if let keys {
                lines.append("- \(name): " + (keys.isEmpty ? nothing : keys.joined(separator: ", ")))
            }
        }
        if let note = entry.note {
            let words = note.unicodeScalars.split(whereSeparator: \.properties.isWhitespace).map { String($0) }
            if !words.isEmpty {
                lines.append("- Note: " + words.joined(separator: " "))
            }
        }
        if let answered = entry.answered {
            lines.append("- Answered: \(answered)")
        }
        var other = entry.other
        trimBlankLines(&other)
        if !other.isEmpty {
            if lines.count > 1 {
                lines.append("")
            }
            lines += other
        }
        return lines
    }

    /// The write that puts `lines` in the note as its `## Health` section: a
    /// `replace_section` against the current level-2 section when there is
    /// one; else an `append` that adds the heading, creating the note from
    /// its template when it is missing; else, when the note has a `Health`
    /// heading at another level, an `append` of the whole section, anchored
    /// before the Daily Closure. Refused when the placed section couldn't
    /// be read back.
    public static func sectionOperation(note: String?, lines: [String]) -> Result<HealthOperation, HealthPlacementError> {
        place(note: note, seed: nil, lines: lines).map(\.operation)
    }

    /// `note` (`nil` when missing, then built from `seed`) with its
    /// `## Health` section replaced by, or added as, `lines`.
    public static func placeSection(note: String?, seed: String?, lines: [String]) -> Result<String, HealthPlacementError> {
        place(note: note, seed: seed, lines: lines).map(\.text)
    }

    private static func place(note: String?, seed: String?, lines: [String]) -> Result<(operation: HealthOperation, text: String), HealthPlacementError> {
        let file = note.map(TextFile.init)
        let operation: HealthOperation
        if let note, let file, let found = checkInHeading(file) {
            let reference = HeadingRef(text: heading, level: 2, ordinal: found.ordinal)
            operation = .replaceSection(heading: reference, baseHash: SyncCore.sectionHash(content: note, heading: reference) ?? "", lines: lines)
        } else if let file, !healthHeadingMatches(file.headings()).isEmpty {
            operation = .append(heading: nil, lines: ["", "## \(heading)"] + lines, createFromTemplate: false, after: beforeAgentSection(file))
        } else {
            operation = .append(heading: HeadingRef(text: heading), lines: lines, createFromTemplate: true, after: nil)
        }
        let write = operation.document(clientID: "", path: "", madeAt: "", deviceID: "")
        let text = SyncCore.apply(existing: note, write: write, seed: seed).text
        let placed = TextFile(text)
        guard checkInHeading(placed) != nil else {
            return .failure(.unreachable((openFenceAtEnd(placed) ?? 0) + 1))
        }
        return .success((operation, text))
    }

    /// The line a code fence that is still open at the end of the note was
    /// opened on, counting from 0.
    static func openFenceAtEnd(_ file: TextFile) -> Int? {
        var fence: (marker: Character, length: Int, opener: Int)?
        var inFrontMatter = false
        let closesFrontMatter = file.lines.dropFirst().contains { $0.text == "---" || $0.text == "..." }
        for (index, line) in file.lines.enumerated() {
            if index == 0, line.text == "---", closesFrontMatter {
                inFrontMatter = true
                continue
            }
            if inFrontMatter {
                if line.text == "---" || line.text == "..." {
                    inFrontMatter = false
                }
                continue
            }
            if let open = fence {
                if TextFile.closesFence(line.text, marker: open.marker, length: open.length) {
                    fence = nil
                }
            } else if let opened = TextFile.opensFence(line.text) {
                fence = (opened.marker, opened.length, index)
            }
        }
        return fence?.opener
    }

    // MARK: health/log

    static let markerOpen = "<!--hk:"
    static let markerClose = "-->"

    /// Reads one log line, or `nil` when it isn't a record.
    public static func parseLogLine(_ line: String) -> HealthLogLine? {
        let trimmed = Bytes.trimmed(Array(line.utf8)[...])
        guard Bytes.hasPrefix(trimmed, "- ") else { return nil }
        let rest = trimmed.dropFirst(2)
        var body = rest
        var marker: String?
        if let open = Bytes.lastRange(of: markerOpen, in: rest), Bytes.hasSuffix(rest, markerClose) {
            let innerStart = open.upperBound
            let innerEnd = rest.endIndex - markerClose.utf8.count
            guard innerStart <= innerEnd else { return nil }
            let inner = rest[innerStart..<innerEnd]
            if inner.isEmpty || Bytes.firstRange(of: markerClose, in: inner) != nil {
                return nil
            }
            body = Bytes.trimEnd(rest[..<open.lowerBound])
            marker = Bytes.string(inner)
        }
        let tokens = Bytes.string(body).unicodeScalars.split(whereSeparator: \.properties.isWhitespace).map { String($0) }
        guard tokens.count >= 2, let date = Reminders.parseISODate(Array(tokens[0].utf8)[...]) else { return nil }
        let fields = Array(tokens.dropFirst(2))
        let record: HealthRecord
        switch tokens[1] {
        case "sleep":
            guard let sleep = parseSleep(fields) else { return nil }
            record = .sleep(sleep)
        case "workout":
            guard let workout = parseWorkout(fields) else { return nil }
            record = .workout(workout)
        case "vitals":
            guard let vitals = parseVitals(fields) else { return nil }
            record = .vitals(vitals)
        case "energy":
            guard let energy = parseEnergy(fields) else { return nil }
            record = .energy(energy)
        default:
            return nil
        }
        return HealthLogLine(date: date, record: record, marker: marker)
    }

    private static func clock(_ text: Substring) -> ClockTime? {
        Reminders.parseClock(Array(text.utf8)[...])
    }

    private static func parseSleep(_ tokens: [String]) -> Sleep? {
        guard let range = tokens.first else { return nil }
        let parts: [Substring]
        if let dash = range.range(of: "–") {
            parts = [range[..<dash.lowerBound], range[dash.upperBound...]]
        } else if let dash = range.firstIndex(of: "-") {
            parts = [range[..<dash], range[range.index(after: dash)...]]
        } else {
            return nil
        }
        guard let start = clock(parts[0]), let end = clock(parts[1]) else { return nil }
        let pairs = Array(tokens.dropFirst())
        guard pairs.count % 2 == 0 else { return nil }
        var sleep = Sleep(start: start, end: end, asleep: 0)
        var asleep: UInt32?
        for index in stride(from: 0, to: pairs.count, by: 2) {
            let value = pairs[index + 1]
            // An unknown name is skipped with its value, whatever its shape.
            switch pairs[index] {
            case "asleep": guard let minutes = parseDuration(value) else { return nil }; asleep = minutes
            case "deep": guard let minutes = parseDuration(value) else { return nil }; sleep.deep = minutes
            case "rem": guard let minutes = parseDuration(value) else { return nil }; sleep.rem = minutes
            case "core": guard let minutes = parseDuration(value) else { return nil }; sleep.core = minutes
            case "awake": guard let minutes = parseDuration(value) else { return nil }; sleep.awake = minutes
            default: continue
            }
        }
        guard let asleep else { return nil }
        sleep.asleep = asleep
        return sleep
    }

    private static func parseWorkout(_ tokens: [String]) -> Workout? {
        guard (3...4).contains(tokens.count) else { return nil }
        let activity = tokens[0]
        var energy: UInt32?
        if tokens.count == 4 {
            guard let value = parseNumber(tokens[3], unit: "kcal") else { return nil }
            energy = value
        }
        guard !activity.isEmpty, !activity.unicodeScalars.contains(where: \.properties.isUppercase),
              let start = clock(Substring(tokens[1])), let minutes = parseNumber(tokens[2], unit: "min")
        else { return nil }
        return Workout(activity: activity, start: start, minutes: minutes, energyKcal: energy)
    }

    private static func parseVitals(_ tokens: [String]) -> Vitals? {
        guard tokens.count % 2 == 0 else { return nil }
        var vitals = Vitals()
        for index in stride(from: 0, to: tokens.count, by: 2) {
            let value = tokens[index + 1]
            switch tokens[index] {
            case "rhr": guard let number = parseNumber(value, unit: "") else { return nil }; vitals.restingHeartRate = number
            case "hrv": guard let number = parseNumber(value, unit: "") else { return nil }; vitals.heartRateVariability = number
            case "steps": guard let number = parseNumber(value, unit: "") else { return nil }; vitals.steps = number
            case "active": guard let number = parseNumber(value, unit: "kcal") else { return nil }; vitals.activeKcal = number
            default: continue
            }
        }
        return vitals
    }

    /// `HH:MM L`, the level one digit from 1 to 5.
    private static func parseEnergy(_ tokens: [String]) -> Energy? {
        guard tokens.count == 2, let time = clock(Substring(tokens[0])) else { return nil }
        let level = Array(tokens[1].utf8)
        guard level.count == 1, Bytes.isDigit(level[0]) else { return nil }
        let value = Int(level[0] - UInt8(ascii: "0"))
        return energyLevels.contains(value) ? Energy(time: time, level: value) : nil
    }

    /// ASCII digits followed by `unit` (empty for a bare number): no sign,
    /// no decimals, and it fits in 32 bits.
    private static func parseNumber(_ token: String, unit: String) -> UInt32? {
        let bytes = Array(token.utf8)[...]
        guard Bytes.hasSuffix(bytes, unit) else { return nil }
        let digits = bytes.dropLast(unit.utf8.count)
        guard !digits.isEmpty, digits.allSatisfy(Bytes.isDigit) else { return nil }
        return UInt32(Bytes.string(digits))
    }

    /// `6h52` → 412 minutes; minutes are always two digits.
    private static func parseDuration(_ token: String) -> UInt32? {
        let bytes = Array(token.utf8)[...]
        guard let h = bytes.firstIndex(of: UInt8(ascii: "h")) else { return nil }
        let hours = bytes[..<h]
        let minutes = bytes[(h + 1)...]
        guard !hours.isEmpty, minutes.count == 2, hours.allSatisfy(Bytes.isDigit), minutes.allSatisfy(Bytes.isDigit),
              let minuteValue = UInt32(Bytes.string(minutes)), minuteValue < 60,
              let hourValue = UInt32(Bytes.string(hours))
        else { return nil }
        let (product, overflow) = hourValue.multipliedReportingOverflow(by: 60)
        guard !overflow else { return nil }
        let (total, overflowAgain) = product.addingReportingOverflow(minuteValue)
        return overflowAgain ? nil : total
    }

    /// `412` → `6h52`.
    public static func formatDuration(_ minutes: UInt32) -> String {
        String(format: "%dh%02d", Int(minutes / 60), Int(minutes % 60))
    }

    /// The line for a record, with its `- ` list marker. Absent values are
    /// left out.
    public static func formatLogLine(_ line: HealthLogLine) -> String {
        var text = "- \(line.date.iso)"
        switch line.record {
        case .sleep(let sleep):
            text += " sleep \(sleep.start)–\(sleep.end) asleep \(formatDuration(sleep.asleep))"
            for (name, value) in [("deep", sleep.deep), ("rem", sleep.rem), ("core", sleep.core), ("awake", sleep.awake)] {
                if let value {
                    text += " \(name) \(formatDuration(value))"
                }
            }
        case .workout(let workout):
            text += " workout \(workout.activity) \(workout.start) \(workout.minutes)min"
            if let energy = workout.energyKcal {
                text += " \(energy)kcal"
            }
        case .vitals(let vitals):
            text += " vitals"
            for (name, value) in [("rhr", vitals.restingHeartRate), ("hrv", vitals.heartRateVariability), ("steps", vitals.steps)] {
                if let value {
                    text += " \(name) \(value)"
                }
            }
            if let active = vitals.activeKcal {
                text += " active \(active)kcal"
            }
        case .energy(let energy):
            text += " energy \(energy.time) \(energy.level)"
        }
        if let marker = line.marker {
            text += " \(markerOpen)\(marker)\(markerClose)"
        }
        return text
    }

    /// `# Health log 2026-12`.
    public static func logTitle(_ month: VaultDay) -> String {
        String(format: "# Health log %04d-%02d", month.year, month.month)
    }

    /// The seed a health log write creates its file from: the title line of
    /// `health/log/YYYY-MM.md`, or `nil` for any other path.
    public static func logSeed(_ path: String) -> String? {
        let prefix = logDir + "/"
        guard path.hasPrefix(prefix), path.hasSuffix(".md") else { return nil }
        let month = String(path.dropFirst(prefix.count).dropLast(3))
        guard month.utf8.count == 7, let day = Reminders.parseISODate(Array((month + "-01").utf8)[...]) else { return nil }
        return logTitle(day) + "\n"
    }

    /// The vault-relative log file for the month of `day`.
    public static func logPath(_ day: VaultDay) -> String {
        String(format: "%@/%04d-%02d.md", logDir, day.year, day.month)
    }

    // MARK: Energy (V63 §5.2, §5.3)

    /// The log line for an energy reading answered at `at`: its calendar day
    /// and minute, with no marker.
    public static func energyLogLine(at: LocalMinute, level: Int) -> String {
        formatLogLine(HealthLogLine(date: at.day, record: .energy(Energy(time: at.time, level: level)), marker: nil))
    }

    /// When each energy reading in a log was answered, in file order.
    public static func energyReadings(_ log: String) -> [LocalMinute] {
        TextFile(log).lines.compactMap { line in
            guard let parsed = parseLogLine(line.text), case .energy(let energy) = parsed.record else { return nil }
            return LocalMinute(day: parsed.date, time: energy.time)
        }
    }

    /// The energy slot that is open and unanswered at `now`, named by the
    /// day and time it was asked for. A slot at `T` is open from `T` until
    /// the earlier of `T + 2h` and the next slot; it is answered by a reading
    /// from `T - 30min` up to its close. Slots carry over midnight, so a
    /// 23:00 slot is still open at 00:30.
    public static func openEnergySlot(times: [ClockTime], readings: [LocalMinute], now: LocalMinute) -> LocalMinute? {
        let sorted = Set(times).sorted()
        let starts = [-1, 0, 1].flatMap { offset in
            sorted.map { LocalMinute(day: now.day.adding(days: offset), time: $0) }
        }
        for (index, start) in starts.enumerated() {
            var close = start.adding(minutes: energySlotMinutes)
            if index + 1 < starts.count {
                close = min(close, starts[index + 1])
            }
            let opensFrom = start.adding(minutes: -energyEarlyMinutes)
            let open = start <= now && now < close
            let answered = readings.contains { opensFrom <= $0 && $0 < close }
            if open && !answered {
                return start
            }
        }
        return nil
    }
}
