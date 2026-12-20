import Foundation

/// The bedtime notification (V59 §11.1): one repeating local notification
/// at the vault's `Bedtime`. Pure, like `ReminderSchedule`; only the
/// `UNUserNotificationCenter` calls live in the app.
public struct HealthAlert: Hashable, Sendable {
    public var time: ClockTime
    public var title: String
    public var body: String
}

public enum HealthSchedule {
    public static let identifier = "health:check-in"
    public static let category = "thock.health"
    static let title = "How was today?"
    static let body = "Nothing unusual, or tell Thock what was."

    /// The notification to keep scheduled: `nil` when the Routine is not in
    /// the phone's copy of the vault or its bedtime is off.
    public static func alert(definition: CheckInDefinition?) -> HealthAlert? {
        guard let definition, case .at(let time) = definition.bedtime else { return nil }
        return HealthAlert(time: time, title: title, body: body)
    }

    /// What to change given the health request iOS holds, if any: whether to
    /// take it back, and what to add.
    public static func changes(pending: ReminderSchedule.Pending?, wanted: HealthAlert?) -> (remove: Bool, add: HealthAlert?) {
        if let pending, let wanted, pending.time == wanted.time, pending.title == wanted.title, pending.body == wanted.body {
            return (false, nil)
        }
        return (pending != nil, wanted)
    }
}

/// The notification's two answers (V59 §11.1).
public enum HealthAnswer: String, CaseIterable, Sendable {
    /// Writes the section without opening the app.
    case nothingUnusual = "thock.health.nothing-unusual"
    /// Opens the check-in sheet.
    case something = "thock.health.something"
}

/// One energy notification (V63 §10): repeating every day at `time`.
public struct EnergyAlert: Hashable, Sendable {
    /// `health:energy:HH:MM`.
    public var identifier: String
    public var time: ClockTime
    public var title: String
    public var body: String
}

/// The energy prompt's notifications (V63 §10), one per `Energy:` time,
/// under the bedtime notification's rules.
public enum EnergySchedule {
    public static let identifierPrefix = "health:energy:"
    public static let category = "thock.energy"
    static let title = "How's your energy?"
    static let body = "1 is drained, 5 is full"

    public static func identifier(_ time: ClockTime) -> String {
        identifierPrefix + time.description
    }

    /// The time an identifier was scheduled for, when it is one of ours.
    public static func time(in identifier: String) -> ClockTime? {
        guard identifier.hasPrefix(identifierPrefix) else { return nil }
        let rest = String(identifier.dropFirst(identifierPrefix.count))
        // Only the zero-padded form we write, so one time has one identifier.
        guard let time = ClockTime(rest), time.description == rest else { return nil }
        return time
    }

    /// The notifications to keep scheduled: none without the Routine in the
    /// phone's copy or without an `Energy:` line.
    public static func alerts(definition: CheckInDefinition?) -> [EnergyAlert] {
        (definition?.energy ?? []).map { EnergyAlert(identifier: identifier($0), time: $0, title: title, body: body) }
    }

    /// What to take back and what to add, given what iOS holds. Only energy
    /// requests are looked at; one still wanted with the same words and
    /// minute is left alone.
    public static func changes(pending: [ReminderSchedule.Pending], wanted: [EnergyAlert]) -> (remove: [String], add: [EnergyAlert]) {
        var kept: Set<String> = []
        var remove: [String] = []
        for request in pending where request.identifier.hasPrefix(identifierPrefix) {
            if let alert = wanted.first(where: { $0.identifier == request.identifier }), alert.title == request.title, alert.body == request.body,
               alert.time == request.time, !kept.contains(request.identifier) {
                kept.insert(request.identifier)
            } else {
                remove.append(request.identifier)
            }
        }
        return (remove, wanted.filter { !kept.contains($0.identifier) })
    }

    /// The slot a notification scheduled at `time` that rang at `ringAt`
    /// asked for: `time` on the day it rang, or the day before when the ring
    /// came in after midnight for a slot that began before it.
    public static func slot(time: ClockTime, ringAt: LocalMinute) -> LocalMinute {
        LocalMinute(day: time <= ringAt.time ? ringAt.day : ringAt.day.adding(days: -1), time: time)
    }
}

