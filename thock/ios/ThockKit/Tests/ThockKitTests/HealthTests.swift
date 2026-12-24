import XCTest
@testable import ThockKit

/// A HealthKit store that answers with what the test gives it.
final class FakeHealthSource: HealthSource, @unchecked Sendable {
    struct Locked: Error {}
    enum Read { case sleep, sleepAdded, workouts, figures }

    var isAvailable = true
    /// The reads that throw, as HealthKit does while the phone is locked.
    var failing: Set<Read> = []
    var sleepSamples: [SleepSample] = []
    var workoutSamples: [WorkoutSample] = []
    var dayFigures: [VaultDay: DayFigures] = [:]
    private(set) var authorizationRequests = 0
    private(set) var sleepReads: [(Date, Date)] = []
    private(set) var figureReads: [[VaultDay]] = []

    func requestAuthorization() async throws {
        authorizationRequests += 1
    }

    func sleep(from: Date, to: Date) async throws -> [SleepSample] {
        if failing.contains(.sleep) { throw Locked() }
        sleepReads.append((from, to))
        return sleepSamples.filter { $0.end >= from && $0.start <= to }
    }

    func workouts(from: Date, to: Date) async throws -> [WorkoutSample] {
        if failing.contains(.workouts) { throw Locked() }
        return workoutSamples.filter { $0.start >= from && $0.start <= to }
    }

    /// The anchor is how many samples had been handed over: the arrays'
    /// order is the order HealthKit received them in.
    func sleepAdded(after anchor: Data?, since: Date) async throws -> (samples: [SleepSample], anchor: Data?) {
        if failing.contains(.sleepAdded) { throw Locked() }
        let seen = anchor.flatMap { Int(String(decoding: $0, as: UTF8.self)) } ?? 0
        return (Array(sleepSamples.dropFirst(seen)).filter { $0.start >= since }, Data(String(sleepSamples.count).utf8))
    }

    func workoutsAdded(after anchor: Data?, since: Date) async throws -> (samples: [WorkoutSample], anchor: Data?) {
        let seen = anchor.flatMap { Int(String(decoding: $0, as: UTF8.self)) } ?? 0
        return (Array(workoutSamples.dropFirst(seen)).filter { $0.start >= since }, Data(String(workoutSamples.count).utf8))
    }

    func figures(days: [VaultDay], calendar: Calendar) async throws -> [VaultDay: DayFigures] {
        if failing.contains(.figures) { throw Locked() }
        figureReads.append(days)
        return dayFigures.filter { days.contains($0.key) }
    }

    private(set) var observerStarts = 0
    private(set) var observerStops = 0
    private(set) var deliveryEnables = 0
    /// Delivery is on with iOS, which keeps it across launches.
    private(set) var deliveryEnabled = false
    var failEnable = false
    var failStop = false
    /// How long enabling takes, so two calls can overlap.
    var enableDelay: UInt64 = 0
    /// Called as enabling begins, before its delay.
    var enableStarted: (() -> Void)?
    private var update: (@Sendable (@escaping @Sendable () -> Void) -> Void)?
    var isObserving: Bool { update != nil }

    func startObserving(_ update: @escaping @Sendable (@escaping @Sendable () -> Void) -> Void) {
        observerStarts += 1
        self.update = update
    }

    func enableBackgroundDelivery() async throws {
        enableStarted?()
        if enableDelay > 0 {
            try await Task.sleep(nanoseconds: enableDelay)
        }
        if failEnable { throw Locked() }
        deliveryEnables += 1
        deliveryEnabled = true
    }

    func stopObserving() async throws {
        observerStops += 1
        update = nil
        if failStop { throw Locked() }
        deliveryEnabled = false
    }

    /// What iOS does when Health receives a sample with Thock observing.
    func deliver(done: @escaping @Sendable () -> Void) {
        update?(done)
    }
}

