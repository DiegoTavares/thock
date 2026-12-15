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
    /// Runs the queries that watch sleep and workouts, now, without
    /// waiting: iOS hands a wake only to an observer the running launch has
    /// already started. `update` is called on every wake with the handler
    /// iOS waits for, which must be called once. Starting again replaces the
    /// running queries.
    func startObserving(_ update: @escaping @Sendable (_ done: @escaping @Sendable () -> Void) -> Void)
    /// Has iOS wake the app when Health receives a night or a workout, even
    /// with Thock closed. iOS keeps this across launches.
    func enableBackgroundDelivery() async throws
    /// Stops the queries and the wakes, including those an earlier launch
    /// asked for.
    func stopObserving() async throws
}

/// Health's background delivery (V59 §11.3): iOS wakes the app when Health
/// receives a night or a workout, and the wake runs the whole import, so
/// last night is in the vault before the app is opened. On only while the
/// Routine is on and the person has been through iOS's Health sheet; it
/// never asks for anything itself.
@MainActor
public final class HealthDelivery {
    /// iOS gives a background launch about thirty seconds, and stops waking
    /// an app that keeps it waiting; the work goes on under its own
    /// background task after this.
    nonisolated public static let answerWithin: TimeInterval = 25
    /// The last decision, kept on the device (a yes or a no, nothing from
    /// Health) so the next launch can start the queries before the notebook
    /// opens.
    nonisolated static let rememberedKey = "health.delivery"

    /// What the phone knows about its notebook when it decides.
    public enum Notebook {
        /// Not opened (the store is locked before the first unlock, or the
        /// opening failed): nothing is decided, iOS's wakes are left as
        /// they are.
        case unknown
        /// Not paired, or revoked at the desk.
        case unpaired
        case open(VaultSession)
    }

    public let source: HealthSource
    /// `nil` until this launch decided, or after a start or stop failed,
    /// so the next `update` reconciles in either direction.
    public private(set) var isObserving: Bool?
    private var queriesRunning = false
    private let defaults: UserDefaults
    private let answerWithin: TimeInterval
    private let wake: @MainActor () async -> Void
    private var waking: Task<Void, Never>?
    private var updating: Task<Void, Never>?

    public init(source: HealthSource, defaults: UserDefaults, answerWithin: TimeInterval = HealthDelivery.answerWithin,
                wake: @escaping @MainActor () async -> Void) {
        self.source = source
        self.defaults = defaults
        self.answerWithin = answerWithin
        self.wake = wake
    }

    public static func wanted(for notebook: Notebook, source: HealthSource) -> Bool? {
        switch notebook {
        case .unknown:
            return nil
        case .unpaired:
            return false
        case .open(let session):
            // A lapsed phone can't queue the lines, so a wake would be spent.
            return source.isAvailable && session.hasHealthRoutine && session.hasAskedForHealth && !session.store.isReadOnly
        }
    }

    /// At launch, before anything is awaited: the queries start at once if
    /// the last launch left them on, so a wake that launched the app finds
    /// its observer. `update` then confirms or undoes it once the notebook
    /// is open. Before the phone's first unlock the remembered answer can't
    /// be read (protected data unavailable and nothing under the key; a
    /// phone that decided once has a yes or a no there), so the queries
    /// start anyway: a wake on a phone that shouldn't observe imports
    /// nothing, and the next `update` with an open notebook stops them.
    public func resumeAtLaunch(protectedDataAvailable: Bool = true) {
        let unreadable = !protectedDataAvailable && defaults.object(forKey: Self.rememberedKey) == nil
        guard source.isAvailable, !queriesRunning, unreadable || defaults.bool(forKey: Self.rememberedKey) else { return }
        startQueries()
    }

    /// Starts or stops the watching to match the notebook: after it opens,
    /// after every change to it, and when the phone is unpaired. Calls run
    /// one after another, each deciding from its own notebook, so the last
    /// one wins. A failure is logged and tried again on the next call; the
    /// import still runs when the app is opened.
    public func update(for notebook: Notebook) async {
        let previous = updating
        let task = Task { @MainActor in
            await previous?.value
            await self.apply(notebook)
        }
        updating = task
        await task.value
    }

    private func apply(_ notebook: Notebook) async {
        guard let wanted = Self.wanted(for: notebook, source: source), wanted != isObserving else { return }
        defaults.set(wanted, forKey: Self.rememberedKey)
        do {
            if wanted {
                if !queriesRunning {
                    startQueries()
                }
                try await source.enableBackgroundDelivery()
            } else {
                queriesRunning = false
                if source.isAvailable {
                    try await source.stopObserving()
                }
            }
            isObserving = wanted
        } catch {
            isObserving = nil
            NSLog("Thock could not %@ Health's background delivery: %@", wanted ? "start" : "stop", String(describing: error))
        }
    }