/// The energy notification's five answers (V63 §10), one per level.
public enum EnergyAnswer {
    static let prefix = "thock.energy."

    public static func identifier(level: Int) -> String {
        prefix + String(level)
    }

    /// The level an action identifier answers with, when it is one of ours.
    public static func level(in action: String) -> Int? {
        guard action.hasPrefix(prefix), let level = Int(action.dropFirst(prefix.count)), Health.energyLevels.contains(level) else { return nil }
        return level
    }
}

extension ReminderSchedule {
    /// iOS's 64, less the one the bedtime check-in holds while scheduled
    /// and one per scheduled energy time.
    public static func limit(withHealth: Bool, energyTimes: Int = 0) -> Int {
        limit - (withHealth ? 1 : 0) - energyTimes
    }
}

/// The two steps of the check-in sheet (V59 §8.1, §11.2), with the day's
/// earlier answer filled in. Value logic only, so it is tested here.
public struct HealthCheckInForm: Equatable, Sendable {
    public enum Step: Equatable, Sendable {
        case symptoms
        case hadAndTook
    }

    public var day: VaultDay
    public var step: Step = .symptoms
    public var symptoms: [CheckInItem]
    public var exposures: [CheckInItem]
    /// The medications active on the day, offered as `<name> taken`.
    public var medications: [Medication]
    public var tickedSymptoms: Set<String>
    public var tickedExposures: Set<String>
    public var tickedMedications: Set<String>
    /// Keys an earlier answer holds that the lists no longer offer (a label
    /// renamed since): kept on save, after the ticked ones.
    public var keptSymptoms: [String]
    public var keptExposures: [String]
    public var keptMedications: [String]
    public var note: String

    public init(day: VaultDay, definition: CheckInDefinition, medications: [Medication], previous: HealthEntry?) {
        self.day = day
        symptoms = definition.symptoms
        exposures = definition.exposures
        self.medications = medications.filter { $0.isActive(on: day) }
        let symptomsBefore: [String]
        if case .symptoms(let keys)? = previous?.checkIn {
            symptomsBefore = keys
        } else {
            symptomsBefore = []
        }
        (tickedSymptoms, keptSymptoms) = Self.split(symptomsBefore, offered: symptoms.map(\.key))
        (tickedExposures, keptExposures) = Self.split(previous?.had ?? [], offered: exposures.map(\.key))
        (tickedMedications, keptMedications) = Self.split(previous?.took ?? [], offered: self.medications.map(\.key))
        note = previous?.note ?? ""
    }

    static func split(_ values: [String], offered: [String]) -> (Set<String>, [String]) {
        var ticked = Set<String>()
        var kept: [String] = []
        for value in values {
            if offered.contains(value) {
                ticked.insert(value)
            } else if !kept.contains(value) {
                kept.append(value)
            }
        }
        return (ticked, kept)
    }

    /// The first answer is No: nothing ticked, on to what was had and taken.
    public mutating func answerNothingUnusual() {
        tickedSymptoms.removeAll()
        keptSymptoms.removeAll()
        step = .hadAndTook
    }

    public mutating func toggleSymptom(_ key: String) {
        Self.toggle(key, in: &tickedSymptoms)
    }

    public mutating func toggleExposure(_ key: String) {
        Self.toggle(key, in: &tickedExposures)
    }

    public mutating func toggleMedication(_ key: String) {
        Self.toggle(key, in: &tickedMedications)
    }

    private static func toggle(_ key: String, in set: inout Set<String>) {
        if set.contains(key) {
            set.remove(key)
        } else {
            set.insert(key)
        }
    }

    /// The section this form writes, answered at `answered`. The unknown
    /// lines are taken from the note at save time (`PhoneWrites`).
    public func entry(answered: LocalMinute) -> HealthEntry {
        func ordered(_ keys: [String], _ ticked: Set<String>, _ kept: [String]) -> [String] {
            keys.filter(ticked.contains) + kept
        }
        let symptoms = ordered(self.symptoms.map(\.key), tickedSymptoms, keptSymptoms)
        let had = ordered(exposures.map(\.key), tickedExposures, keptExposures)
        let took = ordered(medications.map(\.key), tickedMedications, keptMedications)
        let offeredMedication = !medications.isEmpty || !keptMedications.isEmpty
        let note = Bytes.trimmed(self.note)
        return HealthEntry(checkIn: symptoms.isEmpty ? .nothingUnusual : .symptoms(symptoms), had: had,
                           took: offeredMedication ? took : nil, note: note.isEmpty ? nil : note, answered: answered)
    }
}

