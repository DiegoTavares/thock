import Foundation

/// One HealthKit sleep analysis sample, from any source.
public struct SleepSample: Equatable, Sendable {
    public enum Stage: Equatable, Sendable {
        case inBed
        /// Asleep with no stage (older watches, third-party apps).
        case asleep
        case core
        case deep
        case rem
        case awake
    }

    public var start: Date
    public var end: Date
    public var stage: Stage

    public init(start: Date, end: Date, stage: Stage) {
        self.start = start
        self.end = end
        self.stage = stage
    }
}

public struct WorkoutSample: Equatable, Sendable {
    /// HealthKit's sample UUID: the line's marker.
    public var id: String
    /// The activity as a name (`Cycling`, `Traditional Strength Training`);
    /// written lowercased and hyphenated.
    public var activity: String
    public var start: Date
    public var end: Date
    /// The time spent working out, pauses left out, when HealthKit has it;
    /// otherwise end minus start.
    public var duration: TimeInterval?
    public var energyKcal: Double?

    public init(id: String, activity: String, start: Date, end: Date, duration: TimeInterval? = nil, energyKcal: Double? = nil) {
        self.id = id
        self.activity = activity
        self.start = start
        self.end = end
        self.duration = duration
        self.energyKcal = energyKcal
    }
}

/// A day's figures as HealthKit sums or averages them; any may be missing.
public struct DayFigures: Equatable, Sendable {
    public var restingHeartRate: Double?
    /// SDNN, in milliseconds.
    public var heartRateVariability: Double?
    public var steps: Double?
    public var activeKcal: Double?

    public init(restingHeartRate: Double? = nil, heartRateVariability: Double? = nil, steps: Double? = nil, activeKcal: Double? = nil) {
        self.restingHeartRate = restingHeartRate
        self.heartRateVariability = heartRateVariability
        self.steps = steps
        self.activeKcal = activeKcal
    }
}

/// The HealthKit reads the import needs (V59 §11.3), behind a protocol so
/// the import is tested with a fake store. Read only. A store that was
/// denied answers with nothing, as HealthKit does.
public protocol HealthSource: Sendable {
    /// False on an iPad or wherever Health is not on the device.
    var isAvailable: Bool { get }
    /// Shows iOS's Health sheet once; afterwards iOS answers from Settings.
    func requestAuthorization() async throws
    func sleep(from: Date, to: Date) async throws -> [SleepSample]
    func workouts(from: Date, to: Date) async throws -> [WorkoutSample]
    /// The samples HealthKit received after `anchor` (all of them when it is
    /// `nil`) that start on or after `since`, whatever day they are about,
    /// and the anchor to ask from next time. This is how a device that hands
    /// Health its data days late still comes in.
    func sleepAdded(after anchor: Data?, since: Date) async throws -> (samples: [SleepSample], anchor: Data?)
    func workoutsAdded(after anchor: Data?, since: Date) async throws -> (samples: [WorkoutSample], anchor: Data?)
    /// The figures of each day in `days`, in `calendar`'s time zone.
    func figures(days: [VaultDay], calendar: Calendar) async throws -> [VaultDay: DayFigures]
}

/// What the import turns HealthKit's samples into. Pure.
public enum HealthRecords {
    /// The first run reads this many days back.
    public static let firstRunDays = 30
    /// Samples closer together than this are one night.
    static let sessionGap: TimeInterval = 60 * 60
    /// A night is written once it ended this long ago, so a watch still
    /// handing over its samples doesn't leave a short night behind (its
    /// marker is never written twice).
    static let settleTime: TimeInterval = 30 * 60
    /// A day's vitals are read this long after it ended, so the watch's last
    /// hours are in. A day that still grows after that gets a new line.
    static let vitalsSettleTime: TimeInterval = 2 * 60 * 60

    /// Where the import reads from: a day before the cursor's day, so a
    /// sample HealthKit received late still comes in (the markers keep it
    /// from being written twice), or `firstRunDays` back on the first run.
    public static func windowStart(cursor: Date?, now: Date, calendar: Calendar) -> Date {
        let anchor = cursor ?? calendar.date(byAdding: .day, value: -firstRunDays, to: now) ?? now
        let start = calendar.startOfDay(for: anchor)
        return cursor == nil ? start : calendar.date(byAdding: .day, value: -1, to: start) ?? start
    }