final class HealthTests: XCTestCase {
    var calendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Europe/Lisbon")!
        return calendar
    }

    func at(_ text: String) -> Date {
        let minute = LocalMinute(text)!
        return minute.date(in: calendar)!
    }

    let checkIn = "# Check-in\n\nBedtime: 21:30\n\n## Symptoms\n\n- Headache\n- Brain fog\n\n## Exposures\n\n- Alcohol\n- Late meal\n"
    let medications = "# Medications\n\n## Vitamin D3\n\n- Schedule: daily\n- Since: 2026-11-02\n\n## Old pill\n\n- Until: 2026-01-01\n"
    let template = "# {{date:dddd}}\n\n## Journal\n\n___\n"

    func vault(_ notes: [String: String], routine: Bool = true, calendar: Calendar? = nil) throws -> VaultSession {
        let store = try VaultStore(url: nil)
        store.setMeta("vault_id", "vault")
        store.setMeta("device_id", "c41a9e0d7b2f4a61")
        var notes = notes
        if routine {
            notes[VaultConfig.configPath] = (notes[VaultConfig.configPath] ?? "schema = 1\n") + "\n[[routines.installed]]\nid = \"health\"\nenabled = true\nversion = 1\n"
        }
        for (index, note) in notes.sorted(by: { $0.key < $1.key }).enumerated() {
            try store.applySnapshot(path: note.key, version: index + 1, content: note.value, contentHash: "hash", blobID: "blob")
        }
        return VaultSession(store: store, calendar: calendar ?? self.calendar)
    }

    // MARK: Port differences no vector pins (review round 1, finding 8)

    func testKeysAndListsReadScalarsAndBytesAsTheDeskDoes() throws {
        // A Prepend letter glues to what follows as one grapheme cluster.
        XCTAssertEqual(Health.key("\u{0D4E}  x"), "\u{0D4E}-x")
        XCTAssertEqual(Health.key("a\u{0D4E} "), "a\u{0D4E}")
        // A comma followed by a combining mark still separates.
        let note = "## Health\n\n- Check-in: nausea\n- Had: a,\u{0301}b\n"
        XCTAssertEqual(Health.parseSection(note)?.had, ["a", "b"])
        XCTAssertEqual(Schedule(parsing: "mon,\u{0301}tue"), .daily, "the second part, \u{0301}tue, is not a day, as on the desk")
        // A precomposed and a decomposed spelling are two labels on the desk.
        let definition = Health.parseCheckIn("## Symptoms\n\n- \u{D55C}\n- \u{1112}\u{1161}\u{11AB}\n")
        XCTAssertEqual(definition.symptoms.count, 2)
        let medications = Health.parseMedications("## \u{D55C}\n\n## \u{1112}\u{1161}\u{11AB}\n")
        XCTAssertEqual(medications.count, 2)
        XCTAssertEqual(Health.parseSection("## Health\n\n- Had: \u{D55C}, \u{1112}\u{1161}\u{11AB}\n")?.had?.count, 2)
    }

    // MARK: Whether the Routine is on

    func testTheRoutineIsOnByTheRegistryNotByItsFiles() throws {
        let manifest = ["routines/health/routine.toml": "id = \"health\"\n", Health.checkInPath: checkIn, Health.conventionsPath: "Start with the timeline.\n"]
        let deactivated = """
            schema = 1

            [[routines.installed]]
            id      = "timeline"
            enabled = true

            [[routines.installed]]
            id      = "health"
            enabled = false
            version = 1
            """
        var notes = manifest
        notes[VaultConfig.configPath] = deactivated
        let off = try vault(notes, routine: false)
        XCTAssertFalse(off.hasHealthRoutine, "\"Deactivate, Keep All Files\" leaves the manifest behind")
        XCTAssertNil(off.healthAlert())
        XCTAssertNil(off.checkInOffer(now: at("2026-12-11 23:00")))
        XCTAssertFalse(AskPrompt.system(session: off).contains("Start with the timeline."))
        XCTAssertFalse(try vault(manifest, routine: false).hasHealthRoutine, "no registry entry")

        notes[VaultConfig.configPath] = deactivated.replacingOccurrences(of: "enabled = false\n", with: "")
        XCTAssertTrue(try vault(notes, routine: false).hasHealthRoutine, "enabled defaults to true, as on the desk")
        XCTAssertTrue(try vault([VaultConfig.configPath: "[[areas.installed]]\nid = \"health\"\n"], routine: false).hasHealthRoutine, "the pre-V7 registry key")
        let both = "[[routines.installed]]\nid = \"health\"\nenabled = false\n\n[[areas.installed]]\nid = \"health\"\nenabled = true\n\n[daily]\ndir = \"days\"\n"
        let config = VaultConfig(config: both)
        XCTAssertFalse(config.isRoutineEnabled("health"), "routines.installed wins over areas.installed")
        XCTAssertEqual(config.daily.dir, "days", "a table after the registry still reads")
        let twice = VaultConfig(config: "[[routines.installed]]\nid = \"health\"\nenabled = false\n\n[[routines.installed]]\nid = \"health\"\nenabled = true\n")
        XCTAssertTrue(twice.isRoutineEnabled("health"), "listed twice, one enabled: on, as health_enabled's any() says")
    }

    // MARK: The bedtime notification

    func testTheNotificationFollowsTheRoutineAndItsBedtime() throws {
        XCTAssertNil(try vault([Health.checkInPath: checkIn], routine: false).healthAlert(), "no Routine, no notification")
        XCTAssertEqual(try vault([Health.checkInPath: checkIn]).healthAlert()?.time, ClockTime(hour: 21, minute: 30))
        XCTAssertEqual(try vault([:]).healthAlert()?.time, ClockTime(hour: 21, minute: 30), "a missing file is the default bedtime")
        XCTAssertNil(try vault([Health.checkInPath: "Bedtime: off\n"]).healthAlert())
        XCTAssertEqual(try vault([Health.checkInPath: "Bedtime: 0:30\n"]).healthAlert()?.time, ClockTime(hour: 0, minute: 30))
    }

    func testTheNotificationIsReplacedOnlyWhenItChanged() throws {
        let wanted = try XCTUnwrap(HealthSchedule.alert(definition: Health.parseCheckIn("Bedtime: 22:00")))
        let same = ReminderSchedule.Pending(identifier: HealthSchedule.identifier, title: wanted.title, body: wanted.body, date: nil, time: wanted.time)
        XCTAssertEqual(HealthSchedule.changes(pending: same, wanted: wanted).remove, false)
        XCTAssertNil(HealthSchedule.changes(pending: same, wanted: wanted).add)
        var moved = same
        moved.time = ClockTime(hour: 21, minute: 30)
        XCTAssertEqual(HealthSchedule.changes(pending: moved, wanted: wanted).remove, true)
        XCTAssertEqual(HealthSchedule.changes(pending: moved, wanted: wanted).add, wanted)
        XCTAssertEqual(HealthSchedule.changes(pending: same, wanted: nil).remove, true, "bedtime off takes it back")
        XCTAssertEqual(HealthSchedule.changes(pending: nil, wanted: wanted).add, wanted)
    }

    func testRemindersLeaveASlotForTheCheckIn() throws {
        let lines = (1...70).map { String(format: "- [ ] Thing %d (@2026-12-20 09:%02d) <!--rem:%012x-->", $0, $0 % 60, $0) }
        let reminders = "## Open\n" + lines.joined(separator: "\n") + "\n"
        let now = at("2026-12-11 12:00")
        XCTAssertEqual(try vault(["reminders.md": reminders], routine: false).reminderAlerts(now: now).count, 64)
        XCTAssertEqual(try vault(["reminders.md": reminders]).reminderAlerts(now: now).count, 63)
        XCTAssertEqual(try vault(["reminders.md": reminders, Health.checkInPath: "Bedtime: off"]).reminderAlerts(now: now).count, 64)
    }

    // MARK: The sheet

    func testTheFormFillsInTheEarlierAnswerAndKeepsRenamedKeys() throws {
        let note = "# Fri\n\n## Health\n\n- Check-in: headache, dizzy\n- Had: alcohol\n- Took: vitamin-d3, old-pill\n- Note: slept badly\n- Answered: 2026-12-11 21:42\n"
        let session = try vault([Health.checkInPath: checkIn, Health.medicationsPath: medications, "daily/2026-12-11.md": note])
        let day = VaultDay(year: 2026, month: 12, day: 11)
        var form = try XCTUnwrap(session.checkInForm(day: day))
        XCTAssertEqual(form.medications.map(\.key), ["vitamin-d3"], "only medications active on the day")
        XCTAssertEqual(form.tickedSymptoms, ["headache"])
        XCTAssertEqual(form.keptSymptoms, ["dizzy"])
        XCTAssertEqual(form.keptMedications, ["old-pill"])
        XCTAssertEqual(form.note, "slept badly")
        form.toggleSymptom("brain-fog")
        form.toggleExposure("late-meal")
        form.toggleExposure("alcohol")
        let entry = form.entry(answered: LocalMinute("2026-12-11 22:00")!)
        XCTAssertEqual(entry.checkIn, .symptoms(["headache", "brain-fog", "dizzy"]))
        XCTAssertEqual(entry.had, ["late-meal"])
        XCTAssertEqual(entry.took, ["vitamin-d3", "old-pill"])
        XCTAssertEqual(entry.note, "slept badly")
    }

    func testNothingUnusualClearsTheSymptomsAndMovesOn() throws {
        let session = try vault([Health.checkInPath: checkIn])
        var form = try XCTUnwrap(session.checkInForm(day: VaultDay(year: 2026, month: 12, day: 11)))
        form.toggleSymptom("headache")
        form.answerNothingUnusual()
        XCTAssertEqual(form.step, .hadAndTook)
        let entry = form.entry(answered: LocalMinute("2026-12-11 22:00")!)
        XCTAssertEqual(entry.checkIn, .nothingUnusual)
        XCTAssertEqual(entry.had, [])
        XCTAssertNil(entry.took, "no medication is active, so Took: is left out")
        XCTAssertNil(entry.note)
    }

    func testSavingKeepsTheSectionsOtherLinesAndCreatesTheNote() throws {
        let note = "# Fri\n\n## Health\n\n- Check-in: headache\n- Answered: 2026-12-11 21:00\n\n- Asked: why so tired\n"
        let session = try vault([Health.checkInPath: checkIn, "daily/2026-12-11.md": note, "templates/daily.md": template])
        let day = VaultDay(year: 2026, month: 12, day: 11)
        let form = try XCTUnwrap(session.checkInForm(day: day))
        try session.saveCheckIn(form.entry(answered: LocalMinute("2026-12-11 22:00")!), day: day, now: at("2026-12-11 22:00"))
        XCTAssertEqual(session.noteText(day), "# Fri\n\n## Health\n\n- Check-in: headache\n- Had: nothing\n- Answered: 2026-12-11 22:00\n\n- Asked: why so tired\n")
        let pending = try XCTUnwrap(session.store.pending().last?.document)
        XCTAssertEqual(pending.kind, .replaceSection)

        let next = day.adding(days: 1)
        try session.saveCheckIn(HealthEntry(checkIn: .nothingUnusual, answered: LocalMinute("2026-12-12 21:45")!), day: next, now: at("2026-12-12 21:45"))
        XCTAssertEqual(session.noteText(next), "# Saturday\n\n## Journal\n\n___\n\n## Health\n\n- Check-in: nothing unusual\n- Answered: 2026-12-12 21:45\n")
        XCTAssertEqual(session.store.pending().last?.document.createFromTemplate, true)
    }

    func testAnUnreachableSectionIsRefusedWithItsReason() throws {
        let note = "# Fri\n\n## Journal\n\n```\nnever closed\n"
        let session = try vault(["daily/2026-12-11.md": note])
        let day = VaultDay(year: 2026, month: 12, day: 11)
        XCTAssertThrowsError(try session.saveCheckIn(HealthEntry(checkIn: .nothingUnusual), day: day)) { error in
            XCTAssertEqual(error as? HealthPlacementError, .unreachable(5))
            XCTAssertEqual("\(error)", "the note has a code block that never closes (line 5); close it, then check in again")
        }
        XCTAssertTrue(session.store.pending().isEmpty)
    }

    // MARK: The day, the row and the notification's answer

    func testTheRowShowsFromBedtimeUntilAnsweredThenTheMissedDayOnce() throws {
        let session = try vault([Health.checkInPath: checkIn])
        session.noteHealthRoutineSeen(now: at("2026-12-10 12:00"))
        XCTAssertNil(session.checkInOffer(now: at("2026-12-10 21:00")), "before bedtime")
        XCTAssertEqual(session.checkInOffer(now: at("2026-12-10 21:30")), HealthCheckInOffer(day: VaultDay(year: 2026, month: 12, day: 10), kind: .tonight))
        XCTAssertEqual(session.checkInOffer(now: at("2026-12-11 01:00"))?.day, VaultDay(year: 2026, month: 12, day: 10), "before 04:00 it is still the evening before")
        let missed = try XCTUnwrap(session.checkInOffer(now: at("2026-12-11 09:00")))
        XCTAssertEqual(missed, HealthCheckInOffer(day: VaultDay(year: 2026, month: 12, day: 10), kind: .missed))
        session.dismissMissedCheckIn(missed.day)
        XCTAssertNil(session.checkInOffer(now: at("2026-12-11 09:00")))
        try session.answerNothingUnusual(ringAt: at("2026-12-11 21:30"), now: at("2026-12-11 21:40"))
        XCTAssertNil(session.checkInOffer(now: at("2026-12-11 22:00")), "answered")
        XCTAssertNil(session.checkInOffer(now: at("2026-12-12 09:00")), "yesterday was answered")
    }

    func testAMissedDayBeforeTheRoutineArrivedIsNeverOffered() throws {
        let session = try vault([Health.checkInPath: checkIn])
        session.noteHealthRoutineSeen(now: at("2026-12-11 09:00"))
        XCTAssertNil(session.checkInOffer(now: at("2026-12-11 09:00")))
        XCTAssertNil(try vault([Health.checkInPath: "Bedtime: off"]).checkInOffer(now: at("2026-12-11 23:00")))
        XCTAssertNil(try vault([:], routine: false).checkInOffer(now: at("2026-12-11 23:00")))
    }

    func testNothingUnusualFromTheNotificationWritesNoHadAndOffersStepTwoOnce() throws {
        let session = try vault([Health.checkInPath: checkIn, "daily/2026-12-10.md": "# Thu\n\n## Journal\n\n- Long day.\n\n# Daily Closure\n"])
        try session.answerNothingUnusual(ringAt: at("2026-12-10 23:30"), now: at("2026-12-11 00:20"))
        XCTAssertEqual(session.noteText(VaultDay(year: 2026, month: 12, day: 10)),
                       "# Thu\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: nothing unusual\n- Answered: 2026-12-11 00:20\n\n# Daily Closure\n")
        XCTAssertEqual(session.takeStepTwoOffer(), VaultDay(year: 2026, month: 12, day: 10))
        XCTAssertNil(session.takeStepTwoOffer(), "once")

        try session.answerNothingUnusual(ringAt: at("2026-12-11 21:30"), now: at("2026-12-11 22:00"))
        try session.saveCheckIn(HealthEntry(checkIn: .nothingUnusual, had: ["alcohol"], answered: LocalMinute("2026-12-11 22:05")!), day: VaultDay(year: 2026, month: 12, day: 11))
        XCTAssertNil(session.takeStepTwoOffer(), "answered in full since")
    }

    func testANotificationAnsweredTheNextMorningWritesTheDayItRangFor() throws {
        let session = try vault([Health.checkInPath: checkIn])
        let written = try session.answerNothingUnusual(ringAt: at("2026-12-11 21:30"), now: at("2026-12-12 07:00"))
        XCTAssertEqual(written, VaultDay(year: 2026, month: 12, day: 11))
        XCTAssertEqual(session.healthEntry(VaultDay(year: 2026, month: 12, day: 11))?.answered, LocalMinute("2026-12-12 07:00"))
        XCTAssertNil(session.noteText(VaultDay(year: 2026, month: 12, day: 12)), "the new day is not answered before it happened")
        XCTAssertEqual(session.checkInOffer(now: at("2026-12-12 21:40"))?.day, VaultDay(year: 2026, month: 12, day: 12))
        // A bedtime past midnight rings on the calendar day after its evening.
        let late = try vault([Health.checkInPath: "Bedtime: 00:30\n"])
        XCTAssertEqual(try late.answerNothingUnusual(ringAt: at("2026-12-12 00:30"), now: at("2026-12-12 08:00")), VaultDay(year: 2026, month: 12, day: 11))
    }

    func testNothingUnusualKeepsAnAnswerThatIsAlreadyThere() throws {
        let note = "# Fri\n\n## Health\n\n- Check-in: headache\n- Had: alcohol\n- Note: woke at 4 and couldn't get back to sleep\n- Answered: 2026-12-11 21:00\n"
        let session = try vault([Health.checkInPath: checkIn, "daily/2026-12-11.md": note])
        XCTAssertNil(try session.answerNothingUnusual(ringAt: at("2026-12-11 21:30"), now: at("2026-12-11 21:31")))
        XCTAssertEqual(session.noteText(VaultDay(year: 2026, month: 12, day: 11)), note)
        XCTAssertTrue(session.store.pending().isEmpty)
        XCTAssertNil(session.takeStepTwoOffer())
    }

    func testADeliveredNotificationIsWithdrawnOnceItsDayIsAnsweredOrPassed() throws {
        let session = try vault([Health.checkInPath: checkIn])
        let ring = at("2026-12-11 21:30")
        XCTAssertFalse(session.isCheckInNotificationDone(ringAt: ring, now: at("2026-12-11 22:00")))
        XCTAssertFalse(session.isCheckInNotificationDone(ringAt: ring, now: at("2026-12-12 03:59")), "still the evening it rang for")
        XCTAssertTrue(session.isCheckInNotificationDone(ringAt: ring, now: at("2026-12-12 04:00")), "its day has passed")
        try session.saveCheckIn(HealthEntry(checkIn: .nothingUnusual, had: [], answered: LocalMinute("2026-12-11 22:05")!), day: VaultDay(year: 2026, month: 12, day: 11))
        XCTAssertTrue(session.isCheckInNotificationDone(ringAt: ring, now: at("2026-12-11 22:06")), "answered in the sheet")
    }

    // MARK: The phone's writes against the hand fixtures

    func handCase(_ relative: String) throws -> SyncCoreFixtureTests.Case? {
        var directory = URL(fileURLWithPath: #filePath)
        for _ in 0..<8 {
            directory.deleteLastPathComponent()
            let url = directory.appendingPathComponent("crates/thock-sync-core/fixtures/v1").appendingPathComponent(relative)
            if let data = try? Data(contentsOf: url) {
                return try JSONDecoder().decode(SyncCoreFixtureTests.Case.self, from: data)
            }
        }
        return nil
    }

    var deskCorpusIsHere: Bool {
        SyncCoreFixtureTests.fixtureRoots().contains { $0.path.contains("crates/thock-sync-core") }
    }

    var writes: PhoneWrites {
        PhoneWrites(config: VaultConfig(), deviceID: "c41a9e0d7b2f4a61", now: at("2026-12-11 22:10"), calendar: calendar)
    }

    func assertSameOperation(_ phone: WriteDocument, _ hand: WriteDocument, _ label: String) {
        XCTAssertEqual(phone.kind, hand.kind, label)
        XCTAssertEqual(phone.path, hand.path, label)
        XCTAssertEqual(phone.heading, hand.heading, label)
        XCTAssertEqual(phone.baseHash, hand.baseHash, label)
        XCTAssertEqual(phone.lines, hand.lines, label)
        XCTAssertEqual(phone.after, hand.after, label)
        XCTAssertEqual(phone.placement, hand.placement, label)
        XCTAssertEqual(phone.blankLineBefore, hand.blankLineBefore, label)
        XCTAssertEqual(phone.createFromTemplate, hand.createFromTemplate, label)
    }

    func testTheCheckInWritesAreTheHandFixtures() throws {
        let day = VaultDay(year: 2026, month: 12, day: 11)
        var checked = 0
        for relative in [
            "replace_section/hand-health-check-in-replaces-the-section-against-a-current-base.json",
            "append/hand-health-check-in-adds-the-section-to-an-existing-note.json",
            "append/hand-health-check-in-creates-the-note-from-its-template.json",
            "append/hand-health-check-in-anchored-fallback-lands-before-the-closure.json",
        ] {
            guard let hand = try handCase(relative), let handWrite = hand.write else { continue }
            let body = handWrite.heading == nil ? Array(handWrite.lines.dropFirst(2)) : handWrite.lines
            let entry = try XCTUnwrap(Health.parseSection("## Health\n" + body.joined(separator: "\n") + "\n"), relative)
            let planned = try writes.healthCheckIn(entry, day: day, note: hand.before).get()
            assertSameOperation(planned.document, handWrite, relative)
            XCTAssertEqual(planned.seed != nil, handWrite.createFromTemplate, relative)
            let applied = SyncCore.apply(existing: hand.before, write: planned.document, seed: hand.seed)
            XCTAssertEqual(applied.text, hand.after, relative)
            XCTAssertEqual(applied.outcome.rawValue, hand.outcome, relative)
            checked += 1
        }

        if let stale = try handCase("replace_section/hand-health-check-in-against-a-stale-base-keeps-both.json"), let handWrite = stale.write {
            // Built against the phone's older copy, then the desk's note moved on.
            let phoneCopy = "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n## Health\n\n- Check-in: slowness\n- Answered: 2026-12-11 21:00\n\n# Daily Closure\n"
            let entry = HealthEntry(checkIn: .nothingUnusual, had: [], answered: LocalMinute("2026-12-11 22:10")!)
            let planned = try writes.healthCheckIn(entry, day: day, note: phoneCopy).get()
            XCTAssertEqual(planned.document.lines, handWrite.lines)
            XCTAssertNotEqual(planned.document.baseHash, SyncCore.sectionHash(content: stale.before ?? "", heading: HeadingRef(text: Health.heading)))
            let applied = SyncCore.apply(existing: stale.before, write: planned.document, seed: nil)
            XCTAssertEqual(applied.text, stale.after)
            XCTAssertEqual(applied.outcome, .keptBoth)
            XCTAssertEqual(Health.parseSection(stale.after)?.checkIn, .nothingUnusual, "the later answer wins")
            checked += 1
        }
        // Without the desk's corpus in the checkout there is nothing to compare.
        XCTAssertEqual(checked, deskCorpusIsHere ? 5 : 0)
    }

    func testAnAnswerBuiltWithoutTheDesksSectionLosesNothingAndWins() throws {
        guard let hand = try handCase("append/hand-health-check-in-meets-a-section-the-phone-has-not-seen.json"), let handWrite = hand.write else {
            XCTAssertFalse(deskCorpusIsHere)
            return
        }
        let day = VaultDay(year: 2026, month: 12, day: 11)
        // The phone's copy has the note but not the desk's answer yet.
        let phoneCopy = "# 2026-12-11\n\n## Journal\n\n- Long day.\n\n# Daily Closure\n\n## Done\n- x\n"
        let entry = HealthEntry(checkIn: .nothingUnusual, had: [], answered: LocalMinute("2026-12-11 21:42")!)
        let planned = try writes.healthCheckIn(entry, day: day, note: phoneCopy).get()
        assertSameOperation(planned.document, handWrite, "the hand case's write")
        let applied = SyncCore.apply(existing: hand.before, write: planned.document)
        XCTAssertEqual(applied.text, hand.after)
        XCTAssertEqual(Health.sectionVersions(hand.after)?.count, 2)
        let winner = try XCTUnwrap(Health.parseSection(hand.after))
        XCTAssertEqual(winner.checkIn, .nothingUnusual, "the later answer wins")
        XCTAssertEqual(winner.other, [], "the earlier answer is not carried along as the person's lines")
        // The next answer replaces both.
        let next = try writes.healthCheckIn(HealthEntry(checkIn: .symptoms(["headache"]), had: [], answered: LocalMinute("2026-12-11 22:00")!), day: day, note: hand.after).get()
        let replaced = SyncCore.apply(existing: hand.after, write: next.document).text
        XCTAssertEqual(Health.sectionVersions(replaced)?.count, 1)
        XCTAssertTrue(replaced.contains("## Health\n\n- Check-in: headache\n- Had: nothing\n- Answered: 2026-12-11 22:00\n\n# Daily Closure"))
    }

    func testTheLogWritesAreTheHandFixtures() throws {
        let store = try VaultStore(url: nil)
        var checked = 0
        for relative in [
            "append/hand-health-log-creates-the-file-with-its-title.json",
            "append/hand-health-log-appends-to-the-existing-file.json",
            "append/hand-health-log-repeated-line-is-a-noop.json",
        ] {
            guard let hand = try handCase(relative), let handWrite = hand.write else { continue }
            let records = try handWrite.lines.map { try XCTUnwrap(Health.parseLogLine($0), relative) }
            let planned = writes.healthLog(records)
            XCTAssertEqual(planned.count, records.count, relative)
            for (write, line) in zip(planned, handWrite.lines) {
                var single = handWrite
                single.lines = [line]
                assertSameOperation(write.document, single, relative)
                XCTAssertEqual(store.seedText(write.seed), Health.logSeed(handWrite.path), relative)
            }
            if let seed = hand.seed {
                XCTAssertEqual(store.seedText(planned.first?.seed), seed, relative)
            }
            var text = hand.before
            for write in planned {
                text = SyncCore.apply(existing: text, write: write.document, seed: store.seedText(write.seed)).text
            }
            XCTAssertEqual(text, hand.after, relative)
            checked += 1
        }
        XCTAssertEqual(checked, deskCorpusIsHere ? 3 : 0)
    }

    // MARK: The energy prompt (V63 §10)

    let energyCheckIn = "# Check-in\n\nBedtime: 21:30\nEnergy: 10:00, 14:00\n"

    func testOneEnergyNotificationPerTimeUnderTheBedtimeRules() throws {
        let alerts = try vault([Health.checkInPath: energyCheckIn]).energyAlerts()
        XCTAssertEqual(alerts.map(\.identifier), ["health:energy:10:00", "health:energy:14:00"])
        XCTAssertEqual(alerts.map(\.time), [ClockTime(hour: 10, minute: 0), ClockTime(hour: 14, minute: 0)])
        XCTAssertEqual(alerts.first?.title, "How's your energy?")
        XCTAssertEqual(alerts.first?.body, "1 is drained, 5 is full")
        XCTAssertEqual(try vault([Health.checkInPath: energyCheckIn], routine: false).energyAlerts(), [], "no Routine, no notification")
        XCTAssertEqual(try vault([Health.checkInPath: checkIn]).energyAlerts(), [], "no Energy: line")
        XCTAssertEqual(try vault([Health.checkInPath: "Bedtime: off\nEnergy: 9:30\n"]).energyAlerts().map(\.identifier), ["health:energy:09:30"],
                       "independent of the bedtime")
        XCTAssertEqual(EnergySchedule.time(in: "health:energy:09:30"), ClockTime(hour: 9, minute: 30))
        XCTAssertNil(EnergySchedule.time(in: "health:energy:9:30"), "only the form we write")
        XCTAssertNil(EnergySchedule.time(in: HealthSchedule.identifier))
    }

    func testEnergyNotificationsAreReplacedOnlyWhenTheyChanged() throws {
        let wanted = EnergySchedule.alerts(definition: Health.parseCheckIn(energyCheckIn))
        let pending = wanted.map { ReminderSchedule.Pending(identifier: $0.identifier, title: $0.title, body: $0.body, date: nil, time: $0.time) }
        let others = [ReminderSchedule.Pending(identifier: HealthSchedule.identifier, title: "x", body: "y", date: nil, time: nil),
                      ReminderSchedule.Pending(identifier: "rem:abc", title: "x", body: "y", date: nil, time: nil)]
        let same = EnergySchedule.changes(pending: pending + others, wanted: wanted)
        XCTAssertEqual(same.remove, [])
        XCTAssertEqual(same.add, [])
        let moved = EnergySchedule.alerts(definition: Health.parseCheckIn("Energy: 10:00, 15:00"))
        let changed = EnergySchedule.changes(pending: pending + others, wanted: moved)
        XCTAssertEqual(changed.remove, ["health:energy:14:00"], "only the time that went; nothing else is touched")
        XCTAssertEqual(changed.add.map(\.identifier), ["health:energy:15:00"])
        XCTAssertEqual(EnergySchedule.changes(pending: pending, wanted: []).remove, wanted.map(\.identifier), "the line removed takes them all back")
    }

    func testRemindersLeaveASlotPerEnergyTime() throws {
        let lines = (1...70).map { String(format: "- [ ] Thing %d (@2026-12-20 09:%02d) <!--rem:%012x-->", $0, $0 % 60, $0) }
        let reminders = "## Open\n" + lines.joined(separator: "\n") + "\n"
        let now = at("2026-12-11 12:00")
        XCTAssertEqual(try vault(["reminders.md": reminders, Health.checkInPath: energyCheckIn]).reminderAlerts(now: now).count, 61, "bedtime and two energy times")
        XCTAssertEqual(try vault(["reminders.md": reminders, Health.checkInPath: "Bedtime: off\nEnergy: 10:00\n"]).reminderAlerts(now: now).count, 63)
        XCTAssertEqual(ReminderSchedule.limit(withHealth: false, energyTimes: 4), 60)
    }

    func testTheAnswersAreTheFiveLevels() {
        XCTAssertEqual((1...5).map { EnergyAnswer.level(in: EnergyAnswer.identifier(level: $0)) }, [1, 2, 3, 4, 5])
        XCTAssertNil(EnergyAnswer.level(in: "thock.energy.0"))
        XCTAssertNil(EnergyAnswer.level(in: "thock.energy.6"))
        XCTAssertNil(EnergyAnswer.level(in: HealthAnswer.nothingUnusual.rawValue))
    }

    func testAnAnswerAppendsTheLineStampedAtTheTap() throws {
        let session = try vault([Health.checkInPath: energyCheckIn])
        try session.logEnergy(level: 3, now: at("2026-12-20 10:04"))
        XCTAssertEqual(session.store.content("health/log/2026-12.md"), "# Health log 2026-12\n- 2026-12-20 energy 10:04 3\n")
        // Answered from the lock screen hours late: a true reading at the tap.
        try session.logEnergy(level: 2, now: at("2026-12-20 19:41"))
        XCTAssertEqual(logLines(session).last, "- 2026-12-20 energy 19:41 2")
        let pending = try XCTUnwrap(session.store.pending().last?.document)
        XCTAssertEqual(pending.kind, .append)
        XCTAssertEqual(pending.createFromTemplate, true)
        XCTAssertThrowsError(try vault([Health.checkInPath: energyCheckIn], routine: false).logEnergy(level: 3, now: at("2026-12-20 10:04"))) { error in
            XCTAssertTrue(error is HealthRoutineMissing)
        }
    }

    func testTheEnergyWritesAreTheHandFixtures() throws {
        var checked = 0
        for relative in [
            "append/hand-health-log-energy-appends-to-the-existing-file.json",
            "append/hand-health-log-energy-creates-the-file-with-its-title.json",
        ] {
            guard let hand = try handCase(relative), let handWrite = hand.write else { continue }
            XCTAssertEqual(handWrite.lines, [Health.energyLogLine(at: LocalMinute("2026-12-20 10:04")!, level: 3)], relative)
            let session = try vault(hand.before.map { [handWrite.path: $0] } ?? [:])
            try session.logEnergy(level: 3, now: at("2026-12-20 10:04"))
            let write = try XCTUnwrap(session.store.pending().last, relative)
            assertSameOperation(write.document, handWrite, relative)
            if let seed = hand.seed {
                XCTAssertEqual(session.store.seedText(write.seed), seed, relative)
            }
            XCTAssertEqual(session.store.content(handWrite.path), hand.after, relative)
            checked += 1
        }
        XCTAssertEqual(checked, deskCorpusIsHere ? 2 : 0)
    }

    func testTheSlotIsReadFromThePhonesCopyOfTheLog() throws {
        let session = try vault([Health.checkInPath: energyCheckIn])
        XCTAssertNil(session.openEnergySlot(now: at("2026-12-20 09:59")))
        XCTAssertEqual(session.openEnergySlot(now: at("2026-12-20 10:00")), LocalMinute("2026-12-20 10:00"))
        try session.logEnergy(level: 4, now: at("2026-12-20 10:05"))
        XCTAssertNil(session.openEnergySlot(now: at("2026-12-20 10:06")), "answered")
        XCTAssertEqual(session.openEnergySlot(now: at("2026-12-20 14:30")), LocalMinute("2026-12-20 14:00"))
        XCTAssertNil(try vault([Health.checkInPath: energyCheckIn], routine: false).openEnergySlot(now: at("2026-12-20 10:00")))
        // A late slot that began last month is answered by last month's log.
        let late = try vault([Health.checkInPath: "Energy: 23:00\n", "health/log/2026-11.md": "# Health log 2026-11\n- 2026-11-30 energy 23:10 3\n"])
        XCTAssertNil(late.openEnergySlot(now: at("2026-12-01 00:30")))
        XCTAssertEqual(try vault([Health.checkInPath: "Energy: 23:00\n"]).openEnergySlot(now: at("2026-12-01 00:30")), LocalMinute("2026-11-30 23:00"))
    }

    func testADeliveredEnergyNotificationIsWithdrawnOnceItsSlotIsAnsweredOrClosed() throws {
        let session = try vault([Health.checkInPath: energyCheckIn])
        let identifier = EnergySchedule.identifier(ClockTime(hour: 10, minute: 0)!)
        let ring = at("2026-12-20 10:00")
        XCTAssertFalse(session.isEnergyNotificationDone(identifier: identifier, ringAt: ring, now: at("2026-12-20 11:00")))
        XCTAssertTrue(session.isEnergyNotificationDone(identifier: identifier, ringAt: ring, now: at("2026-12-20 12:00")), "closed after two hours")
        XCTAssertTrue(session.isEnergyNotificationDone(identifier: identifier, ringAt: at("2026-12-19 10:00"), now: at("2026-12-20 10:30")),
                      "yesterday's ring is not today's slot")
        try session.logEnergy(level: 3, now: at("2026-12-20 10:20"))
        XCTAssertTrue(session.isEnergyNotificationDone(identifier: identifier, ringAt: ring, now: at("2026-12-20 10:21")), "answered")
        let late = try vault([Health.checkInPath: "Energy: 23:00\n"])
        let lateIdentifier = EnergySchedule.identifier(ClockTime(hour: 23, minute: 0)!)
        XCTAssertFalse(late.isEnergyNotificationDone(identifier: lateIdentifier, ringAt: at("2026-12-20 23:00"), now: at("2026-12-21 00:30")),
                       "still open past midnight")
        let moved = try vault([Health.checkInPath: "Energy: 10:30\n"])
        XCTAssertTrue(moved.isEnergyNotificationDone(identifier: identifier, ringAt: ring, now: at("2026-12-20 10:31")), "its time left Energy:")
    }

    // MARK: The Apple Health import

    func samples(night start: String, _ end: String, deep: (String, String)? = nil) -> [SleepSample] {
        var samples = [SleepSample(start: at(start), end: at(end), stage: .inBed), SleepSample(start: at(start), end: at(end), stage: .core)]
        if let deep {
            samples.append(SleepSample(start: at(deep.0), end: at(deep.1), stage: .deep))
        }
        return samples
    }

    func logLines(_ session: VaultSession, _ month: String = "2026-12") -> [String] {
        (session.store.content("health/log/\(month).md") ?? "").split(separator: "\n").map(String.init)
    }

    func testNothingIsImportedBeforeThePersonIsAskedOrWithoutHealth() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
        let session = try vault([:])
        let now = at("2026-12-11 12:00")
        let imported1 = try await session.importHealth(from: source, now: now)
        XCTAssertEqual(imported1, 0, "not asked yet")
        session.noteHealthAsked()
        source.isAvailable = false
        let imported2 = try await session.importHealth(from: source, now: now)
        XCTAssertEqual(imported2, 0, "no Health on this device")
        XCTAssertNil(session.healthCursor)
        let without = try vault([:], routine: false)
        without.noteHealthAsked()
        source.isAvailable = true
        let imported3 = try await without.importHealth(from: source, now: now)
        XCTAssertEqual(imported3, 0, "no Routine")
    }

    func testDeniedAuthorizationIsAnEmptyImport() async throws {
        let session = try vault([:])
        session.noteHealthAsked()
        // A denied read finds nothing, exactly like a day with no data.
        let imported = try await session.importHealth(from: FakeHealthSource(), now: at("2026-12-11 12:00"))
        XCTAssertEqual(imported, 0)
        XCTAssertNil(session.store.content("health/log/2026-12.md"))
        XCTAssertTrue(session.store.pending().isEmpty)
        XCTAssertNotNil(session.healthCursor)
    }

    func testANightAcrossMidnightIsDatedByTheWakeDay() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:10", "2026-12-11 06:45", deep: ("2026-12-11 01:00", "2026-12-11 02:05"))
            // A second source recording the same night is counted once.
            + [SleepSample(start: at("2026-12-10 23:30"), end: at("2026-12-11 06:00"), stage: .asleep)]
            // An afternoon nap is a separate, shorter session the same day.
            + [SleepSample(start: at("2026-12-11 14:00"), end: at("2026-12-11 14:40"), stage: .asleep)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 18:00"))
        XCTAssertEqual(logLines(session), [
            "# Health log 2026-12",
            "- 2026-12-11 sleep 23:10–06:45 asleep 7h35 deep 1h05 core 7h35 <!--hk:sleep:2026-12-11-->",
        ])
        XCTAssertEqual(session.store.pending().first?.document.createFromTemplate, true)
    }

    func testANightIsWrittenAsItStandsAndOnlyCompletedDaysGetVitals() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
        source.dayFigures = [
            VaultDay(year: 2026, month: 12, day: 10): DayFigures(restingHeartRate: 52.4, heartRateVariability: 60.6, steps: 8421, activeKcal: 530.2),
            VaultDay(year: 2026, month: 12, day: 11): DayFigures(steps: 120),
        ]
        let session = try vault([:])
        session.noteHealthAsked()
        // The wake two minutes after the watch handed the night over.
        try await session.importHealth(from: source, now: at("2026-12-11 07:02"))
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep") }, ["- 2026-12-11 sleep 23:00–07:00 asleep 8h00 core 8h00 <!--hk:sleep:2026-12-11-->"],
                       "no wait for the night to settle")
        XCTAssertFalse(source.figureReads.last?.contains(VaultDay(year: 2026, month: 12, day: 11)) ?? true, "never today")
        XCTAssertTrue(logLines(session).contains("- 2026-12-10 vitals rhr 52 hrv 61 steps 8421 active 530kcal <!--hk:vitals:2026-12-10-->"))
        try await session.importHealth(from: source, now: at("2026-12-11 08:00"))
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep") }.count, 1, "an unchanged night is not written again")
    }

    func testTheCursorAndTheMarkersKeepARecordFromBeingWrittenTwice() async throws {
        let source = FakeHealthSource()
        source.workoutSamples = [WorkoutSample(id: "5F2C9A1B-0000-4000-8000-000000000001", activity: "Cycling", start: at("2026-12-11 07:30"), end: at("2026-12-11 08:18"), energyKcal: 410.4)]
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
        let session = try vault([:])
        session.noteHealthAsked()
        let first = at("2026-12-11 12:00")
        let imported4 = try await session.importHealth(from: source, now: first)
        XCTAssertEqual(imported4, 2)
        XCTAssertEqual(session.healthCursor, first)
        let firstRead = try XCTUnwrap(source.sleepReads.first)
        XCTAssertEqual(firstRead.0, calendar.date(byAdding: .day, value: -1, to: calendar.startOfDay(for: at("2026-11-11 12:00"))), "thirty days back, and the evening before")

        // The 10th's steps grew after it was written: a new line with the
        // same marker, which the timeline reads as the day's figures (§6.4).
        // The workout is unchanged and is not queued again.
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 9000), VaultDay(year: 2026, month: 12, day: 11): DayFigures(steps: 300)]
        let second = at("2026-12-12 09:00")
        let imported5 = try await session.importHealth(from: source, now: second)
        XCTAssertEqual(imported5, 2, "the 10th grew and the 11th is new")
        let secondRead = try XCTUnwrap(source.sleepReads.last)
        XCTAssertEqual(secondRead.0, calendar.date(byAdding: .day, value: -2, to: calendar.startOfDay(for: first)), "from the day before the cursor's, and the evening before that")
        XCTAssertEqual(logLines(session), [
            "# Health log 2026-12",
            "- 2026-12-11 workout cycling 07:30 48min 410kcal <!--hk:5F2C9A1B-0000-4000-8000-000000000001-->",
            "- 2026-12-10 vitals steps 8000 <!--hk:vitals:2026-12-10-->",
            "- 2026-12-10 vitals steps 9000 <!--hk:vitals:2026-12-10-->",
            "- 2026-12-11 vitals steps 300 <!--hk:vitals:2026-12-11-->",
        ])
        let imported6 = try await session.importHealth(from: source, now: at("2026-12-12 10:00"))
        XCTAssertEqual(imported6, 0)
    }

    func testADayIsReadForVitalsOnlyOnceItHasSettled() async throws {
        let source = FakeHealthSource()
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 6100)]
        let session = try vault([:])
        session.noteHealthAsked()
        // A check-in answered just after midnight runs the import.
        try await session.importHealth(from: source, now: at("2026-12-11 00:10"))
        XCTAssertFalse(logLines(session).contains { $0.contains("vitals:2026-12-10") }, "ended ten minutes ago")
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 9400)]
        try await session.importHealth(from: source, now: at("2026-12-11 02:10"))
        XCTAssertEqual(logLines(session).filter { $0.contains("vitals:2026-12-10") }, ["- 2026-12-10 vitals steps 9400 <!--hk:vitals:2026-12-10-->"])
    }

    func testTheStartOfANightBeforeMidnightWaitsForItsDay() async throws {
        let source = FakeHealthSource()
        // No night recorded for the 10th; in bed at 22:30, the check-in at 23:00.
        source.sleepSamples = [SleepSample(start: at("2026-12-10 22:30"), end: at("2026-12-10 22:55"), stage: .inBed),
                               SleepSample(start: at("2026-12-10 22:35"), end: at("2026-12-10 22:55"), stage: .asleep)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-10 23:00"))
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep") }, [], "may still cross midnight")

        source.sleepSamples += [SleepSample(start: at("2026-12-10 23:30"), end: at("2026-12-11 06:45"), stage: .core)]
        // The phone's clock is a minute behind the watch's.
        try await session.importHealth(from: source, now: at("2026-12-11 06:44"))
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep") }, ["- 2026-12-11 sleep 22:30–06:45 asleep 7h35 core 7h15 <!--hk:sleep:2026-12-11-->"])
        XCTAssertFalse(logLines(session).contains { $0.contains("sleep:2026-12-10") })

        // A nap on a day with no night is written an hour after it ends.
        source.sleepSamples += [SleepSample(start: at("2026-12-12 14:00"), end: at("2026-12-12 14:40"), stage: .asleep)]
        try await session.importHealth(from: source, now: at("2026-12-12 15:00"))
        XCTAssertFalse(logLines(session).contains { $0.contains("sleep:2026-12-12") })
        try await session.importHealth(from: source, now: at("2026-12-12 15:41"))
        XCTAssertTrue(logLines(session).contains("- 2026-12-12 sleep 14:00–14:40 asleep 0h40 <!--hk:sleep:2026-12-12-->"))
    }

    /// Whether one import at `now` writes a night for `day` from one session.
    func writesNight(_ start: String, _ end: String, at now: String, day: String) async throws -> Bool {
        let source = FakeHealthSource()
        source.sleepSamples = [SleepSample(start: at(start), end: at(end), stage: .asleep)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at(now))
        return logLines(session).contains { $0.contains("<!--hk:sleep:\(day)-->") }
    }

    func testOnlyASessionThatBeganAfterNoonWaitsForMidnight() async throws {
        let afterMidnight = try await writesNight("2026-12-11 00:40", "2026-12-11 07:10", at: "2026-12-11 07:12", day: "2026-12-11")
        XCTAssertTrue(afterMidnight, "a night that began after midnight, at the wake two minutes after it ended")
        let evening = try await writesNight("2026-12-10 22:30", "2026-12-10 22:55", at: "2026-12-10 23:00", day: "2026-12-10")
        XCTAssertFalse(evening, "the bedtime check-in")
        let earlySleeper = try await writesNight("2026-12-10 20:30", "2026-12-10 20:55", at: "2026-12-10 21:00", day: "2026-12-10")
        XCTAssertFalse(earlySleeper, "an early sleeper's first half hour")
        let afternoonNap = try await writesNight("2026-12-12 14:00", "2026-12-12 14:40", at: "2026-12-12 15:00", day: "2026-12-12")
        XCTAssertFalse(afternoonNap, "an afternoon nap waits an hour")
        let morningNap = try await writesNight("2026-12-12 09:00", "2026-12-12 09:40", at: "2026-12-12 09:45", day: "2026-12-12")
        XCTAssertTrue(morningNap, "a morning nap can't reach the next midnight")
        let daySleeper = try await writesNight("2026-12-12 08:00", "2026-12-12 16:00", at: "2026-12-12 16:02", day: "2026-12-12")
        XCTAssertTrue(daySleeper, "a day sleeper's day")
    }

    func testASessionEndingWellAfterTheClockIsNotWritten() async throws {
        let planned = try await writesNight("2026-12-10 23:00", "2026-12-11 07:00", at: "2026-12-10 23:05", day: "2026-12-11")
        XCTAssertFalse(planned, "a bedtime some app planned into Health")
        let watchAhead = try await writesNight("2026-12-10 23:00", "2026-12-11 07:00", at: "2026-12-11 06:58", day: "2026-12-11")
        XCTAssertTrue(watchAhead, "a watch two minutes ahead")
    }

    func testANightThatWentOnIsWrittenAgainWithTheSameMarker() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = [SleepSample(start: at("2026-12-10 23:00"), end: at("2026-12-11 02:50"), stage: .core)]
        let session = try vault([:])
        session.noteHealthAsked()
        // Written as it stands, five minutes after the watch handed it over.
        try await session.importHealth(from: source, now: at("2026-12-11 02:55"))
        source.sleepSamples.append(SleepSample(start: at("2026-12-11 03:10"), end: at("2026-12-11 07:00"), stage: .core))
        try await session.importHealth(from: source, now: at("2026-12-11 08:00"))
        XCTAssertEqual(logLines(session), [
            "# Health log 2026-12",
            "- 2026-12-11 sleep 23:00–02:50 asleep 3h50 core 3h50 <!--hk:sleep:2026-12-11-->",
            "- 2026-12-11 sleep 23:00–07:00 asleep 7h40 core 7h40 <!--hk:sleep:2026-12-11-->",
        ])
        let parsed = logLines(session).compactMap(Health.parseLogLine).filter { $0.marker == "sleep:2026-12-11" }
        XCTAssertEqual(parsed.count, 2, "the timeline takes the last line for a marker")
    }

    func testDataHealthReceivesDaysLateStillComesIn() async throws {
        let source = FakeHealthSource()
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        // A band syncs a week's nights and a workout on the 15th.
        source.sleepSamples = samples(night: "2026-12-05 23:00", "2026-12-06 07:00")
        source.workoutSamples = [WorkoutSample(id: "late-run", activity: "Running", start: at("2026-12-06 18:00"), end: at("2026-12-06 18:40"), duration: 30 * 60)]
        try await session.importHealth(from: source, now: at("2026-12-15 12:00"))
        XCTAssertTrue(logLines(session).contains("- 2026-12-06 sleep 23:00–07:00 asleep 8h00 core 8h00 <!--hk:sleep:2026-12-06-->"))
        XCTAssertTrue(logLines(session).contains("- 2026-12-06 workout running 18:00 30min <!--hk:late-run-->"), "minutes leave the pause out")
    }

    func testNightsAcrossAClockChangeAndInAnotherTimeZone() async throws {
        let source = FakeHealthSource()
        // Lisbon goes from 02:00 back to 01:00 on 2026-10-25: nine hours in bed.
        source.sleepSamples = samples(night: "2026-10-24 23:00", "2026-10-25 07:00")
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-10-25 12:00"))
        XCTAssertEqual(logLines(session, "2026-10").last, "- 2026-10-25 sleep 23:00–07:00 asleep 9h00 core 9h00 <!--hk:sleep:2026-10-25-->")

        // The same instants on a phone in New York: the night ends on the 25th
        // at 02:00 there and is dated by that wake day, in local times.
        var newYork = Calendar(identifier: .gregorian)
        newYork.timeZone = TimeZone(identifier: "America/New_York")!
        let away = try vault([:], calendar: newYork)
        away.noteHealthAsked()
        source.sleepSamples = [SleepSample(start: at("2026-12-10 23:00"), end: at("2026-12-11 07:00"), stage: .core)]
        try await away.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertEqual(logLines(away).last, "- 2026-12-11 sleep 18:00–02:00 asleep 8h00 core 8h00 <!--hk:sleep:2026-12-11-->")
    }

    func testAFlightToAnotherZoneRewritesNothing() async throws {
        let source = FakeHealthSource()
        // Woken at 04:30 in Lisbon: 23:30 the evening before in New York,
        // so there the wake day, and the marker, would be the 10th.
        source.sleepSamples = samples(night: "2026-12-10 23:10", "2026-12-11 04:30")
        source.workoutSamples = [WorkoutSample(id: "W1", activity: "Cycling", start: at("2026-12-11 07:30"), end: at("2026-12-11 08:18"))]
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
        let store = try vault([:]).store
        let lisbon = VaultSession(store: store, calendar: calendar)
        lisbon.noteHealthAsked()
        try await lisbon.importHealth(from: source, now: at("2026-12-11 12:00"))
        let queued = store.pending().count
        let written = logLines(lisbon)
        XCTAssertTrue(written.contains("- 2026-12-11 sleep 23:10–04:30 asleep 5h20 core 5h20 <!--hk:sleep:2026-12-11-->"))

        var newYork = Calendar(identifier: .gregorian)
        newYork.timeZone = TimeZone(identifier: "America/New_York")!
        let away = VaultSession(store: store, calendar: newYork)
        let imported = try await away.importHealth(from: source, now: at("2026-12-11 20:00"))
        XCTAssertEqual(imported, 0)
        XCTAssertEqual(store.pending().count, queued, "nothing queued")
        XCTAssertEqual(logLines(away), written, "records keep the clock they were written with")
    }

    func testANapThatArrivesLateDoesNotReplaceItsDaysNight() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-04 23:00", "2026-12-05 07:00")
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-05 12:00"))
        try await session.importHealth(from: source, now: at("2026-12-09 12:00"))
        // On the 10th a band hands over a nap from the 5th.
        source.sleepSamples.append(SleepSample(start: at("2026-12-05 14:00"), end: at("2026-12-05 14:40"), stage: .core))
        let imported = try await session.importHealth(from: source, now: at("2026-12-10 12:00"))
        XCTAssertEqual(imported, 0, "the night still wins its wake day, unchanged")
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep:2026-12-05") }, ["- 2026-12-05 sleep 23:00–07:00 asleep 8h00 core 8h00 <!--hk:sleep:2026-12-05-->"])
    }

    func testAWorkoutWithAZeroDurationUsesItsStartAndEnd() async throws {
        let source = FakeHealthSource()
        source.workoutSamples = [WorkoutSample(id: "app", activity: "Walking", start: at("2026-12-11 10:00"), end: at("2026-12-11 10:25"), duration: 0)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertTrue(logLines(session).contains("- 2026-12-11 workout walking 10:00 25min <!--hk:app-->"))
    }

    func testANightOfTimeInBedOnlyLeavesTheAwakeTimeOut() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = [
            SleepSample(start: at("2026-12-10 23:00"), end: at("2026-12-11 07:00"), stage: .inBed),
            SleepSample(start: at("2026-12-11 02:00"), end: at("2026-12-11 02:30"), stage: .awake),
        ]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertEqual(logLines(session).last, "- 2026-12-11 sleep 23:00–07:00 asleep 7h30 awake 0h30 <!--hk:sleep:2026-12-11-->")
    }

    func testAWorkoutStillGoingIsWrittenOnceItEnds() async throws {
        let source = FakeHealthSource()
        source.workoutSamples = [WorkoutSample(id: "ride", activity: "Cycling", start: at("2026-12-11 11:30"), end: at("2026-12-11 12:30"))]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertFalse(logLines(session).contains { $0.contains("hk:ride") })
        try await session.importHealth(from: source, now: at("2026-12-11 13:00"))
        XCTAssertTrue(logLines(session).contains("- 2026-12-11 workout cycling 11:30 60min <!--hk:ride-->"))
    }

    func testOldMarkersAreForgotten() async throws {
        let session = try vault([:])
        session.noteHealthAsked()
        session.store.setMeta(VaultSession.healthMarkersKey, #"{"vitals:2026-01-02":{"day":"2026-01-02","record":"x"},"vitals:2026-12-01":{"day":"2026-12-01","record":"y"}}"#)
        try await session.importHealth(from: FakeHealthSource(), now: at("2026-12-11 12:00"))
        XCTAssertEqual(Set(session.healthMarkers().keys), ["vitals:2026-12-01"])
    }

    func testAnImportCutShortAfterQueueingWritesNothingTwice() async throws {
        let source = FakeHealthSource()
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        let queued = session.store.pending().count
        // The app was stopped after the writes were queued and before the
        // markers and the cursor were kept.
        for key in [VaultSession.healthMarkersKey, VaultSession.healthCursorKey, VaultSession.healthSleepAnchorKey, VaultSession.healthWorkoutAnchorKey] {
            session.store.setMeta(key, nil)
        }
        try await session.importHealth(from: source, now: at("2026-12-11 12:05"))
        XCTAssertEqual(session.store.pending().count, queued, "a line already in the phone's copy is not queued again")
        XCTAssertEqual(logLines(session).filter { $0.contains("vitals:2026-12-10") }.count, 1)
    }

    func testTheCursorStaysWhenTheWritesCantBeQueued() async throws {
        let source = FakeHealthSource()
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
        let session = try vault([:])
        session.noteHealthAsked()
        session.store.setMeta("status", "lapsed")
        do {
            try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
            XCTFail("a read-only phone writes nothing")
        } catch {
            XCTAssertEqual(error as? VaultSessionError, .readOnly)
        }
        XCTAssertNil(session.healthCursor)
        session.store.setMeta("status", nil)
        let imported7 = try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertEqual(imported7, 1, "the marker was not taken by the failed run")
    }

    func testADayWithNoDataWritesNothingForIt() async throws {
        let source = FakeHealthSource()
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 9): DayFigures(), VaultDay(year: 2026, month: 12, day: 10): DayFigures(restingHeartRate: 50)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-11 12:00"))
        XCTAssertEqual(logLines(session), ["# Health log 2026-12", "- 2026-12-10 vitals rhr 50 <!--hk:vitals:2026-12-10-->"])
    }

    func testRecordsGoToTheirMonthsFile() async throws {
        let source = FakeHealthSource()
        source.dayFigures = [VaultDay(year: 2026, month: 11, day: 30): DayFigures(steps: 10), VaultDay(year: 2026, month: 12, day: 1): DayFigures(steps: 20)]
        let session = try vault([:])
        session.noteHealthAsked()
        try await session.importHealth(from: source, now: at("2026-12-02 12:00"))
        XCTAssertEqual(logLines(session, "2026-11"), ["# Health log 2026-11", "- 2026-11-30 vitals steps 10 <!--hk:vitals:2026-11-30-->"])
        XCTAssertEqual(logLines(session, "2026-12"), ["# Health log 2026-12", "- 2026-12-01 vitals steps 20 <!--hk:vitals:2026-12-01-->"])
    }

    // MARK: Ask

    // MARK: Background delivery

    /// A device's own defaults, empty, as on a fresh install.
    func freshDefaults() throws -> UserDefaults {
        let name = "thock.tests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        return defaults
    }

    @MainActor
    func testDeliveryIsOnOnlyWithTheRoutineOnAndThePersonAsked() async throws {
        let source = FakeHealthSource()
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        let without = try vault([:], routine: false)
        without.noteHealthAsked()
        await delivery.update(for: .open(without))
        XCTAssertEqual(delivery.isObserving, false, "no Routine")
        XCTAssertEqual(source.observerStops, 1, "an earlier launch's wakes are let go")

        let session = try vault([:])
        await delivery.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 0, "never asks for Health from here")
        XCTAssertEqual(source.authorizationRequests, 0)
        session.noteHealthAsked()
        source.isAvailable = false
        await delivery.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 0, "no Health on this device")
        source.isAvailable = true
        session.store.setMeta("status", "lapsed")
        await delivery.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 0, "a lapsed phone can't queue the lines")
        session.store.setMeta("status", nil)

        await delivery.update(for: .open(session))
        await delivery.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 1, "started once")
        XCTAssertEqual(source.deliveryEnables, 1)
        XCTAssertEqual(delivery.isObserving, true)
        XCTAssertTrue(source.isObserving)
    }

    @MainActor
    func testDeliveryStopsWhenTheRoutineGoesOffOrThePhoneIsUnpaired() async throws {
        let source = FakeHealthSource()
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        let session = try vault([:])
        session.noteHealthAsked()
        await delivery.update(for: .open(session))
        XCTAssertTrue(source.isObserving)

        // The desk deactivates the Routine and the phone syncs the registry.
        try session.store.applySnapshot(path: VaultConfig.configPath, version: 100,
                                        content: "schema = 1\n\n[[routines.installed]]\nid = \"health\"\nenabled = false\n", contentHash: "off", blobID: "off")
        await delivery.update(for: .open(session))
        XCTAssertFalse(source.isObserving)
        XCTAssertFalse(source.deliveryEnabled)
        XCTAssertEqual(source.observerStops, 1)
        XCTAssertEqual(delivery.isObserving, false)

        try session.store.applySnapshot(path: VaultConfig.configPath, version: 101,
                                        content: "schema = 1\n\n[[routines.installed]]\nid = \"health\"\n", contentHash: "on", blobID: "on")
        await delivery.update(for: .open(session))
        XCTAssertTrue(source.isObserving)
        await delivery.update(for: .unpaired)
        XCTAssertFalse(source.isObserving, "unpaired, or revoked at the desk")
        XCTAssertEqual(source.observerStarts, 2)
    }

    @MainActor
    func testANotebookThatDidNotOpenLeavesTheWakesAsTheyAre() async throws {
        let source = FakeHealthSource()
        let defaults = try freshDefaults()
        let session = try vault([:])
        session.noteHealthAsked()
        await HealthDelivery(source: source, defaults: defaults) {}.update(for: .open(session))
        XCTAssertTrue(source.deliveryEnabled)

        // The next launch, before the phone's first unlock: the store is
        // locked, so the notebook can't say whether the Routine is on.
        let relaunched = HealthDelivery(source: source, defaults: defaults) {}
        relaunched.resumeAtLaunch()
        await relaunched.update(for: .unknown)
        XCTAssertNil(relaunched.isObserving)
        XCTAssertEqual(source.observerStops, 0, "not turned off")
        XCTAssertTrue(source.deliveryEnabled)
        XCTAssertTrue(source.isObserving, "the queries the last launch left on run")
    }

    @MainActor
    func testALaunchStartsTheQueriesItRemembersBeforeTheNotebookOpens() async throws {
        let source = FakeHealthSource()
        let defaults = try freshDefaults()
        let fresh = HealthDelivery(source: source, defaults: defaults) {}
        fresh.resumeAtLaunch()
        XCTAssertEqual(source.observerStarts, 0, "nothing remembered on a fresh install")

        let session = try vault([:])
        session.noteHealthAsked()
        await fresh.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 1)

        // Relaunched by Health: the queries start without waiting on anything.
        let relaunched = HealthDelivery(source: source, defaults: defaults) {}
        relaunched.resumeAtLaunch()
        XCTAssertEqual(source.observerStarts, 2, "started synchronously")
        await relaunched.update(for: .open(session))
        XCTAssertEqual(source.observerStarts, 2, "confirmed, not started twice")
        XCTAssertEqual(relaunched.isObserving, true)

        // The Routine went off at the desk while the phone was closed.
        let off = try vault([:], routine: false)
        let third = HealthDelivery(source: source, defaults: defaults) {}
        third.resumeAtLaunch()
        await third.update(for: .open(off))
        XCTAssertFalse(source.isObserving, "undone once the notebook opened")
        let fourth = HealthDelivery(source: source, defaults: defaults) {}
        fourth.resumeAtLaunch()
        XCTAssertFalse(source.isObserving, "and not started at the launch after")

        // Locked after the first unlock: the stored no still reads.
        let lockedLater = HealthDelivery(source: source, defaults: defaults) {}
        lockedLater.resumeAtLaunch(protectedDataAvailable: false)
        XCTAssertFalse(source.isObserving, "locked, stored no: not started")

        // Before the first unlock the remembered answer can't be read (the
        // defaults answer as if empty): the queries start anyway, and an open
        // notebook undoes them later.
        let beforeFirstUnlock = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        beforeFirstUnlock.resumeAtLaunch(protectedDataAvailable: false)
        XCTAssertTrue(source.isObserving)
        await beforeFirstUnlock.update(for: .open(off))
        XCTAssertFalse(source.isObserving)
    }

    @MainActor
    func testUpdatesStartedTogetherStartOnceAndTheLastWins() async throws {
        let source = FakeHealthSource()
        source.enableDelay = 50_000_000
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        let session = try vault([:])
        session.noteHealthAsked()
        async let first: Void = delivery.update(for: .open(session))
        async let second: Void = delivery.update(for: .open(session))
        _ = await (first, second)
        XCTAssertEqual(source.observerStarts, 1)
        XCTAssertEqual(source.deliveryEnables, 1)

        // Unpaired while a start is still enabling: the stop isn't skipped.
        let other = HealthDelivery(source: FakeHealthSource(), defaults: try freshDefaults()) {}
        let otherSource = try XCTUnwrap(other.source as? FakeHealthSource)
        otherSource.enableDelay = 50_000_000
        let enabling = expectation(description: "the start is enabling")
        otherSource.enableStarted = { enabling.fulfill() }
        let starting = Task { await other.update(for: .open(session)) }
        await fulfillment(of: [enabling], timeout: 5)
        await other.update(for: .unpaired)
        await starting.value
        XCTAssertFalse(otherSource.isObserving)
        XCTAssertFalse(otherSource.deliveryEnabled)
        XCTAssertEqual(other.isObserving, false)
    }

    @MainActor
    func testAFailedStartIsRetriedAndAFollowingOffStillStops() async throws {
        let source = FakeHealthSource()
        source.failEnable = true
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        let session = try vault([:])
        session.noteHealthAsked()
        await delivery.update(for: .open(session))
        XCTAssertNil(delivery.isObserving, "undecided after a failure")
        source.failEnable = false
        await delivery.update(for: .open(session))
        XCTAssertEqual(delivery.isObserving, true, "retried")
        XCTAssertEqual(source.observerStarts, 1, "the queries already ran")

        source.failEnable = true
        let again = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        await again.update(for: .unpaired)
        XCTAssertEqual(again.isObserving, false)
        // The queries ran and enabling failed part way.
        await again.update(for: .open(session))
        XCTAssertNil(again.isObserving, "undecided, not still off")
        XCTAssertTrue(source.isObserving)
        await again.update(for: .unpaired)
        XCTAssertEqual(again.isObserving, false, "a half-done start is still stopped")
        XCTAssertFalse(source.isObserving)

        source.failStop = true
        let stuck = HealthDelivery(source: source, defaults: try freshDefaults()) {}
        await stuck.update(for: .unpaired)
        XCTAssertNil(stuck.isObserving)
        source.failStop = false
        await stuck.update(for: .unpaired)
        XCTAssertEqual(stuck.isObserving, false, "a failed stop is retried")
    }

    /// Delivers one wake and waits until iOS's handler was called.
    @MainActor
    func wake(_ source: FakeHealthSource, times: Int = 1) async {
        let answered = expectation(description: "the wake answered iOS")
        answered.expectedFulfillmentCount = times
        for _ in 0..<times {
            source.deliver { answered.fulfill() }
        }
        await fulfillment(of: [answered], timeout: 5)
    }

    @MainActor
    func testAWakeImportsAndAnswersIOS() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
        source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
        let session = try vault([:])
        session.noteHealthAsked()
        var synced = 0
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {
            _ = try? await session.importHealth(from: source, now: self.at("2026-12-11 07:02"))
            synced += 1
        }
        await delivery.update(for: .open(session))
        await wake(source)
        XCTAssertEqual(synced, 1)
        XCTAssertEqual(logLines(session), [
            "# Health log 2026-12",
            "- 2026-12-11 sleep 23:00–07:00 asleep 8h00 core 8h00 <!--hk:sleep:2026-12-11-->",
            "- 2026-12-10 vitals steps 8000 <!--hk:vitals:2026-12-10-->",
        ])
    }

    @MainActor
    func testAWakeWithHealthDeniedAnswersAndWritesNothing() async throws {
        let source = FakeHealthSource()
        let session = try vault([:])
        session.noteHealthAsked()
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {
            _ = try? await session.importHealth(from: source, now: self.at("2026-12-11 08:00"))
        }
        await delivery.update(for: .open(session))
        // A denied read finds nothing, as HealthKit answers it.
        await wake(source)
        XCTAssertTrue(session.store.pending().isEmpty)
        XCTAssertNil(session.store.content("health/log/2026-12.md"))
    }

    func testAnImportThatFailsMovesNothing() async throws {
        for read in [FakeHealthSource.Read.sleepAdded, .figures] {
            let source = FakeHealthSource()
            source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
            source.dayFigures = [VaultDay(year: 2026, month: 12, day: 10): DayFigures(steps: 8000)]
            let session = try vault([:])
            session.noteHealthAsked()
            source.failing = [read]
            do {
                try await session.importHealth(from: source, now: at("2026-12-11 08:00"))
                XCTFail("the read failed: \(read)")
            } catch {
                XCTAssertTrue(error is FakeHealthSource.Locked)
            }
            XCTAssertTrue(session.store.pending().isEmpty, "\(read)")
            for key in [VaultSession.healthCursorKey, VaultSession.healthMarkersKey, VaultSession.healthSleepAnchorKey,
                        VaultSession.healthWorkoutAnchorKey, VaultSession.healthAnchorSinceKey] {
                XCTAssertNil(session.store.meta(key), "\(read): \(key)")
            }
        }
    }

    @MainActor
    func testAWakeWhileThePhoneIsLockedWritesNothingAndTheNextWakeWritesOnce() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
        let session = try vault([:])
        session.noteHealthAsked()
        var now = at("2026-12-11 07:02")
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {
            _ = try? await session.importHealth(from: source, now: now)
        }
        await delivery.update(for: .open(session))
        source.failing = [.sleep]
        await wake(source)
        XCTAssertTrue(session.store.pending().isEmpty, "answered, nothing written")
        XCTAssertNil(session.healthCursor)

        source.failing = []
        now = at("2026-12-11 07:40")
        await wake(source, times: 2)
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep:2026-12-11") }.count, 1)
    }

    @MainActor
    func testTwoWakesTogetherWriteOnce() async throws {
        let source = FakeHealthSource()
        source.sleepSamples = samples(night: "2026-12-10 23:00", "2026-12-11 07:00")
        let session = try vault([:])
        session.noteHealthAsked()
        var running = 0
        var overlapped = false
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults()) {
            running += 1
            overlapped = overlapped || running > 1
            _ = try? await session.importHealth(from: source, now: self.at("2026-12-11 08:00"))
            running -= 1
        }
        await delivery.update(for: .open(session))
        // Sleep and workouts are watched apart, so one night can wake twice.
        await wake(source, times: 2)
        XCTAssertFalse(overlapped, "one wake at a time")
        XCTAssertEqual(session.store.pending().count, 1)
        XCTAssertEqual(logLines(session).filter { $0.contains("sleep:2026-12-11") }.count, 1)
    }

    @MainActor
    func testAWakeThatRunsLongAnswersIOSAtTheDeadlineOnce() async throws {
        let source = FakeHealthSource()
        let session = try vault([:])
        session.noteHealthAsked()
        var finished = false
        let delivery = HealthDelivery(source: source, defaults: try freshDefaults(), answerWithin: 0.05) {
            try? await Task.sleep(nanoseconds: 500_000_000)
            finished = true
        }
        await delivery.update(for: .open(session))
        // Over-fulfilling the expectation fails the test: answered once.
        await wake(source)
        XCTAssertFalse(finished, "answered before the work ended")
        try await Task.sleep(nanoseconds: 700_000_000)
        XCTAssertTrue(finished, "the work went on")
    }

    func testAskReadsTheConventionsWhenTheRoutineIsThere() throws {
        let conventions = "# Health: how to read and reason\n\nStart with `health/timeline/`.\n"
        let with = AskPrompt.system(session: try vault([Health.conventionsPath: conventions]))
        XCTAssertTrue(with.contains("## The Health Routine"))
        XCTAssertTrue(with.contains("Start with `health/timeline/`."))
        let without = AskPrompt.system(session: try vault([Health.conventionsPath: conventions], routine: false))
        XCTAssertFalse(without.contains("Start with `health/timeline/`."), "a Routine removed from the vault leaves its file behind")
    }
}
