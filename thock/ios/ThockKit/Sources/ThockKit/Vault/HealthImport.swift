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
    public var energyKcal: Double?

    public init(id: String, activity: String, start: Date, end: Date, energyKcal: Double? = nil) {
        self.id = id
        self.activity = activity
        self.start = start
        self.end = end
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
                    minutes: minutes(sample.end.timeIntervalSince(sample.start)), energyKcal: sample.energyKcal.flatMap(rounded)
                )), marker: sample.id)
            }
    }

    /// The completed days of the window, oldest first: never today.
    public static func completedDays(windowStart: Date, now: Date, calendar: Calendar) -> [VaultDay] {
        let today = VaultDay(now, calendar: calendar)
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

    /// The markers already queued, with the day each record belongs to.
    func healthMarkers() -> [String: String] {
        guard let text = store.meta(Self.healthMarkersKey), let data = text.data(using: .utf8),
              let markers = try? JSONDecoder().decode([String: String].self, from: data)
        else { return [:] }
        return markers
    }

    public var healthCursor: Date? {
        store.meta(Self.healthCursorKey).flatMap(Double.init).map(Date.init(timeIntervalSince1970:))
    }

    /// Reads Apple Health since the cursor and queues one log line per new
    /// record (V59 §11.3). Runs only with the Routine on the phone, Health
    /// on the device, and the person having been asked. The cursor and the
    /// markers move only once the writes are queued. Returns the number of
    /// lines queued.
    @discardableResult
    public func importHealth(from source: HealthSource, now: Date = Date()) async throws -> Int {
        guard hasHealthRoutine, source.isAvailable, hasAskedForHealth else { return 0 }
        let start = HealthRecords.windowStart(cursor: healthCursor, now: now, calendar: calendar)
        // A night that ended in the window may have begun the evening before.
        let sleepStart = calendar.date(byAdding: .day, value: -1, to: start) ?? start
        let days = HealthRecords.completedDays(windowStart: start, now: now, calendar: calendar)
        var records = HealthRecords.nights(try await source.sleep(from: sleepStart, to: now), windowStart: start, now: now, calendar: calendar)
        records += HealthRecords.workouts(try await source.workouts(from: start, to: now), windowStart: start, now: now, calendar: calendar)
        if !days.isEmpty {
            records += HealthRecords.vitals(try await source.figures(days: days, calendar: calendar), days: days)
        }
        var markers = healthMarkers()
        let fresh = records.filter { record in
            guard let marker = record.marker, markers[marker] == nil else { return false }
            markers[marker] = record.date.iso
            return true
        }
        if !fresh.isEmpty {
            try record(writes(now: now).healthLog(fresh))
        }
        let forget = VaultDay(start, calendar: calendar).adding(days: -Self.markerMemoryDays)
        markers = markers.filter { VaultDay(iso: $0.value).map { $0 >= forget } ?? false }
        if let data = try? JSONEncoder().encode(markers), let text = String(data: data, encoding: .utf8) {
            store.setMeta(Self.healthMarkersKey, text)
        }
        store.setMeta(Self.healthCursorKey, String(now.timeIntervalSince1970))
        return fresh.count
    }
}