    /// One `sleep` line per night that ended in the window: the samples of
    /// every source merged into sessions, and for each wake day the session
    /// with the most sleep. Dated by the wake day.
    public static func nights(_ samples: [SleepSample], windowStart: Date, now: Date, calendar: Calendar) -> [HealthLogLine] {
        let sorted = samples.filter { $0.end > $0.start }.sorted { $0.start < $1.start }
        var sessions: [[SleepSample]] = []
        var sessionEnd = Date.distantPast
        for sample in sorted {
            if var current = sessions.last, sample.start.timeIntervalSince(sessionEnd) <= sessionGap {
                current.append(sample)
                sessions[sessions.count - 1] = current
                sessionEnd = max(sessionEnd, sample.end)
            } else {
                sessions.append([sample])
                sessionEnd = sample.end
            }
        }
        var best: [VaultDay: (asleep: TimeInterval, line: HealthLogLine)] = [:]
        for session in sessions {
            guard let start = session.map(\.start).min(), let end = session.map(\.end).max(),
                  end >= windowStart, now.timeIntervalSince(end) >= settleTime
            else { continue }
            let asleepStages: Set<SleepSample.Stage> = [.asleep, .core, .deep, .rem]
            var asleep = covered(session.filter { asleepStages.contains($0.stage) })
            if asleep == 0 {
                // Only time in bed: the night is what wasn't spent awake.
                asleep = max(0, covered(session.filter { $0.stage == .inBed }) - covered(session.filter { $0.stage == .awake }))
            }
            guard asleep > 0 else { continue }
            func stage(_ stage: SleepSample.Stage) -> UInt32? {
                let parts = session.filter { $0.stage == stage }
                return parts.isEmpty ? nil : minutes(covered(parts))
            }
            let wake = VaultDay(end, calendar: calendar)
            let line = HealthLogLine(date: wake, record: .sleep(Sleep(
                start: clock(start, calendar), end: clock(end, calendar), asleep: minutes(asleep),
                deep: stage(.deep), rem: stage(.rem), core: stage(.core), awake: stage(.awake)
            )), marker: "sleep:\(wake.iso)")
            if let current = best[wake], current.asleep >= asleep { continue }
            best[wake] = (asleep, line)
        }
        return best.values.map(\.line).sorted { $0.date < $1.date }
    }

    /// One `workout` line per workout that started in the window and ended.
    public static func workouts(_ samples: [WorkoutSample], windowStart: Date, now: Date, calendar: Calendar) -> [HealthLogLine] {
        samples.filter { $0.start >= windowStart && $0.end <= now }
            .sorted { $0.start < $1.start }
            .compactMap { sample in
                let activity = Health.key(sample.activity)
                guard !activity.isEmpty else { return nil }
                return HealthLogLine(date: VaultDay(sample.start, calendar: calendar), record: .workout(Workout(
                    activity: activity, start: clock(sample.start, calendar),
                    minutes: minutes(sample.duration ?? sample.end.timeIntervalSince(sample.start)), energyKcal: sample.energyKcal.flatMap(rounded)
                )), marker: sample.id)
            }
    }

    /// The completed days of the window, oldest first: never today, and
    /// never a day that ended less than `vitalsSettleTime` ago.
    public static func completedDays(windowStart: Date, now: Date, calendar: Calendar) -> [VaultDay] {
        let today = VaultDay(now.addingTimeInterval(-vitalsSettleTime), calendar: calendar)
        var day = VaultDay(windowStart, calendar: calendar)
        var days: [VaultDay] = []
        while day < today {
            days.append(day)
            day = day.adding(days: 1)
        }
        return days
    }

    /// One `vitals` line per completed day with any figure.
    public static func vitals(_ figures: [VaultDay: DayFigures], days: [VaultDay]) -> [HealthLogLine] {
        days.compactMap { day in
            guard let figures = figures[day] else { return nil }
            let vitals = Vitals(restingHeartRate: figures.restingHeartRate.flatMap(rounded), heartRateVariability: figures.heartRateVariability.flatMap(rounded),
                                steps: figures.steps.flatMap(rounded), activeKcal: figures.activeKcal.flatMap(rounded))
            guard !vitals.isEmpty else { return nil }
            return HealthLogLine(date: day, record: .vitals(vitals), marker: "vitals:\(day.iso)")
        }
    }

    /// The seconds the intervals cover, overlaps counted once (sources
    /// often record the same night twice).
    static func covered(_ samples: [SleepSample]) -> TimeInterval {
        var total: TimeInterval = 0
        var runStart: Date?
        var runEnd = Date.distantPast
        for sample in samples.sorted(by: { $0.start < $1.start }) {
            if let start = runStart, sample.start <= runEnd {
                runEnd = max(runEnd, sample.end)
                runStart = start
            } else {
                if let start = runStart {
                    total += runEnd.timeIntervalSince(start)
                }
                runStart = sample.start
                runEnd = sample.end
            }
        }
        if let start = runStart {
            total += runEnd.timeIntervalSince(start)
        }
        return total
    }

    static func minutes(_ seconds: TimeInterval) -> UInt32 {
        rounded(seconds / 60) ?? 0
    }

    static func rounded(_ value: Double) -> UInt32? {
        guard value.isFinite, value >= 0, value.rounded() <= Double(UInt32.max) else { return nil }
        return UInt32(value.rounded())
    }

    static func clock(_ date: Date, _ calendar: Calendar) -> ClockTime {
        let parts = calendar.dateComponents([.hour, .minute], from: date)
        return ClockTime(clampingHour: parts.hour ?? 0, minute: parts.minute ?? 0)
    }
}