/// A write that needs the Health Routine on this phone.
public struct HealthRoutineMissing: Error, CustomStringConvertible {
    public init() {}

    public var description: String { "The Health Routine isn't on this phone. Turn it on at your desk." }
}

/// Which check-in the Today canvas offers (V59 §11.2).
public struct HealthCheckInOffer: Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        /// Bedtime has come and the day has no check-in.
        case tonight
        /// Yesterday went unanswered: offered once, through the next day.
        case missed
    }

    public var day: VaultDay
    public var kind: Kind
}

extension VaultSession {
    static let healthSinceKey = "health.since"
    static let healthStepTwoKey = "health.step2"
    static func healthMissedKey(_ day: VaultDay) -> String { "health.missed.\(day.iso)" }

    /// Whether the Health Routine is enabled: the registry in
    /// `.thock/config.toml`, as the desk's `health_enabled` reads it.
    public var hasHealthRoutine: Bool {
        config.isRoutineEnabled(Health.routineID)
    }

    /// `health/check-in.md` read, or `nil` without the Routine. A missing
    /// file is the default questions with empty lists.
    public var checkInDefinition: CheckInDefinition? {
        guard hasHealthRoutine else { return nil }
        return Health.parseCheckIn(store.content(Health.checkInPath) ?? "")
    }

    public var medications: [Medication] {
        Health.parseMedications(store.content(Health.medicationsPath) ?? "")
    }

    public func checkInDay(now: Date = Date()) -> VaultDay {
        Health.checkInDay(LocalMinute(now, calendar: calendar))
    }

    /// The day's check-in as its note holds it, `nil` when there is none.
    public func healthEntry(_ day: VaultDay) -> HealthEntry? {
        noteText(day).flatMap(Health.parseSection)
    }

    public func hasCheckIn(_ day: VaultDay) -> Bool {
        healthEntry(day)?.checkIn != nil
    }

    /// The bedtime notification to keep scheduled.
    public func healthAlert() -> HealthAlert? {
        HealthSchedule.alert(definition: checkInDefinition)
    }

    // MARK: Energy (V63 §10)

    /// The energy notifications to keep scheduled.
    public func energyAlerts() -> [EnergyAlert] {
        EnergySchedule.alerts(definition: checkInDefinition)
    }

    /// The readings the phone's copy holds around `now`: this month's log
    /// and last month's, since a slot or its early half hour can straddle
    /// the turn of a month.
    func energyReadings(around now: LocalMinute) -> [LocalMinute] {
        var paths = [Health.logPath(now.day.adding(days: -1)), Health.logPath(now.day)]
        if paths[0] == paths[1] {
            paths.removeFirst()
        }
        return paths.flatMap { Health.energyReadings(store.content($0) ?? "") }
    }

    /// The slot open and unanswered at `now` in the phone's copy, by its
    /// start; `nil` without the Routine or an `Energy:` line.
    public func openEnergySlot(now: Date = Date()) -> LocalMinute? {
        guard let times = checkInDefinition?.energy, !times.isEmpty else { return nil }
        let minute = LocalMinute(now, calendar: calendar)
        return Health.openEnergySlot(times: times, readings: energyReadings(around: minute), now: minute)
    }

    /// Logs a reading of `level` (1–5) stamped with `now`, the minute it was
    /// answered (V63 §5.2): one `append` to the month's log, creating it
    /// from its title. Refused without the Routine.
    public func logEnergy(level: Int, now: Date = Date()) throws {
        guard hasHealthRoutine else { throw HealthRoutineMissing() }
        let minute = LocalMinute(now, calendar: calendar)
        let line = HealthLogLine(date: minute.day, record: .energy(Energy(time: minute.time, level: level)), marker: nil)
        try record(writes(now: now).healthLog([line]))
    }

