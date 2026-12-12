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

extension ReminderSchedule {
    /// iOS's 64, less the one the bedtime check-in holds while scheduled.
    public static func limit(withHealth: Bool) -> Int {
        withHealth ? limit - 1 : limit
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