extension VaultSession {
    static let healthCursorKey = "health.cursor"
    static let healthMarkersKey = "health.markers"
    static let healthAskedKey = "health.asked"
    static let healthSleepAnchorKey = "health.anchor.sleep"
    static let healthWorkoutAnchorKey = "health.anchor.workouts"
    /// Markers are remembered this long past the window they could reappear
    /// in, then forgotten.
    static let markerMemoryDays = 60

    /// Whether the person has been through iOS's Health sheet from Thock.
    /// HealthKit never says whether reading was allowed, so this is all
    /// the phone knows; a denied read just finds nothing.
    public var hasAskedForHealth: Bool {
        store.meta(Self.healthAskedKey) != nil
    }

    public func noteHealthAsked() {
        store.setMeta(Self.healthAskedKey, "1")
    }

    /// What was last queued for a marker: the day its record belongs to,
    /// and a hash of the line, so a record that changed (a night that went
    /// on, a day whose steps grew) is written again as a new line (§6.4)
    /// and one that didn't is not.
    struct WrittenRecord: Codable, Equatable {
        var day: String
        var line: String
    }

    func healthMarkers() -> [String: WrittenRecord] {
        guard let text = store.meta(Self.healthMarkersKey), let data = text.data(using: .utf8),
              let markers = try? JSONDecoder().decode([String: WrittenRecord].self, from: data)
        else { return [:] }
        return markers
    }

    public var healthCursor: Date? {
        store.meta(Self.healthCursorKey).flatMap(Double.init).map(Date.init(timeIntervalSince1970:))
    }

    private func anchor(_ key: String) -> Data? {
        store.meta(key).flatMap { Data(base64Encoded: $0) }
    }

    /// Reads Apple Health and queues one log line per record that is new or
    /// changed since it was last written (V59 §11.3, §6.4). Sleep and
    /// workouts come from what HealthKit received since the last run,
    /// whatever day they are about, plus the days since the cursor; vitals
    /// for the completed days since the cursor's. Runs only with the Routine
    /// on, Health on the device, and the person having been asked. The
    /// cursor, the anchors and the markers move only once the writes are
    /// queued. Returns the number of lines queued.
    @discardableResult
    public func importHealth(from source: HealthSource, now: Date = Date()) async throws -> Int {
        guard hasHealthRoutine, source.isAvailable, hasAskedForHealth else { return 0 }
        let start = HealthRecords.windowStart(cursor: healthCursor, now: now, calendar: calendar)
        let floor = calendar.startOfDay(for: calendar.date(byAdding: .day, value: -(HealthRecords.firstRunDays + 1), to: now) ?? now)
        let day = TimeInterval(24 * 60 * 60)

        let addedSleep = try await source.sleepAdded(after: anchor(Self.healthSleepAnchorKey), since: floor)
        // Every night a newly received sample belongs to is rebuilt whole,
        // and so is every night since the cursor (one still settling then).
        let nightsFrom = min(start, addedSleep.samples.map(\.end).min() ?? start)
        let sleepFrom = min(start, addedSleep.samples.map(\.start).min() ?? start).addingTimeInterval(-day)
        var records = HealthRecords.nights(try await source.sleep(from: sleepFrom, to: now), windowStart: nightsFrom, now: now, calendar: calendar)

        let addedWorkouts = try await source.workoutsAdded(after: anchor(Self.healthWorkoutAnchorKey), since: floor)
        var workouts = try await source.workouts(from: start, to: now)
        workouts += addedWorkouts.samples.filter { added in !workouts.contains { $0.id == added.id } }
        records += HealthRecords.workouts(workouts, windowStart: floor, now: now, calendar: calendar)

        let days = HealthRecords.completedDays(windowStart: start, now: now, calendar: calendar)
        if !days.isEmpty {
            records += HealthRecords.vitals(try await source.figures(days: days, calendar: calendar), days: days)
        }

        var markers = healthMarkers()
        let fresh = records.filter { record in
            guard let marker = record.marker else { return false }
            let line = SyncCore.sha256Hex(Health.formatLogLine(record))
            guard markers[marker]?.line != line else { return false }
            markers[marker] = WrittenRecord(day: record.date.iso, line: line)
            return true
        }
        if !fresh.isEmpty {
            try record(writes(now: now).healthLog(fresh))
        }
        let forget = VaultDay(min(start, floor), calendar: calendar).adding(days: -Self.markerMemoryDays)
        markers = markers.filter { VaultDay(iso: $0.value.day).map { $0 >= forget } ?? false }
        if let data = try? JSONEncoder().encode(markers), let text = String(data: data, encoding: .utf8) {
            store.setMeta(Self.healthMarkersKey, text)
        }
        store.setMeta(Self.healthSleepAnchorKey, addedSleep.anchor?.base64EncodedString())
        store.setMeta(Self.healthWorkoutAnchorKey, addedWorkouts.anchor?.base64EncodedString())
        store.setMeta(Self.healthCursorKey, String(now.timeIntervalSince1970))
        return fresh.count
    }
}