    private func startQueries() {
        queriesRunning = true
        source.startObserving { [weak self] done in
            Task { @MainActor in
                if let self {
                    await self.woke(done: done)
                } else {
                    done()
                }
            }
        }
    }

    /// One wake at a time, so two arriving together import once. `done` is
    /// called exactly once: when the wake ends, or at `answerWithin`.
    func woke(done: @escaping @Sendable () -> Void) async {
        let answer = Answer(done)
        let deadline = Task { @MainActor [answerWithin] in
            try? await Task.sleep(nanoseconds: UInt64(answerWithin * 1_000_000_000))
            guard !Task.isCancelled else { return }
            answer.finish()
        }
        let previous = waking
        let task = Task { @MainActor [wake] in
            await previous?.value
            await wake()
        }
        waking = task
        await task.value
        deadline.cancel()
        answer.finish()
    }

    @MainActor
    private final class Answer {
        private var done: (@Sendable () -> Void)?

        init(_ done: @escaping @Sendable () -> Void) {
            self.done = done
        }

        func finish() {
            done?()
            done = nil
        }
    }
}

/// A log line and what it stands for, independent of the phone's time
/// zone: its instants and values. A record is written again only when this
/// changes, so a flight to another zone doesn't rewrite last night in the
/// new zone's clock (§12: records keep the wall-clock time they were
/// written with).
public struct ImportedRecord: Equatable, Sendable {
    public var line: HealthLogLine
    public var identity: String
}

/// What the import turns HealthKit's samples into. Pure.
public enum HealthRecords {
    /// The first run reads this many days back.
    public static let firstRunDays = 30
    /// Samples closer together than this are one night.
    static let sessionGap: TimeInterval = 60 * 60
    /// A day's vitals are read this long after it ended, so the watch's last
    /// hours are in. A day that still grows after that gets a new line.
    static let vitalsSettleTime: TimeInterval = 2 * 60 * 60
    /// How far past the phone's clock a session may end and still be
    /// written: a watch a minute ahead, not a bedtime some app planned.
    static let clockTolerance: TimeInterval = 5 * 60

    /// Where the import reads from: a day before the cursor's day, so a
    /// sample HealthKit received late still comes in (the markers keep it
    /// from being written twice), or `firstRunDays` back on the first run.
    public static func windowStart(cursor: Date?, now: Date, calendar: Calendar) -> Date {
        let anchor = cursor ?? calendar.date(byAdding: .day, value: -firstRunDays, to: now) ?? now
        let start = calendar.startOfDay(for: anchor)
        return cursor == nil ? start : calendar.date(byAdding: .day, value: -1, to: start) ?? start
    }

    /// One `sleep` line per night in the window, as Health has it now: the
    /// samples of every source merged into sessions, and for each wake day
    /// the session with the most sleep. Dated by the wake day. A night a
    /// watch is still handing over is written as it stands; the import that
    /// sees the rest writes a corrected line under the same marker (§6.4).
    /// The exception is a session that began after noon and ended the same
    /// day less than `sessionGap` ago: the start of a night that may still
    /// run past midnight, which would move it to the next day and leave the
    /// short line as this day's night for good. A night that began after
    /// midnight, a morning nap and a day sleeper's day are written at once;
    /// an afternoon nap an hour after it ends.
    public static func nights(_ samples: [SleepSample], windowStart: Date, now: Date, calendar: Calendar) -> [ImportedRecord] {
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
        var best: [VaultDay: (asleep: TimeInterval, record: ImportedRecord)] = [:]
        for session in sessions {
            guard let start = session.map(\.start).min(), let end = session.map(\.end).max(),
                  end >= windowStart, end.timeIntervalSince(now) <= clockTolerance
            else { continue }
            // The start of a night that may still cross midnight waits.
            if calendar.isDate(start, inSameDayAs: end), calendar.component(.hour, from: start) >= 12,
               now.timeIntervalSince(end) < sessionGap {
                continue
            }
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
            let sleep = Sleep(start: clock(start, calendar), end: clock(end, calendar), asleep: minutes(asleep),
                              deep: stage(.deep), rem: stage(.rem), core: stage(.core), awake: stage(.awake))
            let line = HealthLogLine(date: wake, record: .sleep(sleep), marker: "sleep:\(wake.iso)")
            let figures = [sleep.asleep, sleep.deep, sleep.rem, sleep.core, sleep.awake].map { $0.map(String.init) ?? "-" }
            let identity = (["sleep", instant(start), instant(end)] + figures).joined(separator: "|")
            if let current = best[wake], current.asleep >= asleep { continue }
            best[wake] = (asleep, ImportedRecord(line: line, identity: identity))
        }
        return best.values.map(\.record).sorted { $0.line.date < $1.line.date }
    }

