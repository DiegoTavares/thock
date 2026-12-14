import Foundation
import HealthKit
import ThockKit

/// Apple Health, read only (V59 §11.3): the HealthKit queries behind
/// `HealthSource`. What becomes a log line is ThockKit's; this only asks.
final class HealthKitSource: HealthSource, @unchecked Sendable {
    private let store = HKHealthStore()

    private static var readTypes: Set<HKObjectType> {
        var types: Set<HKObjectType> = [HKCategoryType(.sleepAnalysis), HKObjectType.workoutType()]
        for identifier: HKQuantityTypeIdentifier in [.restingHeartRate, .heartRateVariabilitySDNN, .stepCount, .activeEnergyBurned] {
            types.insert(HKQuantityType(identifier))
        }
        return types
    }

    var isAvailable: Bool {
        HKHealthStore.isHealthDataAvailable()
    }

    func requestAuthorization() async throws {
        try await store.requestAuthorization(toShare: [], read: Self.readTypes)
    }

    func sleep(from: Date, to: Date) async throws -> [SleepSample] {
        let descriptor = HKSampleQueryDescriptor(
            predicates: [.categorySample(type: HKCategoryType(.sleepAnalysis), predicate: HKQuery.predicateForSamples(withStart: from, end: to))],
            sortDescriptors: [SortDescriptor(\.startDate)]
        )
        return try await descriptor.result(for: store).compactMap(Self.sleepSample)
    }

    private static func sleepSample(_ sample: HKCategorySample) -> SleepSample? {
        guard let value = HKCategoryValueSleepAnalysis(rawValue: sample.value) else { return nil }
        let stage: SleepSample.Stage
        switch value {
        case .inBed: stage = .inBed
        case .awake: stage = .awake
        case .asleepCore: stage = .core
        case .asleepDeep: stage = .deep
        case .asleepREM: stage = .rem
        case .asleepUnspecified: stage = .asleep
        @unknown default: return nil
        }
        return SleepSample(start: sample.startDate, end: sample.endDate, stage: stage)
    }

    func sleepAdded(after anchor: Data?, since: Date) async throws -> (samples: [SleepSample], anchor: Data?) {
        let descriptor = HKAnchoredObjectQueryDescriptor(
            predicates: [.categorySample(type: HKCategoryType(.sleepAnalysis), predicate: HKQuery.predicateForSamples(withStart: since, end: nil, options: .strictStartDate))],
            anchor: Self.anchor(anchor)
        )
        let result = try await descriptor.result(for: store)
        return (result.addedSamples.compactMap(Self.sleepSample), Self.data(result.newAnchor))
    }

    func workoutsAdded(after anchor: Data?, since: Date) async throws -> (samples: [WorkoutSample], anchor: Data?) {
        let descriptor = HKAnchoredObjectQueryDescriptor(
            predicates: [.workout(HKQuery.predicateForSamples(withStart: since, end: nil, options: .strictStartDate))],
            anchor: Self.anchor(anchor)
        )
        let result = try await descriptor.result(for: store)
        return (result.addedSamples.map(Self.workoutSample), Self.data(result.newAnchor))
    }

    /// HealthKit's anchor, kept in the phone's store as bytes.
    private static func anchor(_ data: Data?) -> HKQueryAnchor? {
        data.flatMap { try? NSKeyedUnarchiver.unarchivedObject(ofClass: HKQueryAnchor.self, from: $0) }
    }

    private static func data(_ anchor: HKQueryAnchor?) -> Data? {
        anchor.flatMap { try? NSKeyedArchiver.archivedData(withRootObject: $0, requiringSecureCoding: true) }
    }

    func workouts(from: Date, to: Date) async throws -> [WorkoutSample] {
        let descriptor = HKSampleQueryDescriptor(
            predicates: [.workout(HKQuery.predicateForSamples(withStart: from, end: to))],
            sortDescriptors: [SortDescriptor(\.startDate)]
        )
        return try await descriptor.result(for: store).map(Self.workoutSample)
    }

    /// `duration` is the time worked out, pauses left out.
    private static func workoutSample(_ workout: HKWorkout) -> WorkoutSample {
        let energy = workout.statistics(for: HKQuantityType(.activeEnergyBurned))?.sumQuantity()?.doubleValue(for: .kilocalorie())
        return WorkoutSample(id: workout.uuid.uuidString, activity: name(workout.workoutActivityType), start: workout.startDate,
                             end: workout.endDate, duration: workout.duration, energyKcal: energy)
    }

    private let observing = NSLock()
    private var observers: [HKObserverQuery] = []

    /// The types whose arrival wakes the app (V59 §11.3). Vitals come in with
    /// them, since every wake runs the whole import.
    private static var observedTypes: [HKSampleType] {
        [HKCategoryType(.sleepAnalysis), HKObjectType.workoutType()]
    }