    /// Whether a delivered energy notification is done with: the slot it
    /// rang for is no longer the open, unanswered one (answered anywhere,
    /// closed, or its time gone from `Energy:`).
    public func isEnergyNotificationDone(identifier: String, ringAt: Date, now: Date = Date()) -> Bool {
        guard let time = EnergySchedule.time(in: identifier) else { return true }
        let slot = EnergySchedule.slot(time: time, ringAt: LocalMinute(ringAt, calendar: calendar))
        return openEnergySlot(now: now) != slot
    }

    /// The sheet for `day`, filled in from its earlier answer.
    public func checkInForm(day: VaultDay) -> HealthCheckInForm? {
        guard let definition = checkInDefinition else { return nil }
        return HealthCheckInForm(day: day, definition: definition, medications: medications, previous: healthEntry(day))
    }

    /// Notes the first day the Routine was seen on this phone, so a missed
    /// day from before it is never offered.
    public func noteHealthRoutineSeen(now: Date = Date()) {
        guard hasHealthRoutine, store.meta(Self.healthSinceKey) == nil else { return }
        store.setMeta(Self.healthSinceKey, checkInDay(now: now).iso)
    }

    /// The row the Today canvas shows: tonight's check-in from bedtime until
    /// it is answered, else yesterday's once, if it went unanswered.
    public func checkInOffer(now: Date = Date()) -> HealthCheckInOffer? {
        guard let definition = checkInDefinition, case .at(let bedtime) = definition.bedtime else { return nil }
        let day = checkInDay(now: now)
        if LocalMinute(now, calendar: calendar) >= Health.bedtimeOn(day, time: bedtime), !hasCheckIn(day) {
            return HealthCheckInOffer(day: day, kind: .tonight)
        }
        let yesterday = day.adding(days: -1)
        guard let since = store.meta(Self.healthSinceKey).flatMap(VaultDay.init(iso:)), yesterday >= since,
              store.meta(Self.healthMissedKey(yesterday)) == nil, !hasCheckIn(yesterday)
        else { return nil }
        return HealthCheckInOffer(day: yesterday, kind: .missed)
    }

    /// The missed day was opened or put away: never offered again.
    public func dismissMissedCheckIn(_ day: VaultDay) {
        store.setMeta(Self.healthMissedKey(day), "offered")
    }

    /// Writes the day's section. A note whose section can't be placed
    /// (a code block that never closes) is refused with that reason.
    public func saveCheckIn(_ entry: HealthEntry, day: VaultDay, now: Date = Date()) throws {
        switch writes(now: now).healthCheckIn(entry, day: day, note: noteText(day)) {
        case .success(let write): try record([write])
        case .failure(let error): throw error
        }
    }

    /// *Nothing unusual* from the notification: the section with no `Had:`
    /// and no `Took:`, for the check-in day the notification rang for
    /// (`ringAt`), however much later it is answered. A day that already
    /// has a check-in keeps it: a button on the lock screen never replaces
    /// what the person wrote. Opening the app afterwards offers what was had
    /// and taken, once. Returns the day written, or `nil` when it kept the
    /// answer that was there.
    @discardableResult
    public func answerNothingUnusual(ringAt: Date, now: Date = Date()) throws -> VaultDay? {
        let day = checkInDay(now: ringAt)
        guard !hasCheckIn(day) else { return nil }
        try saveCheckIn(HealthEntry(checkIn: .nothingUnusual, answered: LocalMinute(now, calendar: calendar)), day: day, now: now)
        store.setMeta(Self.healthStepTwoKey, day.iso)
        return day
    }

    /// Whether a delivered check-in notification that rang at `ringAt` is
    /// done with: its day has a check-in, or that day has passed (the desk
    /// puts its prompt away then too, §8.4).
    public func isCheckInNotificationDone(ringAt: Date, now: Date = Date()) -> Bool {
        let day = checkInDay(now: ringAt)
        return hasCheckIn(day) || day < checkInDay(now: now)
    }

    /// The day whose step 2 is still to offer after a *Nothing unusual*
    /// answer, taken once. `nil` when that answer has since been replaced.
    public func takeStepTwoOffer() -> VaultDay? {
        guard let day = store.meta(Self.healthStepTwoKey).flatMap(VaultDay.init(iso:)) else { return nil }
        store.setMeta(Self.healthStepTwoKey, nil)
        guard let entry = healthEntry(day), entry.checkIn == .nothingUnusual, entry.had == nil else { return nil }
        return day
    }
}