    /// One `workout` line per workout that started in the window and ended.
    public static func workouts(_ samples: [WorkoutSample], windowStart: Date, now: Date, calendar: Calendar) -> [ImportedRecord] {
        samples.filter { $0.start >= windowStart && $0.end <= now }
            .sorted { $0.start < $1.start }
            .compactMap { sample in
                let activity = Health.key(sample.activity)
                guard !activity.isEmpty else { return nil }
                // A zero duration (some third-party workouts) says nothing.
                let duration = sample.duration.flatMap { $0 > 0 ? $0 : nil } ?? sample.end.timeIntervalSince(sample.start)
                let workout = Workout(activity: activity, start: clock(sample.start, calendar), minutes: minutes(duration),
                                      energyKcal: sample.energyKcal.flatMap(rounded))
                let identity = ["workout", sample.id, activity, instant(sample.start), String(workout.minutes), workout.energyKcal.map(String.init) ?? "-"]
                    .joined(separator: "|")
                return ImportedRecord(line: HealthLogLine(date: VaultDay(sample.start, calendar: calendar), record: .workout(workout), marker: sample.id),
                                      identity: identity)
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
    public static func vitals(_ figures: [VaultDay: DayFigures], days: [VaultDay]) -> [ImportedRecord] {
        days.compactMap { day in
            guard let figures = figures[day] else { return nil }
            let vitals = Vitals(restingHeartRate: figures.restingHeartRate.flatMap(rounded), heartRateVariability: figures.heartRateVariability.flatMap(rounded),
                                steps: figures.steps.flatMap(rounded), activeKcal: figures.activeKcal.flatMap(rounded))
            guard !vitals.isEmpty else { return nil }
            let values = [vitals.restingHeartRate, vitals.heartRateVariability, vitals.steps, vitals.activeKcal].map { $0.map(String.init) ?? "-" }
            return ImportedRecord(line: HealthLogLine(date: day, record: .vitals(vitals), marker: "vitals:\(day.iso)"),
                                  identity: (["vitals", day.iso] + values).joined(separator: "|"))
        }
    }

    /// An absolute time to the minute, the same in every zone.
    static func instant(_ date: Date) -> String {
        String(Int((date.timeIntervalSince1970 / 60).rounded()))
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
    static let healthAnchorSinceKey = "health.anchor.since"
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
    /// and a hash of the record's identity (its instants and values), so a
    /// record that changed (a night that went on, a day whose steps grew)
    /// is written again as a new line (§6.4) and one that didn't is not,
    /// whatever zone the phone is in now.
    struct WrittenRecord: Codable, Equatable {
        var day: String
        var record: String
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
        // The anchored queries keep the predicate they began with, the first
        // run's `firstRunDays` back, so the anchor always answers the same
        // question.
        let floor = store.meta(Self.healthAnchorSinceKey).flatMap(Double.init).map(Date.init(timeIntervalSince1970:))
            ?? HealthRecords.windowStart(cursor: nil, now: now, calendar: calendar)

        let addedSleep = try await source.sleepAdded(after: anchor(Self.healthSleepAnchorKey), since: floor)
        // Every wake day a newly received sample touches is rebuilt whole, so
        // that day's main night competes with a late nap; and so is every
        // night since the cursor (one that went on since).
        let touched = addedSleep.samples.map(\.end).min().map { calendar.startOfDay(for: $0) }
        let nightsFrom = min(start, touched ?? start)
        let earliest = min(nightsFrom, addedSleep.samples.map(\.start).min() ?? nightsFrom)
        let sleepFrom = calendar.date(byAdding: .day, value: -1, to: earliest) ?? earliest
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
        let fresh = records.filter { imported in
            guard let marker = imported.line.marker else { return false }
            let identity = SyncCore.sha256Hex(imported.identity)
            // The same record under another marker is one a zone change
            // moved across midnight (the wake day, the workout's date).
            guard markers[marker]?.record != identity, !markers.values.contains(where: { $0.record == identity }) else { return false }
            markers[marker] = WrittenRecord(day: imported.line.date.iso, record: identity)
            return true
        }.map(\.line)
        if !fresh.isEmpty {
            try record(writes(now: now).healthLog(fresh))
        }
        let forget = VaultDay(min(start, floor), calendar: calendar).adding(days: -Self.markerMemoryDays)
        markers = markers.filter { VaultDay(iso: $0.value.day).map { $0 >= forget } ?? false }
        if let data = try? JSONEncoder().encode(markers), let text = String(data: data, encoding: .utf8) {
            store.setMeta(Self.healthMarkersKey, text)
        }
        store.setMeta(Self.healthAnchorSinceKey, String(floor.timeIntervalSince1970))
        store.setMeta(Self.healthSleepAnchorKey, addedSleep.anchor?.base64EncodedString())
        store.setMeta(Self.healthWorkoutAnchorKey, addedWorkouts.anchor?.base64EncodedString())
        store.setMeta(Self.healthCursorKey, String(now.timeIntervalSince1970))
        return fresh.count
    }
}