    func startObserving(_ update: @escaping @Sendable (_ done: @escaping @Sendable () -> Void) -> Void) {
        stopQueries()
        for type in Self.observedTypes {
            let query = HKObserverQuery(sampleType: type, predicate: nil) { _, completion, error in
                if let error {
                    NSLog("Thock's Health observer failed: %@", String(describing: error))
                    completion()
                    return
                }
                update(completion)
            }
            observing.withLock { observers.append(query) }
            store.execute(query)
        }
    }

    func enableBackgroundDelivery() async throws {
        for type in Self.observedTypes {
            do {
                try await store.enableBackgroundDelivery(for: type, frequency: .immediate)
            } catch {
                // Some types are held to hourly wakes at most.
                try await store.enableBackgroundDelivery(for: type, frequency: .hourly)
            }
        }
    }

    func stopObserving() async throws {
        stopQueries()
        try await store.disableAllBackgroundDelivery()
    }

    private func stopQueries() {
        let running = observing.withLock {
            defer { observers = [] }
            return observers
        }
        for query in running {
            store.stop(query)
        }
    }

    func figures(days: [VaultDay], calendar: Calendar) async throws -> [VaultDay: DayFigures] {
        guard let first = days.min(), let last = days.max(),
              let start = calendar.date(from: DateComponents(year: first.year, month: first.month, day: first.day)),
              let lastStart = calendar.date(from: DateComponents(year: last.year, month: last.month, day: last.day)),
              let end = calendar.date(byAdding: .day, value: 1, to: lastStart)
        else { return [:] }
        async let restingHeartRate = daily(.restingHeartRate, options: .discreteAverage, unit: .count().unitDivided(by: .minute()), from: start, to: end, calendar: calendar)
        async let variability = daily(.heartRateVariabilitySDNN, options: .discreteAverage, unit: .secondUnit(with: .milli), from: start, to: end, calendar: calendar)
        async let steps = daily(.stepCount, options: .cumulativeSum, unit: .count(), from: start, to: end, calendar: calendar)
        async let active = daily(.activeEnergyBurned, options: .cumulativeSum, unit: .kilocalorie(), from: start, to: end, calendar: calendar)
        let (rhr, hrv, stepCounts, energy) = try await (restingHeartRate, variability, steps, active)
        var figures: [VaultDay: DayFigures] = [:]
        for day in days {
            figures[day] = DayFigures(restingHeartRate: rhr[day], heartRateVariability: hrv[day], steps: stepCounts[day], activeKcal: energy[day])
        }
        return figures
    }

    /// One statistic per day, keyed by the day it falls on in `calendar`.
    private func daily(_ identifier: HKQuantityTypeIdentifier, options: HKStatisticsOptions, unit: HKUnit, from start: Date, to end: Date, calendar: Calendar) async throws -> [VaultDay: Double] {
        let descriptor = HKStatisticsCollectionQueryDescriptor(
            predicate: .quantitySample(type: HKQuantityType(identifier), predicate: HKQuery.predicateForSamples(withStart: start, end: end)),
            options: options,
            anchorDate: start,
            intervalComponents: DateComponents(day: 1)
        )
        let collection = try await descriptor.result(for: store)
        var values: [VaultDay: Double] = [:]
        collection.enumerateStatistics(from: start, to: end) { statistics, _ in
            let quantity = options.contains(.cumulativeSum) ? statistics.sumQuantity() : statistics.averageQuantity()
            if let value = quantity?.doubleValue(for: unit) {
                values[VaultDay(statistics.startDate, calendar: calendar)] = value
            }
        }
        return values
    }

    /// The activity's name in words, which the log writes hyphenated.
    static func name(_ type: HKWorkoutActivityType) -> String {
        switch type {
        case .running: return "Running"
        case .walking: return "Walking"
        case .cycling: return "Cycling"
        case .swimming: return "Swimming"
        case .hiking: return "Hiking"
        case .yoga: return "Yoga"
        case .pilates: return "Pilates"
        case .rowing: return "Rowing"
        case .elliptical: return "Elliptical"
        case .stairClimbing: return "Stair Climbing"
        case .traditionalStrengthTraining: return "Traditional Strength Training"
        case .functionalStrengthTraining: return "Functional Strength Training"
        case .highIntensityIntervalTraining: return "High Intensity Interval Training"
        case .coreTraining: return "Core Training"
        case .crossTraining: return "Cross Training"
        case .dance: return "Dance"
        case .soccer: return "Soccer"
        case .tennis: return "Tennis"
        case .basketball: return "Basketball"
        case .climbing: return "Climbing"
        case .martialArts: return "Martial Arts"
        case .mindAndBody: return "Mind and Body"
        case .flexibility: return "Flexibility"
        case .cooldown: return "Cooldown"
        case .mixedCardio: return "Mixed Cardio"
        default: return "Workout"
        }
    }
}
