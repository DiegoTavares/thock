import LocalAuthentication
import SwiftUI
import ThockKit
import UIKit
import UserNotifications
import WidgetKit

enum Appearance: String, CaseIterable, Identifiable {
    case dark
    case light
    case system

    var id: String { rawValue }

    var title: String {
        switch self {
        case .dark: return "Dark"
        case .light: return "Light"
        case .system: return "Match iPhone"
        }
    }

    var scheme: ColorScheme? {
        switch self {
        case .dark: return .dark
        case .light: return .light
        case .system: return nil
        }
    }
}

enum AppSheet: Identifiable, Equatable {
    case capture(entry: String, preset: CaptureDestination?)
    case clip
    case ask
    case receipts
    case you
    case calendar
    /// The bedtime check-in for a day (V59 §11.2), on its second step after
    /// the notification's *Nothing unusual*.
    case healthCheckIn(day: VaultDay, stepTwo: Bool)
    /// The energy picker (V63 §10): five levels, one tap writes.
    case energy

    // The id stays put while the sheet's own state moves, so a restore of
    // the sheet that is already up updates it instead of presenting again.
    var id: String {
        switch self {
        case .capture(let entry, _): return "capture-\(entry)"
        case .clip: return "clip"
        case .ask: return "ask"
        case .receipts: return "receipts"
        case .you: return "you"
        case .calendar: return "calendar"
        case .healthCheckIn: return "health"
        case .energy: return "energy"
        }
    }

    /// Whether the sheet shows what the vault holds, so it stays behind the
    /// lock. A capture or a clip shows only what the person types.
    var readsVault: Bool {
        switch self {
        case .capture, .clip, .energy: return false
        default: return true
        }
    }
}

/// What the open editor needs to come back to exactly (V46 §5.3), handed
/// over by the sheet on the way to the background.
struct LiveEditor {
    var line: Int?
    var cursor: Int?
    var draft: ResumePoint.Draft?
}

struct Toast: Equatable, Identifiable {
    let id = UUID()
    var text: String
    /// The button's title; `Undo` unless the toast offers something else.
    var action = "Undo"
    var undo: (() -> Void)?

    static func == (left: Toast, right: Toast) -> Bool {
        left.id == right.id
    }
}

@MainActor
@Observable
final class AppModel {
    enum Phase {
        case loading
        case welcome
        case ready
    }

    var phase: Phase = .loading
    /// Bumped whenever the store changes, so screens re-read it.
    var revision = 0
    var syncState: SyncState = .notConnected
    var diagnostics = SyncDiagnostics()
    var sheet: AppSheet? {
        didSet { updateCover() }
    }
    var toast: Toast?
    /// The day or week editor has the keyboard: the dock steps aside for
    /// its bar (V64 §3).
    var isEditingNote = false
    /// *Set a time* or *Remind me* for a line of the open note.
    var lineSheet: LineSheet?
    var isUnlocked = false {
        didSet { updateCover() }
    }
    /// The scene is not frontmost: the app switcher, a system prompt, or on
    /// the way to the background.
    var isInactive = false {
        didSet { updateCover() }
    }
    var selectedDay: VaultDay = .today()
    var selectedWeek: VaultWeek = .current()
    /// Where the canvases' pages are centred. Only a jump moves them, never
    /// a swipe, so the pages hold still while one is under the finger.
    private(set) var dayPagesAnchor: VaultDay = .today()
    private(set) var weekPagesAnchor: VaultWeek = .current()
    /// The week canvas takes the day canvas's slot (V37 §5, N1).
    var showingWeek = false
    /// The backlog is a canvas over the pager, never a sheet (V38 §4).
    var showingBacklog = false
    /// So is the Reminders screen (V45 §10.4).
    var showingReminders = false
    /// A notification was tapped before the app had greeted its person; the
    /// greeting opens Reminders instead of Today's pager.
    @ObservationIgnored private var remindersRequested = false
    var pairingError: String?
    var isPairing = false
    var deskAwake = true
    var appearance: Appearance {
        didSet { ThockEnvironment.defaults.set(appearance.rawValue, forKey: "appearance") }
    }

    /// Today's questions and answers (V35 §5.5).
    private(set) var askTurns: [AskTurn] = []
    /// The turn being answered, and the one line that says what the agent
    /// is doing about it.
    private(set) var askingTurn: Int64?
    private(set) var askActivity = ""
    private(set) var askRunningLow = false
    @ObservationIgnored private var askTask: Task<Void, Never>?
    @ObservationIgnored private var askGrace = UIBackgroundTaskIdentifier.invalid

    private(set) var store: VaultStore?
    private var engine: SyncEngine?
    private var world: LocalWorld?
    private let secrets = KeychainSecretStore()
    private var observers: [NSObjectProtocol] = []
    private var toastTask: Task<Void, Never>?
    private var pendingBacklogRemoval: BacklogTask?
    private var pendingInboxGesture: (path: String, gesture: InboxGesture)?
    private var isAuthenticating = false
    /// Set on launch and on every return from the background.
    private var needsGreeting = true
    /// What to open once the person is in, with the check-in day a
    /// notification asked for, when it asked for one.
    @ObservationIgnored private var entryAfterUnlock: (entry: EntryPoint, day: VaultDay?)?
    /// Set by the open editor: commits what it holds and says where it is,
    /// so leaving the app loses nothing (V46 §5.3).
    @ObservationIgnored private var leaving: (() -> LiveEditor)?
    @ObservationIgnored private var leavingOwner: UUID?
    /// What a restored capture starts from, taken once by the sheet.
    @ObservationIgnored private var restoredDraft: ResumePoint.Draft?
    /// The address iOS gave this launch for the service's silent push, kept
    /// so a connection made later carries it.
    @ObservationIgnored private var pushToken: String?

    init() {
        appearance = ThockEnvironment.defaults.string(forKey: "appearance").flatMap(Appearance.init(rawValue:)) ?? .dark
    }

    var session: VaultSession? {
        store.map { VaultSession(store: $0) }
    }

    var isPractice: Bool {
        store?.meta("backend") == SimulatedDesk.backendName
    }

    var isReadOnly: Bool {
        _ = revision
        return store?.isReadOnly ?? false
    }

    var waitingForDesk: Int {
        _ = revision
        return store?.waitingForDeskCount ?? 0
    }

    // MARK: Launch

    @ObservationIgnored private var bootTask: Task<Void, Never>?

    /// Opens the notebook once. The scene and a notification's answer can
    /// both ask while the first opening is still connecting; they share it.
    func boot() async {
        if bootTask == nil {
            bootTask = Task { await self.openNotebook() }
        }
        await bootTask?.value
    }

    private func openNotebook() async {
        guard phase == .loading else { return }
        do {
            let store = try ThockEnvironment.openStore()
            self.store = store
            observers.append(NotificationCenter.default.addObserver(forName: VaultStore.didChange, object: store, queue: .main) { [weak self] _ in
                Task { @MainActor in self?.storeChanged() }
            })
            observers.append(NotificationCenter.default.addObserver(forName: SyncEngine.stateDidChange, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor in await self?.refreshSyncState() }
            })
            observers.append(NotificationCenter.default.addObserver(forName: SyncEngine.writeRefused, object: nil, queue: .main) { [weak self] note in
                let path = note.object as? String ?? "a note"
                Task { @MainActor in self?.show("A change to \(path) couldn't be sent and was dropped.") }
            })
            observers.append(NotificationCenter.default.addObserver(forName: .thockEntryPoint, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor in self?.takePendingEntry() }
            })
            if store.isConnected {
                try await connect(store: store)
                phase = .ready
                scheduleReminderRefresh()
            } else {
                phase = .welcome
            }
        } catch {
            if self.store == nil, UIApplication.shared.applicationState == .background {
                // Locked before the phone's first unlock, at a background
                // launch (a push, a Health wake): the next `boot` tries
                // again, so opening Thock later doesn't find this failure.
                bootTask = nil
                return
            }
            pairingError = "Thock could not open its notebook on this phone."
            phase = .welcome
        }
        // Launched in the background to answer a notification, there is no
        // one to greet; the scene does it when the app comes forward.
        if UIApplication.shared.applicationState != .background {
            becameActive()
        }
        await applyLaunchArguments()
    }

    private func connect(store: VaultStore) async throws {
        let transport: SyncTransport
        if store.meta("backend") == SimulatedDesk.backendName {
            let world = LocalWorld(url: ThockEnvironment.practiceWorldURL)
            self.world = world
            try await world.start()
            deskAwake = await world.desk.isAwake
            transport = world.backend
        } else if let base = store.meta("backend").flatMap(URL.init(string:)) {
            transport = HTTPTransport(base: base, appVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.1")
        } else {
            throw PairingError.badLink
        }
        let engine = SyncEngine(store: store, transport: transport, secrets: secrets)
        await install(engine)
        if !isPractice, let pushToken {
            // Not awaited: the opening is on the way to Health's observers
            // at a background launch, and must not wait on the network.
            Task {
                await engine.updatePushToken(pushToken)
                await refreshSyncState()
            }
        }
        await refreshSyncState()
    }

    /// The only place `engine` changes. The previous engine's feed loop is
    /// stopped first: left running, it would keep syncing over its old
    /// transport while reading the new pairing's Keychain secrets.
    private func install(_ newEngine: SyncEngine?) async {
        await engine?.stop(endingRound: true)
        engine = newEngine
        await newEngine?.start()
    }

    private func storeChanged() {
        revision += 1
        scheduleWidgetReload()
        scheduleWatchSnapshot()
        scheduleReminderRefresh()
        // A write just landed locally; send it on without waiting for the
        // feed. A change the pull itself stored has nothing to send, and a
        // round for it would be requests spent on nothing.
        if store?.hasUnsentWrites == true {
            Task { await engine?.sync() }
        }
    }

    @ObservationIgnored private var widgetReload: Task<Void, Never>?

    /// A first pull changes hundreds of notes one by one, and each reload
    /// spends the widgets' daily budget, so a burst becomes one reload.
    private func scheduleWidgetReload() {
        widgetReload?.cancel()
        widgetReload = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard !Task.isCancelled else { return }
            WidgetCenter.shared.reloadAllTimelines()
            widgetReload = nil
        }
    }

    @ObservationIgnored private var watchSnapshot: Task<Void, Never>?

    /// The watch's reading of the days (V48 §6.2), coalesced like the
    /// widgets' reload: a first pull is one send, not hundreds.
    func scheduleWatchSnapshot() {
        watchSnapshot?.cancel()
        watchSnapshot = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard !Task.isCancelled, PhoneWatchLink.shared.canSend else { return }
            // Before the notebook is open (launched in the background) there
            // is nothing to say: the watch keeps what it has. A notebook that
            // is open but unpaired says so through `watchSnapshot`.
            guard let session else { return }
            PhoneWatchLink.shared.send(session.watchSnapshot(chip: chip(for: Self.watchEntry)))
        }
    }

    /// Sends the watch its snapshot and reloads the widgets now, rather than
    /// after the debounce: a background wake can be suspended before that
    /// fires (V50 F4). A cold launch's watch session may still be
    /// activating, so it is given two seconds.
    private func flushWatchSnapshot() async {
        watchSnapshot?.cancel()
        if let pending = widgetReload {
            pending.cancel()
            widgetReload = nil
            WidgetCenter.shared.reloadAllTimelines()
        }
        guard let session else { return }
        let snapshot = session.watchSnapshot(chip: chip(for: Self.watchEntry))
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains("-thock-watch-script") {
            // What the smoke script reads: a simulator has no watch to send to.
            do {
                try WatchMessage.snapshot(snapshot).encoded().write(to: URL(fileURLWithPath: NSTemporaryDirectory() + "watch-snapshot.json"), options: .atomic)
            } catch {
                NSLog("Thock could not dump the watch snapshot: \(error)")
            }
        }
        #endif
        guard await PhoneWatchLink.shared.waitForActivation(seconds: 2) else {
            NSLog("Thock gave up waiting for the watch session; the watch gets its snapshot on the next change")
            return
        }
        // Restamped even when nothing changed, or a watch that asked for a
        // refresh keeps a reading it thinks is stale and asks again.
        PhoneWatchLink.shared.send(snapshot, restamp: true)
    }

    private func refreshSyncState() async {
        // Going read-only, or back, changes what the watch offers too.
        scheduleWatchSnapshot()
        guard let engine else {
            syncState = .notConnected
            return
        }
        syncState = await engine.state
        diagnostics = await engine.diagnostics
        // Going read-only, or back, changes what every screen offers.
        revision += 1
        // So does it Health's wakes, and so does a revocation at the desk.
        await updateHealthDelivery()
    }

    // MARK: Connecting

    /// Pairs from the link in the desk's QR, scanned or pasted.
    func pair(text: String) async {
        guard let store, let link = PairingLink(text) else {
            pairingError = "That isn't a Thock code. Scan the one your desk is showing."
            return
        }
        isPairing = true
        pairingError = nil
        defer { isPairing = false }
        // Pairing rewrites the store and the Keychain, so the current engine
        // is set aside (no feed, no nudges from store changes) until it is
        // replaced or, if pairing fails, put back.
        let previous = engine
        await install(nil)
        do {
            guard let base = URL(string: link.backend), base.scheme != nil else { throw PairingError.badLink }
            let transport = HTTPTransport(base: base)
            let engine = SyncEngine(store: store, transport: transport, secrets: secrets)
            try await engine.pair(link: link, deviceName: UIDevice.current.name, apnsToken: pushToken)
            await install(engine)
            await finishConnecting()
        } catch {
            await install(previous)
            pairingError = Self.sentence(for: error)
        }
    }

    /// The practice notebook: a sample vault with a simulated desk behind it,
    /// all on this phone.
    func startPractice() async {
        guard let store else { return }
        isPairing = true
        pairingError = nil
        defer { isPairing = false }
        let previous = engine
        await install(nil)
        do {
            try? FileManager.default.removeItem(at: ThockEnvironment.practiceWorldURL)
            let world = LocalWorld(url: ThockEnvironment.practiceWorldURL)
            try await world.start()
            let engine = SyncEngine(store: store, transport: world.backend, secrets: secrets)
            try await engine.pair(link: try await world.desk.pairingLink(), deviceName: UIDevice.current.name)
            for capture in SampleVault.make().captures {
                store.addCapture(capture)
            }
            self.world = world
            deskAwake = true
            await install(engine)
            await finishConnecting()
        } catch {
            await install(previous)
            pairingError = Self.sentence(for: error)
        }
    }

    // MARK: Reminders ringing (V45 §10.5)

    @ObservationIgnored private var reminderRefresh: Task<Void, Never>?
    /// Whether this phone may ring, once anything has asked.
    private(set) var notificationsDenied = false

    /// Hands iOS the soonest reminders again. A burst of store changes is
    /// one refresh.
    func scheduleReminderRefresh() {
        reminderRefresh?.cancel()
        reminderRefresh = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 400_000_000)
            guard !Task.isCancelled, phase == .ready, let session else { return }
            AppDelegate.notifier.registerCategories(session.config.reminders)
            await refreshAlerts()
        }
    }

    /// Hands iOS the alerts the phone's copy holds now, and takes back
    /// delivered ones for reminders since closed or moved.
    private func refreshAlerts() async {
        guard let session else { return }
        await AppDelegate.notifier.refresh(alerts: session.reminderAlerts(), open: session.openReminderIdentifiers(), health: session.healthAlert(),
                                           energy: session.energyAlerts(),
                                           checkInDone: { session.isCheckInNotificationDone(ringAt: $0) },
                                           energyDone: { session.isEnergyNotificationDone(identifier: $0, ringAt: $1) })
        // Health's wakes follow the Routine, as its notification does.
        await updateHealthDelivery()
        await askToRingForCheckIn()
    }

    @ObservationIgnored private var askedToRingForCheckIn = false

    /// The first time the Health Routine is on the phone with a bedtime or
    /// an energy time, the phone asks to ring (V59 §11.1, V63 §10), as the
    /// Reminder chip does; never at first launch, and never from the
    /// background.
    private func askToRingForCheckIn() async {
        guard !askedToRingForCheckIn, UIApplication.shared.applicationState == .active, let session,
              session.healthAlert() != nil || !session.energyAlerts().isEmpty
        else { return }
        askedToRingForCheckIn = true
        await askToRing()
    }

    /// Asked the first time the Reminder chip or Remind me… is used, never
    /// at launch. Denied, reminders still save and list.
    func askToRing() async {
        let notifier = AppDelegate.notifier
        switch await notifier.authorization() {
        case .notDetermined:
            notificationsDenied = !(await notifier.requestAuthorization())
        case .denied:
            notificationsDenied = true
        default:
            notificationsDenied = false
        }
        scheduleReminderRefresh()
    }

    /// A notification's answer, which may have launched the app in the
    /// background: one write on the home line, then a round to send it. An
    /// answer to a ring the reminder has moved on from (rescheduled, closed,
    /// answered at the desk) writes nothing and opens Reminders instead.
    func answer(_ answer: ReminderAnswer, reminderID: String, due: ReminderDue?) async {
        await boot()
        guard phase == .ready else { return }
        var wrote = false
        guard perform({ wrote = try $0.answer(answer, reminderID: reminderID, due: due) }) else { return }
        guard wrote else {
            openRemindersFromNotification()
            return
        }
        // The answered ring and the reminder's other alerts change now, not
        // after the round below, which may never finish in the background.
        await refreshAlerts()
        await syncInBackground()
    }

    // MARK: The bedtime check-in (V59 §11)

    /// The notification's *Nothing unusual*, which may have launched the app
    /// in the background: the section with no `Had:` for the day the
    /// notification rang for, then the Health import and one round, all
    /// inside one background task, as a reminder's answer is.
    func answerCheckInNothingUnusual(ringAt: Date) async {
        await withBackgroundTime {
            await boot()
            await writeNothingUnusual(ringAt: ringAt)
        }
    }

    /// `answerCheckInNothingUnusual` once the notebook is open. The launch
    /// arguments run inside the opening, so the smoke script calls this
    /// directly. A day that already has a check-in keeps it.
    private func writeNothingUnusual(ringAt: Date) async {
        guard phase == .ready else { return }
        guard perform({ try $0.answerNothingUnusual(ringAt: ringAt) }) else { return }
        await refreshAlerts()
        await importHealth()
        await syncInBackground()
    }

    /// Time to finish from a background launch: iOS suspends the app when
    /// the notification's handler returns unless a task holds it.
    private func withBackgroundTime(_ work: () async -> Void) async {
        var grace = UIBackgroundTaskIdentifier.invalid
        grace = UIApplication.shared.beginBackgroundTask {
            UIApplication.shared.endBackgroundTask(grace)
            grace = .invalid
        }
        await work()
        if grace != .invalid {
            UIApplication.shared.endBackgroundTask(grace)
        }
    }

    /// *Something…*, or a tap on the notification: the sheet for the day it
    /// rang for, once the app has greeted its person.
    func openCheckInFromNotification(ringAt: Date) async {
        await boot()
        EntryPoint.leave(.healthCheckIn, day: session?.checkInDay(now: ringAt))
        if phase == .ready, !needsGreeting {
            takePendingEntry()
        }
    }

    /// The sheet for today's check-in (the evening before, before 04:00),
    /// or for the missed day the Today row offers.
    func openCheckIn(day: VaultDay? = nil, stepTwo: Bool = false) {
        guard phase == .ready, let session, session.hasHealthRoutine else {
            show("The Health Routine isn't on this phone. Turn it on at your desk.", action: "")
            return
        }
        sheet = .healthCheckIn(day: day ?? session.checkInDay(), stepTwo: stepTwo)
    }

    /// A check-in was saved from the sheet: Health comes in, the round runs.
    func checkInSaved() {
        Task {
            await importHealth()
            await syncInBackground()
        }
    }

    /// After a *Nothing unusual* from the notification, the next time the
    /// app is opened asks what was had and taken, once.
    private func offerStepTwo() {
        guard sheet == nil, let day = session?.takeStepTwoOffer() else { return }
        openCheckIn(day: day, stepTwo: true)
    }

    // MARK: Energy (V63 §10)

    /// A level from the energy notification, which may have launched the
    /// app in the background: the reading stamped with the tap, then one
    /// round, inside one background task, as a reminder's answer is. No
    /// Health import.
    func answerEnergy(level: Int) async {
        await withBackgroundTime {
            await boot()
            await writeEnergy(level: level)
        }
    }

    /// `answerEnergy` once the notebook is open; the smoke script calls it
    /// directly.
    private func writeEnergy(level: Int) async {
        guard phase == .ready, Health.energyLevels.contains(level) else { return }
        guard perform({ try $0.logEnergy(level: level) }) else { return }
        await refreshAlerts()
        await syncInBackground()
    }

    /// A tap on the energy notification: the picker, once the app has
    /// greeted its person.
    func openEnergyFromNotification() async {
        await boot()
        EntryPoint.leave(.energy)
        if phase == .ready, !needsGreeting {
            takePendingEntry()
        }
    }

    func openEnergyPicker() {
        guard phase == .ready, let session, session.hasHealthRoutine else {
            show(HealthRoutineMissing().description, action: "")
            return
        }
        sheet = .energy
    }

    /// A level from the picker or the Today row. The write's round starts
    /// from the store change, as any in-app write's does.
    @discardableResult
    func logEnergy(level: Int) -> Bool {
        guard perform({ try $0.logEnergy(level: level) }) else { return false }
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        return true
    }

    static let health = HealthKitSource()

    /// Health's background delivery (V59 §11.3): iOS wakes the app when
    /// Health receives a night or a workout.
    static let healthDelivery = HealthDelivery(source: health, defaults: ThockEnvironment.defaults) {
        await AppDelegate.model.healthWoke()
    }

    /// At every launch, in the foreground or the background, after
    /// `resumeAtLaunch` started the queries the last launch left on: the
    /// notebook opens (no network on the way) and confirms or undoes that,
    /// under background time.
    func startHealthDelivery() async {
        await withBackgroundTime {
            if phase == .loading {
                await boot()
            }
            await updateHealthDelivery()
            // Opening the notebook took the feed, which a background launch
            // with nothing else to do would leave open (SyncEngine.start).
            if UIApplication.shared.applicationState == .background {
                await engine?.stop()
            }
        }
    }

    /// What Health's wakes are decided from. A notebook that didn't open
    /// (locked before the first unlock) decides nothing: turning the wakes
    /// off then would leave them off until Thock is next opened.
    private var healthNotebook: HealthDelivery.Notebook {
        guard let store else { return .unknown }
        if !store.isConnected || syncState == .disconnected {
            return .unpaired
        }
        guard phase == .ready, let session else { return .unknown }
        return .open(session)
    }

    private func updateHealthDelivery() async {
        await Self.healthDelivery.update(for: healthNotebook)
    }

    /// A wake from Health, which may have launched the app in the
    /// background: the import, then one round if there is something to
    /// send, inside one background task, as a notification's answer is (V50
    /// §6.2). The two observers each call once when they start, so a wake
    /// that finds nothing new spends no round. Never asks for anything.
    func healthWoke() async {
        await withBackgroundTime {
            if phase == .loading {
                await boot()
            }
            let queued = await importHealth()
            if queued > 0 || store?.hasUnsentWrites == true {
                await syncInBackground()
            } else if UIApplication.shared.applicationState == .background {
                await engine?.stop()
            }
        }
    }

    /// Whether this phone can read Apple Health at all, and whether the
    /// person has been through iOS's Health sheet from Thock.
    var healthAvailable: Bool { Self.health.isAvailable }

    var healthAsked: Bool {
        _ = revision
        return session?.hasAskedForHealth ?? false
    }

    /// Reads Apple Health since the last time (V59 §11.3). Denied or
    /// unavailable reads find nothing; nothing here is the person's to fix,
    /// so a failure is logged, not shown.
    /// Imports run one after another: a return from Face ID and an answer
    /// can both ask while one is reading.
    @ObservationIgnored private var importing: Task<Int, Never>?

    /// Returns the number of lines queued.
    @discardableResult
    func importHealth() async -> Int {
        let previous = importing
        let task = Task { @MainActor in
            _ = await previous?.value
            guard phase == .ready, let session, !isReadOnly else { return 0 }
            do {
                return try await session.importHealth(from: Self.health)
            } catch {
                NSLog("Thock could not import from Health: %@", String(describing: error))
                return 0
            }
        }
        importing = task
        return await task.value
    }

    /// The footer of the check-in sheet and the You screen: iOS's Health
    /// sheet, once; then the first import. Only a request iOS answered
    /// counts as asked; a failure is returned in a sentence and the button
    /// stays.
    func connectHealth() async -> String? {
        guard let session else { return nil }
        do {
            try await Self.health.requestAuthorization()
        } catch {
            NSLog("Thock could not ask for Health: %@", String(describing: error))
            return "Health didn't open from Thock. Try again, or check that Health is set up on this iPhone."
        }
        session.noteHealthAsked()
        revision += 1
        await importHealth()
        await updateHealthDelivery()
        return nil
    }

    /// Every wake that may come while the app is in the background ends
    /// here: a silent push, a watch request or refresh, a notification's
    /// answer (V50 §6.2). One round under a background task, then the feed
    /// is let go if the app is still there, and the alerts, the watch and
    /// the widgets hear of what landed before iOS suspends the app. Returns
    /// whether the round pulled anything.
    @discardableResult
    func syncInBackground() async -> Bool {
        var grace = UIBackgroundTaskIdentifier.invalid
        grace = UIApplication.shared.beginBackgroundTask {
            UIApplication.shared.endBackgroundTask(grace)
            grace = .invalid
        }
        defer {
            if grace != .invalid {
                UIApplication.shared.endBackgroundTask(grace)
            }
        }
        // Not awaited once open: the launch arguments run inside the opening.
        if phase == .loading {
            await boot()
        }
        guard phase == .ready, let engine, let store else { return false }
        let cursor = store.cursor
        // Joins a round the opening already started, and waits for it.
        await engine.sync()
        let pulled = store.cursor != cursor
        // Opening the notebook took the feed, which only the foreground
        // holds (SyncEngine.start).
        if UIApplication.shared.applicationState == .background {
            await engine.stop()
        }
        await refreshAlerts()
        await flushWatchSnapshot()
        return pulled
    }

    // MARK: Push (V50 §6.2)

    /// iOS handed this launch its push token. Practice notebooks have no
    /// service to give it to.
    func received(pushToken token: String) {
        pushToken = token
        guard !isPractice, let engine else { return }
        Task {
            await engine.updatePushToken(token)
            await refreshSyncState()
        }
    }

    // MARK: The watch (V48 §6.4)

    /// The entry a watch capture remembers its chip under, apart from the
    /// phone's own.
    static let watchEntry = "watch"

    /// A request from the watch, which may have launched the app in the
    /// background. The write runs on the session directly rather than
    /// through `perform`, so a failure becomes the answer's words instead
    /// of a toast nobody sees. The round that sends it starts after the
    /// answer, which the watch waits for.
    func receive(_ request: WatchMessage) async -> WatchMessage? {
        await boot()
        return await answer(watch: request)
    }

    /// `receive` once the notebook is open. The launch arguments run inside
    /// the opening, so the smoke script calls this directly.
    private func answer(watch request: WatchMessage) async -> WatchMessage? {
        if case .refresh(let refresh) = request {
            // The fresh snapshot travels by application context, as every
            // one does; the answer only ends the watch's wait (V50 §6.3).
            await syncInBackground()
            return .ack(WatchAck(id: refresh.id, outcome: .saved))
        }
        guard phase == .ready, let session else {
            return request.requestID.map { .ack(WatchAck(id: $0, outcome: .refused, message: VaultSession.notReadyMessage)) }
        }
        let (answer, wrote) = session.handle(request)
        guard wrote else { return answer }
        if case .capture(let capture) = request {
            remember(chip: capture.destination, for: Self.watchEntry)
            if capture.destination == .reminder {
                // Rings even if the round below never finishes.
                await refreshAlerts()
            }
        }
        Task { await syncInBackground() }
        return answer
    }

    private func finishConnecting() async {
        goToToday()
        isUnlocked = true
        needsGreeting = false
        phase = .ready
        scheduleReminderRefresh()
        await refreshSyncState()
    }

    func disconnect() async {
        await AppDelegate.notifier.clear()
        await Self.healthDelivery.update(for: .unpaired)
        askTask?.cancel()
        askTurns = []
        await engine?.disconnect()
        await install(nil)
        world?.reset()
        world = nil
        sheet = nil
        phase = .welcome
        await refreshSyncState()
    }

    static func sentence(for error: Error) -> String {
        switch error {
        case PairingError.keyMismatch: return "That code didn't work. Try again."
        case PairingError.badLink: return "That isn't a Thock code. Scan the one your desk is showing."
        case PairingError.refused(let sentence): return sentence
        case let api as APIError: return api.error
        default: return "Thock couldn't reach your desk's copy. Check your connection and try again."
        }
    }

    // MARK: Trust

    /// Reading anything from the vault needs the phone's owner; capture does
    /// not (V33 §4.6). A phone with no passcode has nothing to ask, and the
    /// practice notebook holds nothing of the person's to protect.
    func unlock() async {
        guard !isUnlocked, !isAuthenticating else { return }
        isAuthenticating = true
        isUnlocked = await ownerIsPresent()
        isAuthenticating = false
        if isUnlocked, let pending = entryAfterUnlock {
            entryAfterUnlock = nil
            open(pending.entry, day: pending.day)
        }
        if isUnlocked {
            offerStepTwo()
        }
    }

    private func ownerIsPresent() async -> Bool {
        if isPractice, !ProcessInfo.processInfo.arguments.contains("-thock-gate") {
            return true
        }
        let context = LAContext()
        var failure: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &failure) else { return true }
        return (try? await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "Show your notes")) ?? false
    }

    func becameActive() {
        guard phase == .ready else { return }
        revision += 1
        scheduleReminderRefresh()
        session?.noteHealthRoutineSeen()
        Task { await importHealth() }
        if let text = toastForLater {
            toastForLater = nil
            show(text, action: "")
        }
        // A new day draws without a store change.
        scheduleWatchSnapshot()
        // Reopens the feed the background let go of, starting with a round;
        // back from inactive with the feed still held, the round alone.
        Task { await engine?.start() }
        guard needsGreeting else { return }
        needsGreeting = false
        let taken = EntryPoint.take()
        let entry = taken?.entry
        let point = takeResumePoint()
        // Anywhere but today's canvas comes back as it was left (V46 §5.2);
        // a widget, a shortcut or a link asks for something else instead.
        if entry == nil, !remindersRequested, let point, !point.isHome {
            resume(point)
            if point.needsUnlock || isPractice {
                Task { await unlock() }
            }
            return
        }
        // Every launch is today (V33 §5, H1); so is every return from it.
        goToToday()
        if entry != .idea, case .capture(let kind, _)? = point?.sheet, let draft = point?.draft,
           sheet?.id != AppSheet.capture(entry: kind, preset: nil).id {
            // Something else was asked for and the capture is no longer up
            // to come back to: it is kept the way leaving the app kept one
            // before V46, saved where it was going.
            saveDraftedCapture(draft, entry: kind)
        }
        if case .capture(let kind, _)? = point?.sheet, entry == .idea {
            // The capture that was open when the app left is the one a
            // capture shortcut opens again, with what it held.
            if sheet?.id != AppSheet.capture(entry: kind, preset: nil).id {
                restoredDraft = point?.draft
                sheet = .capture(entry: kind, preset: nil)
            }
            if isPractice { Task { await unlock() } }
            return
        }
        if let entry, entry != .journal {
            // Writing needs no unlock: the sheet rises over the locked canvas.
            open(entry, day: taken?.day)
            if isPractice { Task { await unlock() } }
            return
        }
        // Someone in the middle of writing is not interrupted to prove who
        // they are; the canvas behind the sheet stays locked until they ask.
        switch sheet {
        case .capture?, .clip?: return
        default: break
        }
        entryAfterUnlock = entry.map { ($0, taken?.day) }
        Task { await unlock() }
    }

    func wentToBackground() {
        saveEditors()
        commitPendingRemoval()
        saveResumePoint(leaving?())
        isUnlocked = false
        needsGreeting = true
        // A suspended app would hold the stream open (SyncEngine.start), so
        // the feed goes first: a round doesn't need it. Something written on
        // the way out is then sent under a background task, or it would wait
        // on the phone until Thock is opened again.
        Task {
            await engine?.stop()
            if store?.hasUnsentWrites == true {
                await syncInBackground()
            }
        }
    }

    // MARK: Entry points

    /// `day` is the check-in day a notification asked for; every other
    /// entry ignores it.
    func open(_ entry: EntryPoint, day: VaultDay? = nil) {
        guard phase == .ready else { return }
        if entry == .journal || entry == .ask || entry == .healthCheckIn, !isUnlocked {
            // Both show what the vault holds, so they wait.
            entryAfterUnlock = (entry, day)
            Task { await unlock() }
            return
        }
        switch entry {
        case .idea: sheet = .capture(entry: "idea", preset: nil)
        case .journal: openJournal()
        case .clip: sheet = .clip
        case .ask: sheet = .ask
        case .healthCheckIn: openCheckIn(day: day)
        case .energy: openEnergyPicker()
        }
    }

    /// Today's journal: the phone's own last entry when it was written a
    /// few minutes ago (a thought typed in two bursts stays one thought),
    /// otherwise a new one.
    func openJournal() {
        sheet = nil
        goToToday()
        pendingJournal = true
        DispatchQueue.main.async { [weak self] in self?.startPendingJournal() }
    }

    // MARK: The note editor (V64)

    /// The day and week editors on screen, weakly: the pager makes and drops
    /// them as pages come and go.
    @ObservationIgnored private var editors: [WeakEditor] = []
    @ObservationIgnored private var pendingJournal = false
    #if DEBUG
    @ObservationIgnored private var typedLaunchScript = false
    #endif

    struct WeakEditor {
        weak var controller: NoteEditorController?
    }

    func register(_ controller: NoteEditorController) {
        editors.removeAll { $0.controller == nil || $0.controller === controller }
        editors.append(WeakEditor(controller: controller))
        DispatchQueue.main.async { [weak self] in
            self?.startPendingJournal()
            #if DEBUG
            self?.typeLaunchScript()
            #endif
        }
    }

    @ObservationIgnored private var editorMemory: [NoteID: EditorMemory] = [:]

    /// The background keeps where an editor was before the lock removes it;
    /// by then the keyboard is gone, so being in the middle of writing is
    /// taken from whichever was kept first.
    func keepEditorMemory(_ memory: EditorMemory, for note: NoteID) {
        var memory = memory
        memory.editing = memory.editing || (editorMemory[note]?.editing ?? false)
        editorMemory[note] = memory
    }

    func takeEditorMemory(_ note: NoteID) -> EditorMemory? {
        editorMemory.removeValue(forKey: note)
    }

    func unregister(_ controller: NoteEditorController) {
        editors.removeAll { $0.controller == nil || $0.controller === controller }
    }

    private func editor(for note: NoteID) -> NoteEditorController? {
        editors.last { $0.controller?.note == note }?.controller
    }

    /// Writes what every open editor holds, on the way out.
    func saveEditors() {
        for editor in editors {
            guard let controller = editor.controller else { continue }
            controller.save()
            editorMemory[controller.note] = controller.memory
        }
    }

    private func startPendingJournal() {
        guard pendingJournal, isUnlocked, let editor = editor(for: .day(.today())) else { return }
        pendingJournal = false
        editor.startJournalEntry()
        #if DEBUG
        typeLaunchScript()
        #endif
    }

    #if DEBUG
    /// `-thock-type "<keys>"` without `-thock-open` (or with `journal`)
    /// types into today's note; `-thock-at "<line prefix>"` puts the cursor
    /// at the end of that line first, and `-thock-tap-end "<line prefix>"`
    /// taps to the right of it as a finger would; `-thock-tap-new-entry`
    /// taps the Journal label's *New entry*.
    private func typeLaunchScript() {
        let arguments = ProcessInfo.processInfo.arguments
        guard !typedLaunchScript, let index = arguments.firstIndex(of: "-thock-type"), index + 1 < arguments.count else { return }
        let opens = arguments.firstIndex(of: "-thock-open").flatMap { arguments.indices.contains($0 + 1) ? arguments[$0 + 1] : nil }
        guard opens == nil || opens == "journal", !pendingJournal, isUnlocked, let editor = editor(for: .day(.today())) else { return }
        // The journal's entry point puts the cursor first; typing waits for it.
        if opens == "journal", !editor.textView.isFirstResponder { return }
        typedLaunchScript = true
        if opens == nil {
            func value(_ flag: String) -> String? {
                arguments.firstIndex(of: flag).flatMap { arguments.indices.contains($0 + 1) ? arguments[$0 + 1] : nil }
            }
            if let line = value("-thock-tap-end") {
                editor.tap(rightOfLineStartingWith: line)
            } else if let line = value("-thock-tap-chip") {
                editor.tapChip(ofLineStartingWith: line)
            } else if arguments.contains("-thock-tap-new-entry") {
                editor.tapNewJournalEntry()
            } else {
                editor.focus(atLineStartingWith: value("-thock-at"))
            }
        }
        editor.type(arguments[index + 1])
    }
    #endif

    /// A link tapped in a note: a day, a week or the backlog opens here, a
    /// web page in Safari, anything else at the desk.
    func follow(_ target: LinkTarget) {
        switch target {
        case .web(let address):
            if let url = URL(string: address) { UIApplication.shared.open(url) }
        case .note(let name):
            guard let config = session?.config else { return }
            let path = name.hasSuffix(".md") ? name : name + ".md"
            let candidates = [path, config.daily.dir.isEmpty ? path : config.daily.dir + "/" + path, config.weekly.dir.isEmpty ? path : config.weekly.dir + "/" + path]
            if let day = candidates.lazy.compactMap(config.day(ofDailyPath:)).first {
                go(to: day)
            } else if let week = candidates.lazy.compactMap(config.week(ofWeeklyPath:)).first {
                go(to: week)
            } else if path == config.backlogFile {
                openBacklog()
            } else {
                show("[[\(name)]] opens at the desk.", action: "")
            }
        }
    }

    // MARK: Coming back (V46 §5)

    private static var resumeURL: URL {
        ThockEnvironment.container.appendingPathComponent("resume.json")
    }

    /// The open editor registers how to leave it. The token keeps a sheet
    /// that is going away from clearing the next one's.
    func setLeaving(_ owner: UUID, _ leave: @escaping () -> LiveEditor) {
        leavingOwner = owner
        leaving = leave
    }

    func clearLeaving(_ owner: UUID) {
        guard leavingOwner == owner else { return }
        leaving = nil
        leavingOwner = nil
    }

    func takeRestoredDraft() -> ResumePoint.Draft? {
        defer { restoredDraft = nil }
        return restoredDraft
    }

    private func saveResumePoint(_ editor: LiveEditor?) {
        guard phase == .ready else { return }
        let canvas: ResumePoint.Canvas
        if showingBacklog {
            canvas = .backlog
        } else if showingReminders {
            canvas = .reminders
        } else if showingWeek {
            canvas = .week(selectedWeek)
        } else {
            canvas = .day(selectedDay)
        }
        var point = ResumePoint(canvas: canvas, cursor: editor?.cursor, leftOn: .today())
        switch sheet {
        case .capture(let entry, let preset)?:
            point.sheet = .capture(entry: entry, preset: preset)
            point.draft = editor?.draft
        case .clip?:
            point.sheet = .clip
            point.draft = editor?.draft
        case .ask?: point.sheet = .ask
        case .receipts?: point.sheet = .receipts
        case .you?: point.sheet = .you
        case .calendar?: point.sheet = .calendar
        // A check-in is a few taps; the notification or the Today row brings
        // it back, so it is not one of the places the app returns to.
        case .healthCheckIn?, .energy?, nil: break
        }
        do {
            if point.isHome {
                try? FileManager.default.removeItem(at: Self.resumeURL)
            } else {
                try point.save(to: Self.resumeURL)
            }
        } catch {
            NSLog("Thock could not keep where it was: \(error)")
        }
    }

    private func saveDraftedCapture(_ draft: ResumePoint.Draft, entry: String) {
        let blocks = Blocks.parse(draft.markdown).filter { $0.kind != .blank }
        guard !blocks.isEmpty || !draft.images.isEmpty else { return }
        let due = draft.due.flatMap(ReminderDue.init)
        var destination = draft.destination ?? chip(for: entry)
        if destination == .reminder, due == nil {
            destination = .today
        }
        saveCapture(blocks: blocks, destination: destination, images: draft.images, due: due, entry: entry)
    }

    private func takeResumePoint() -> ResumePoint? {
        let point = ResumePoint.load(from: Self.resumeURL)
        try? FileManager.default.removeItem(at: Self.resumeURL)
        return point
    }

    /// Puts the canvas and the sheet back as they were left. A line the desk
    /// changed meanwhile opens as a new one in the same place: what was
    /// typed there was already written on the way out.
    private func resume(_ point: ResumePoint) {
        dayPagesAnchor = .today()
        weekPagesAnchor = .current()
        showingWeek = false
        showingBacklog = false
        showingReminders = false
        switch point.canvas {
        case .day(let day):
            dayPagesAnchor = day
            selectedDay = day
        case .week(let week):
            weekPagesAnchor = week
            selectedWeek = week
            showingWeek = true
        case .backlog:
            showingBacklog = true
        case .reminders:
            showingReminders = true
        }
        var target: AppSheet?
        switch point.sheet {
        case .capture(let entry, let preset)?: target = .capture(entry: entry, preset: preset)
        case .clip?: target = .clip
        case .ask?: target = .ask
        case .receipts?: target = .receipts
        case .you?: target = .you
        case .calendar?: target = .calendar
        case nil: target = nil
        }
        // A sheet still up from before the app was suspended keeps its own
        // state; only one presented again starts from the saved one.
        let presentsAgain = target != nil && sheet?.id != target?.id
        switch target {
        case .capture?, .clip?:
            restoredDraft = presentsAgain ? point.draft : nil
        default:
            restoredDraft = nil
        }
        if target != sheet {
            sheet = target
        }
        #if DEBUG
        // What the smoke script checks came back (script/smoke).
        try? String(describing: target).write(toFile: NSTemporaryDirectory() + "resume-dump.txt", atomically: true, encoding: .utf8)
        #endif
    }

    /// The privacy cover (V46 §5.4): over everything, sheets included, while
    /// the app is not frontmost, and while a sheet that reads the vault is
    /// up behind the lock.
    var isCovered: Bool {
        guard phase == .ready else { return false }
        return isInactive || (!isUnlocked && (sheet?.readsVault ?? false))
    }

    private func updateCover() {
        PrivacyCover.update(covered: isCovered, model: self)
    }

    // MARK: The calendar

    /// Opens the calendar over the canvas. The dots say which days were
    /// written on, so it waits for the unlock like every other read.
    func openCalendar() {
        guard phase == .ready, isUnlocked else { return }
        sheet = .calendar
    }

    func go(to day: VaultDay) {
        dayPagesAnchor = day
        selectedDay = day
        showingWeek = false
        sheet = nil
    }

    func go(to week: VaultWeek) {
        weekPagesAnchor = week
        selectedWeek = week
        showingWeek = true
        sheet = nil
    }

    func goToToday() {
        dayPagesAnchor = .today()
        weekPagesAnchor = .current()
        selectedDay = .today()
        selectedWeek = .current()
        showingWeek = false
        showingBacklog = false
        showingReminders = remindersRequested
        remindersRequested = false
    }

    // MARK: The backlog

    /// Opens the backlog over the pager. It reads the vault, so it waits
    /// for the unlock like every other read.
    func openBacklog() {
        guard phase == .ready, isUnlocked else { return }
        sheet = nil
        showingReminders = false
        withAnimation(.snappy) { showingBacklog = true }
    }

    func closeBacklog() {
        commitPendingRemoval()
        withAnimation(.snappy) { showingBacklog = false }
    }

    // MARK: Reminders (V45 §10.4)

    /// Opens Reminders over the pager. It reads the vault, so it waits for
    /// the unlock like the backlog; until then the canvas stays locked.
    func openReminders() {
        guard phase == .ready else { return }
        sheet = nil
        showingBacklog = false
        withAnimation(.snappy) { showingReminders = true }
        // Reminders made at the desk ring here too (V45 decision 5), so the
        // screen asks as the Reminder chip does; iOS asks only once.
        Task { await askToRing() }
    }

    func closeReminders() {
        withAnimation(.snappy) { showingReminders = false }
    }

    /// A tap on a reminder's notification.
    func openRemindersFromNotification() {
        if phase == .ready, !needsGreeting {
            openReminders()
        } else {
            remindersRequested = true
        }
    }

    /// The reminder found again by its id after a write moved its line.
    private func reminder(id: String) -> IndexedReminder? {
        session?.reminderIndex().reminder(id: id)
    }

    func closeReminder(_ reminder: IndexedReminder) {
        guard perform({ try $0.closeReminder(reminder) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        show("Done") { [weak self] in
            if let now = self?.reminder(id: reminder.id) {
                self?.perform { try $0.reopenReminder(now) }
            }
            withAnimation(.snappy) { self?.toast = nil }
        }
    }

    func reopenReminder(_ reminder: IndexedReminder) {
        guard perform({ try $0.reopenReminder(reminder) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        show("Open again") { [weak self] in
            if let now = self?.reminder(id: reminder.id) {
                self?.perform { try $0.closeReminder(now) }
            }
            withAnimation(.snappy) { self?.toast = nil }
        }
    }

    func rescheduleReminder(_ reminder: IndexedReminder, to due: ReminderDue) {
        guard perform({ try $0.rescheduleReminder(reminder, to: due) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        show("Moved to \(due.shortLabel(today: .today()))") { [weak self] in
            self?.restoreDue(of: reminder)
        }
    }

    /// Removes the token and keeps the words and the id (V45 decision 16).
    func dropReminder(_ reminder: IndexedReminder) {
        guard perform({ try $0.dropReminder(reminder) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        show("Reminder dropped") { [weak self] in
            self?.restoreDue(of: reminder)
        }
    }

    /// Undo for a reschedule or a drop: the home line exactly as it was.
    private func restoreDue(of reminder: IndexedReminder) {
        perform { try $0.restoreReminderLine(reminder) }
        withAnimation(.snappy) { toast = nil }
    }

    /// The note a reminder lives in, where the phone can show it: a day, a
    /// week, the backlog, or the index itself.
    func openNote(of reminder: IndexedReminder) {
        guard let config = session?.config else { return }
        if let day = config.day(ofDailyPath: reminder.home) {
            showingReminders = false
            go(to: day)
        } else if let week = config.week(ofWeeklyPath: reminder.home) {
            showingReminders = false
            go(to: week)
        } else if reminder.home == config.backlogFile {
            openBacklog()
        } else if reminder.home == config.reminders.index {
            show("It lives in \(reminder.home), this list.")
        } else {
            show("\(Reminders.noteLink(reminder.home)) opens at the desk.")
        }
    }

    /// *Remind me…* on a planner or checklist line (V45 §10.3).
    func remindMe(_ item: PlannerItem, note: NoteID, due: ReminderDue) {
        guard perform({ try $0.remindMe(item, note: note, due: due) }) else { return }
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        scheduleReminderRefresh()
        show(due.ringsSentence(today: .today(), now: .now(), dateOnlyAt: session?.config.reminders.dateOnlyAt ?? ReminderSettings().dateOnlyAt), action: "Show") { [weak self] in
            self?.openReminders()
        }
    }

    /// *Remind me…* on a backlog task.
    func remindMe(_ task: BacklogTask, due: ReminderDue) {
        guard perform({ try $0.remindMe(task, due: due) }) else { return }
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        scheduleReminderRefresh()
        show(due.ringsSentence(today: .today(), now: .now(), dateOnlyAt: session?.config.reminders.dateOnlyAt ?? ReminderSettings().dateOnlyAt), action: "Show") { [weak self] in
            self?.openReminders()
        }
    }

    func takePendingEntry() {
        if let taken = EntryPoint.take() {
            open(taken.entry, day: taken.day)
        }
    }

    func handle(url: URL) {
        guard url.scheme == "thock" else { return }
        if url.host == "pair" {
            Task { await pair(text: url.absoluteString) }
            return
        }
        if url.host == "backlog" {
            openBacklog()
            return
        }
        if url.host == "reminders" {
            openReminders()
            return
        }
        if let host = url.host, let entry = EntryPoint(rawValue: host == "capture" ? "idea" : host) {
            open(entry)
        }
    }

    func handle(shortcut type: String) {
        if let entry = EntryPoint(rawValue: String(type.split(separator: ".").last ?? "")) {
            EntryPoint.leave(entry)
            takePendingEntry()
        }
    }

    /// Launch arguments for looking at a screen without tapping to it:
    /// `-thock-practice` opens the practice notebook from a fresh install,
    /// `-thock-open <journal|idea|clip|ask|checkin|energy|receipts|you|dock|calendar|backlog|reminders>` opens a sheet, the backlog or Reminders,
    /// `-thock-day <offset>` shows another day, `-thock-week <offset>` a week,
    /// `-thock-looks <dark|light|system>` sets the appearance.
    private func applyLaunchArguments() async {
        let arguments = ProcessInfo.processInfo.arguments
        func value(after flag: String) -> String? {
            guard let index = arguments.firstIndex(of: flag), index + 1 < arguments.count else { return nil }
            return arguments[index + 1]
        }
        if arguments.contains("-thock-practice"), phase == .welcome {
            await startPractice()
        }
        if let looks = value(after: "-thock-looks").flatMap(Appearance.init(rawValue:)) {
            appearance = looks
        }
        if let offset = value(after: "-thock-day").flatMap(Int.init) {
            go(to: VaultDay.today().adding(days: offset))
        }
        if let offset = value(after: "-thock-week").flatMap(Int.init) {
            go(to: VaultWeek.current().adding(weeks: offset))
        }
        #if DEBUG
        if let script = value(after: "-thock-script") {
            await run(script: script)
        }
        if let script = value(after: "-thock-watch-script") {
            await run(watchScript: script)
        }
        #endif
        switch value(after: "-thock-open") {
        case "receipts"?: sheet = .receipts
        case "you"?: sheet = .you
        case "calendar"?: sheet = .calendar
        case "backlog"?: openBacklog()
        case "reminders"?: openReminders()
        case "dock"?: sheet = .capture(entry: "dock", preset: nil)
        case let other?:
            if let entry = EntryPoint(rawValue: other) { open(entry) }
        case nil: break
        }
    }

    #if DEBUG
    /// `-thock-script "capture:today:Call the notary;tick:Read 20;inbox-today:Ask Ana;asleep;triage"`
    /// does what taps would, in order, for checking the app end to end
    /// without driving the screen.
    private func run(script: String) async {
        for step in script.split(separator: ";") {
            let parts = step.split(separator: ":", maxSplits: 2).map(String.init)
            let today = VaultDay.today()
            switch parts.first {
            case "capture" where parts.count == 3:
                saveCapture(blocks: Blocks.parse(parts[2].replacingOccurrences(of: "\\n", with: "\n")), destination: CaptureDestination(rawValue: parts[1]) ?? .inbox, entry: "script")
            case "capture-photo" where parts.count == 3:
                // `capture-photo:<inbox|today|backlog>:<text>`: a capture with
                // one drawn picture attached (V39 §7.1).
                let image = UIGraphicsImageRenderer(size: CGSize(width: 64, height: 48)).image { context in
                    UIColor.orange.setFill()
                    context.fill(CGRect(x: 0, y: 0, width: 64, height: 48))
                }
                if let data = image.pngData(), let attachment = ImageDownsizer.prepare(data, name: "smoke") {
                    saveCapture(blocks: Blocks.parse(parts[2].replacingOccurrences(of: "\\n", with: "\n")), destination: CaptureDestination(rawValue: parts[1]) ?? .inbox, images: [attachment], entry: "script")
                }
            case "remind" where parts.count == 3:
                // `remind:<YYYY-MM-DD HH.MM>:<text>`: a capture with the
                // Reminder chip and that time (V45 §10.2). The time takes a
                // dot because a colon separates the step's parts.
                if let due = ReminderDue(parts[1].replacingOccurrences(of: ".", with: ":")) {
                    saveCapture(blocks: Blocks.parse(parts[2]), destination: .reminder, due: due, entry: "script")
                }
            case "remind-line" where parts.count == 3:
                // `remind-line:<YYYY-MM-DD HH.MM>:<label prefix>`: Remind me…
                // on a line of today's plan (V45 §10.3).
                if let due = ReminderDue(parts[1].replacingOccurrences(of: ".", with: ":")),
                   let item = session?.view(today)?.planner.items.first(where: { $0.label.hasPrefix(parts[2]) })
                {
                    remindMe(item, note: .day(today), due: due)
                }
            case "remind-task" where parts.count == 3:
                // `remind-task:<YYYY-MM-DD HH.MM>:<label prefix>`: Remind me…
                // on a backlog task (V45 §10.3).
                if let due = ReminderDue(parts[1].replacingOccurrences(of: ".", with: ":")), let task = session?.backlog().openSections.flatMap(\.tasks).first(where: { $0.label.hasPrefix(parts[2]) }) {
                    remindMe(task, due: due)
                }
            case "reminder-done" where parts.count >= 2:
                // `reminder-done:<label prefix>`: the Reminders screen's swipe right.
                if let reminder = session?.reminderIndex().reminders.first(where: { $0.status == .open && $0.label.hasPrefix(parts[1]) }) {
                    closeReminder(reminder)
                }
            case "journal" where parts.count >= 2:
                perform { try $0.journalAppend(blocks: Blocks.parse(parts[1])) }
            case "tick" where parts.count >= 2:
                if let item = session?.view(today)?.planner.items.first(where: { $0.label.hasPrefix(parts[1]) }) {
                    tick(item, note: .day(today))
                }
            case "soon" where parts.count >= 2:
                if let item = session?.view(today)?.planner.items.first(where: { $0.label.hasPrefix(parts[1]) }) {
                    perform { try $0.moveToSoon(item, note: .day(today)) }
                }
            case "backlog-move" where parts.count == 3:
                // `backlog-move:<label prefix>:<soon|someday|today|top>`: the
                // menu's section items, Move to today, or a drag to the top
                // of the task's own group.
                if let backlog = session?.backlog(), let task = backlog.openSections.flatMap(\.tasks).first(where: { $0.label.hasPrefix(parts[1]) }), let group = backlog.group(of: task) {
                    switch parts[2] {
                    case "soon": backlogMove(task, from: group, toSection: backlog.soon)
                    case "someday": backlogMove(task, from: group, toSection: backlog.someday)
                    case "today": backlogMoveToToday(task)
                    case "top": backlogMove(task, to: group, place: .top)
                    default: break
                    }
                }
            case "backlog-tick" where parts.count >= 2:
                if let task = session?.backlog().openSections.flatMap(\.tasks).first(where: { $0.label.hasPrefix(parts[1]) }) {
                    backlogTick(task)
                }
            case "backlog-remove" where parts.count >= 2:
                if let task = session?.backlog().openSections.flatMap(\.tasks).first(where: { $0.label.hasPrefix(parts[1]) }) {
                    backlogRemove(task)
                    commitPendingRemoval()
                }
            case "inbox-today", "inbox-backlog", "inbox-archive":
                // `inbox-<today|backlog|archive>:<title prefix>`: the inbox
                // screen's swipes (V40 §4), written at once.
                if parts.count >= 2, let gesture = InboxGesture(rawValue: String(parts[0].dropFirst("inbox-".count))),
                   let note = store?.waitingInboxNotes().first(where: { $0.title.hasPrefix(parts[1]) }) {
                    inboxGesture(gesture, path: note.path)
                    commitPendingRemoval()
                }
            case "asked" where parts.count == 3:
                // A finished turn in the day's thread, as if the agent had
                // read today's note: `asked:<question>:<answer>`.
                if var turn = try? store?.addAskTurn(question: parts[1], day: today) {
                    turn.answer = parts[2].replacingOccurrences(of: "\\n", with: "\n")
                    turn.sources = session.map { [$0.config.dailyPath(today)] } ?? []
                    try? store?.finishAskTurn(turn)
                }
            case "desk-template":
                // The desk's own daily template, as on the owner's notes:
                // an empty task, a time with no words, an agent sub-section.
                await templateAtTheDesk()
            case "health-routine":
                // The desk turns the Health Routine on (V59 §6).
                await healthAtTheDesk()
            case "checkin-nothing":
                // The notification's *Nothing unusual* (V59 §11.1).
                await writeNothingUnusual(ringAt: Date())
            case "energy" where parts.count == 2:
                // `energy:<level>`: a level from the notification (V63 §10).
                if let level = Int(parts[1]) {
                    await writeEnergy(level: level)
                }
            case "checkin" where parts.count >= 2:
                // `checkin:<symptom keys>:<exposure keys>`, comma-separated:
                // the sheet ticked and saved (V59 §11.2).
                if let session, var form = session.checkInForm(day: session.checkInDay()) {
                    for key in parts[1].split(separator: ",") { form.toggleSymptom(String(key)) }
                    for key in (parts.count > 2 ? parts[2] : "").split(separator: ",") { form.toggleExposure(String(key)) }
                    if perform({ try $0.saveCheckIn(form.entry(answered: LocalMinute(Date())), day: form.day) }) {
                        checkInSaved()
                    }
                }
            case "asleep": await setDeskAwake(false)
            case "awake": await setDeskAwake(true)
            case "triage": await triageAtTheDesk()
            case "plan": await planAtTheDesk()
            case "lapse": await setPracticeLapsed(true)
            case "renew": await setPracticeLapsed(false)
            default: break
            }
            await engine?.sync()
            try? await Task.sleep(nanoseconds: 300_000_000)
        }
    }

    /// `-thock-watch-script "capture:today:Call the notary;tick:Read 20"`
    /// sends what the watch would, through the link's decoder, each request
    /// twice with one id: the second must write nothing (V48 §6.3, §12).
    private func run(watchScript script: String) async {
        for step in script.split(separator: ";") {
            let parts = step.split(separator: ":", maxSplits: 2).map(String.init)
            let today = VaultDay.today()
            let request: WatchMessage
            switch parts.first {
            case "capture" where parts.count == 3:
                guard let destination = CaptureDestination(rawValue: parts[1]) else { continue }
                let due = destination == .reminder ? session?.config.reminders.tomorrowDue(today: today) : nil
                request = .capture(WatchCapture(at: Date(), text: parts[2], destination: destination, due: due))
            case "tick" where parts.count >= 2:
                guard let row = session?.watchSnapshot().day(today)?.rows.first(where: { $0.label.hasPrefix(parts[1]) }) else { continue }
                request = .tick(WatchTick(day: today.iso, hash: row.hash, ordinal: row.ordinal))
            case "refresh" where parts.count >= 2:
                // `refresh:<line>`: the desk adds a task to today, then the
                // watch opens and asks for a fresh reading (V50 §6.3).
                await planAtTheDesk(line: "- [ ] " + parts[1], sync: false)
                request = .refresh(WatchRefresh(at: Date()))
            default:
                continue
            }
            for _ in 0..<2 {
                guard let decoded = (try? request.dictionary()).flatMap(PhoneWatchLink.decode) else { continue }
                if let reply = await answer(watch: decoded) {
                    NSLog("Thock watch script: \(reply)")
                }
            }
            await engine?.sync()
            try? await Task.sleep(nanoseconds: 300_000_000)
        }
    }
    #endif

    // MARK: Doing things

    /// What went wrong while the app was in the background (a notification's
    /// answer refused), said when the person next opens it.
    @ObservationIgnored private var toastForLater: String?

    func show(_ text: String, action: String = "Undo", undo: (() -> Void)? = nil) {
        if undo == nil, UIApplication.shared.applicationState == .background {
            toastForLater = text
            return
        }
        toastTask?.cancel()
        let toast = Toast(text: text, action: action, undo: undo)
        withAnimation(.snappy) { self.toast = toast }
        toastTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: undo == nil ? 2_200_000_000 : 4_000_000_000)
            guard !Task.isCancelled else { return }
            await MainActor.run {
                guard let self, self.toast == toast else { return }
                self.commitPendingRemoval()
                withAnimation(.snappy) { self.toast = nil }
            }
        }
    }

    /// Runs a vault action, surfacing a failure instead of losing it.
    @discardableResult
    func perform(_ action: (VaultSession) throws -> Void) -> Bool {
        guard let session else { return false }
        do {
            try action(session)
            return true
        } catch VaultSessionError.readOnly {
            show("This phone is read-only until Thock Plus is renewed.")
        } catch VaultSessionError.reminderChanged {
            show("That reminder changed since this list was drawn. Look again.")
        } catch let error as HealthPlacementError {
            show("The check-in didn't save: \(error).", action: "")
        } catch let error as HealthRoutineMissing {
            show(error.description, action: "")
        } catch {
            show("That didn't save. Try again.")
        }
        return false
    }

    // MARK: Ask

    func loadAskThread() {
        askTurns = store?.askTurns(day: .today()) ?? []
    }

    /// Sends a question to the agent. The turn belongs to the app, not the
    /// sheet, so closing the sheet or leaving the app does not lose it.
    func ask(_ text: String) {
        let question = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !question.isEmpty, askTask == nil, let store, let session, let engine else { return }
        loadAskThread()
        let earlier = askTurns
        guard var turn = try? store.addAskTurn(question: question, day: .today()) else {
            show("That didn't send. Try again.")
            return
        }
        askTurns.append(turn)
        askingTurn = turn.id
        askActivity = "Thinking"
        let agent = AskAgent(session: session, grant: { try await engine.agentGrant() })
        // iOS gives a task a short while after the app leaves the screen;
        // when that runs out the turn is stopped rather than left hanging.
        askGrace = UIApplication.shared.beginBackgroundTask { [weak self] in
            self?.askTask?.cancel()
            // iOS ends an app whose expiry handler returns with the task
            // still open, and the turn's own cleanup cannot run before then.
            self?.endAskGrace()
        }
        askTask = Task { [weak self] in
            do {
                let answer = try await agent.answer(question: question, earlier: earlier) { line in
                    Task { @MainActor in
                        guard self?.askingTurn == turn.id else { return }
                        self?.askActivity = line
                    }
                }
                turn.answer = answer.text
                turn.sources = answer.sources
                self?.askRunningLow = answer.runningLow
            } catch let failure as AskFailure {
                turn.failure = failure.sentence
            } catch {
                turn.failure = "Stopped before an answer came."
            }
            do {
                try store.finishAskTurn(turn)
            } catch {
                self?.show("That answer couldn't be saved on this phone.")
            }
            self?.askTask = nil
            self?.askingTurn = nil
            self?.loadAskThread()
            if let index = self?.askTurns.firstIndex(where: { $0.id == turn.id }) {
                // Shown even if saving failed, for as long as the app is open.
                self?.askTurns[index] = turn
            }
            self?.endAskGrace()
        }
    }

    private func endAskGrace() {
        guard askGrace != .invalid else { return }
        UIApplication.shared.endBackgroundTask(askGrace)
        askGrace = .invalid
    }

    func stopAsking() {
        askTask?.cancel()
    }

    func askAgain(_ turn: AskTurn) {
        guard askTask == nil, let store else { return }
        do {
            try store.removeAskTurn(id: turn.id)
        } catch {
            show("That didn't send. Try again.")
            return
        }
        ask(turn.question)
    }

    /// Appends an answer to today's note under the agent's own heading.
    func keep(_ turn: AskTurn) {
        guard let answer = turn.answer, !turn.kept, let store else { return }
        var kept = false
        guard perform({ kept = try $0.keep(question: turn.question, answer: answer) }), kept else { return }
        var turn = turn
        turn.kept = true
        do {
            try store.finishAskTurn(turn)
        } catch {
            // The note has the answer; only the button's memory of it is lost.
        }
        loadAskThread()
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        show("Kept in today's note")
    }

    func chip(for entry: String) -> CaptureDestination {
        let stored = ThockEnvironment.defaults.string(forKey: "chip.\(entry)")
        // An idea goes where ideas wait until the person picks otherwise.
        if stored == nil, entry == "idea" { return .inbox }
        return CaptureDestination.remembered(stored)
    }

    /// A reminder capture keeps the previous chip, so the next capture opens
    /// where it always did (V45 §10.2).
    func remember(chip: CaptureDestination, for entry: String) {
        guard chip.isRemembered else { return }
        ThockEnvironment.defaults.set(chip.rawValue, forKey: "chip.\(entry)")
    }

    /// `due` is when a reminder capture rings.
    func saveCapture(blocks: [Block], destination: CaptureDestination, images: [ImageAttachment] = [], due: ReminderDue? = nil, entry: String) {
        var saved: CaptureRecord?
        let ok = perform { saved = try $0.capture(blocks: blocks, destination: destination, images: images, due: due) }
        guard ok, saved != nil else { return }
        remember(chip: destination, for: entry)
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        let sentence = destination.savedSentence(due: due, today: .today(), now: .now(), dateOnlyAt: session?.config.reminders.dateOnlyAt ?? ReminderSettings().dateOnlyAt)
        guard destination == .reminder else {
            show(sentence)
            return
        }
        // Scheduled from the phone's own copy at once, so it rings even if
        // the phone never reaches the server.
        scheduleReminderRefresh()
        show(sentence, action: "Show") { [weak self] in
            self?.openReminders()
        }
    }

    func tick(_ item: PlannerItem, note: NoteID) {
        if perform({ try $0.tick(item, note: note) }) {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
        }
    }

    func commitPendingRemoval() {
        if let task = pendingBacklogRemoval {
            pendingBacklogRemoval = nil
            perform { try $0.removeBacklog(task) }
        }
        if let pending = pendingInboxGesture {
            pendingInboxGesture = nil
            perform { try $0.triageInbox(path: pending.path, gesture: pending.gesture) }
        }
    }

    // MARK: The inbox's gestures (V40 §4)

    /// A swipe on a waiting inbox item. The row leaves at once and the writes
    /// wait a few seconds for an undo, like a removal: a gesture that was
    /// undone must leave no trace on the wire.
    func inboxGesture(_ gesture: InboxGesture, path: String) {
        commitPendingRemoval()
        pendingInboxGesture = (path, gesture)
        revision += 1
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        let text: String
        switch gesture {
        case .today: text = "Added to today"
        case .backlog: text = "Added to the backlog"
        case .archive: text = "Archived"
        }
        show(text) { [weak self] in
            self?.pendingInboxGesture = nil
            self?.revision += 1
            withAnimation(.snappy) { self?.toast = nil }
        }
    }

    func isBeingTriaged(_ path: String) -> Bool {
        pendingInboxGesture?.path == path
    }

    // MARK: The backlog's moves (V38 §6)

    /// Where a task sits now, so a move can be undone: back into its group,
    /// after the task above it or at the top.
    private func placeBefore(_ task: BacklogTask) -> (group: BacklogGroup, place: BacklogPlace)? {
        guard let backlog = session?.backlog(), let group = backlog.group(of: task) else { return nil }
        let open = group.openTasks
        guard let index = open.firstIndex(of: task) else { return nil }
        return (group, index == 0 ? .top : .after(open[index - 1]))
    }

    func backlogMove(_ task: BacklogTask, to group: BacklogGroup, place: BacklogPlace) {
        let before = placeBefore(task)
        guard perform({ try $0.moveBacklog(task, to: group, place: place) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        let destination = group.name ?? session?.backlog().section(group.heading) ?? "Backlog"
        show("Moved to \(destination)") { [weak self] in
            self?.undoMove(of: task, to: before)
        }
    }

    func backlogMove(_ task: BacklogTask, from group: BacklogGroup, toSection section: BacklogSection) {
        let before = placeBefore(task)
        guard perform({ try $0.moveBacklog(task, from: group, toSection: section) }) else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        show("Moved to \(section.title)") { [weak self] in
            self?.undoMove(of: task, to: before)
        }
    }

    /// The moved task is found again by its words in its new place; its
    /// line and ordinal there are not the ones it left with.
    private func undoMove(of task: BacklogTask, to before: (group: BacklogGroup, place: BacklogPlace)?) {
        guard let before, let backlog = session?.backlog(),
              let now = backlog.openSections.flatMap(\.tasks).first(where: { $0.hash == task.hash })
        else { return }
        perform { try $0.moveBacklog(now, to: before.group, place: before.place) }
        withAnimation(.snappy) { toast = nil }
    }

    func backlogTick(_ task: BacklogTask) {
        if perform({ try $0.tickBacklog(task) }) {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            show("Done, and in today's note")
        }
    }

    func backlogMoveToToday(_ task: BacklogTask) {
        if perform({ try $0.moveBacklogToToday(task) }) {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            show("Moved to today")
        }
    }

    func backlogEdit(_ task: BacklogTask, text: String) {
        perform { try $0.editBacklog(task, text: text) }
    }

    func backlogAdd(_ text: String, to group: BacklogGroup) {
        perform { try $0.addBacklog(text, to: group) }
    }

    /// Removal waits a few seconds for an undo before it is written, as a
    /// planner line's does.
    func backlogRemove(_ task: BacklogTask) {
        commitPendingRemoval()
        pendingBacklogRemoval = task
        revision += 1
        show("Task removed") { [weak self] in
            self?.pendingBacklogRemoval = nil
            self?.revision += 1
            withAnimation(.snappy) { self?.toast = nil }
        }
    }

    func isBeingRemoved(_ task: BacklogTask) -> Bool {
        pendingBacklogRemoval == task
    }

    func checkAgain() async {
        await engine?.sync()
        await refreshSyncState()
    }

    /// `Thock for iPhone 1.0 (10)`, as the settings sheet signs itself.
    static var versionLabel: String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "?"
        let build = info?["CFBundleVersion"] as? String ?? "?"
        return "Thock for iPhone \(version) (\(build))"
    }

    /// Sends what the person wrote, with the connection facts and their
    /// screenshots, to be filed for us to read (V41).
    func sendReport(description: String, screenshots: [Data]) async throws -> Int {
        guard let engine else {
            throw APIError(status: 401, code: "unauthorized", error: "This phone isn't connected to your desk.")
        }
        return try await engine.sendReport(issueReport(), description: description, screenshots: screenshots)
    }

    /// The facts that go with a problem report.
    func issueReport() -> IssueReport {
        let info = Bundle.main.infoDictionary
        let device = UIDevice.current
        var system = utsname()
        uname(&system)
        let hardware = withUnsafeBytes(of: &system.machine) { bytes in
            String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
        }
        return IssueReport(
            appVersion: info?["CFBundleShortVersionString"] as? String ?? "?",
            build: info?["CFBundleVersion"] as? String ?? "?",
            system: "\(device.systemName) \(device.systemVersion) · \(hardware)",
            phoneName: store?.meta("device_name"),
            address: store?.meta("backend"),
            isPractice: isPractice,
            isConnected: store?.isConnected ?? false,
            state: syncState,
            waitingForDesk: waitingForDesk,
            notesHere: store?.paths().count ?? 0,
            diagnostics: diagnostics
        )
    }

    // MARK: The practice desk

    func setDeskAwake(_ awake: Bool) async {
        guard let world else { return }
        do {
            try await world.desk.setAwake(awake)
            deskAwake = awake
            await engine?.sync()
        } catch {
            show("The practice desk didn't respond.")
        }
    }

    func triageAtTheDesk() async {
        guard let world else { return }
        do {
            let filed = try await world.desk.triageInbox()
            await engine?.sync()
            show(filed == 0 ? "The inbox was already empty" : "The desk filed \(filed) \(filed == 1 ? "capture" : "captures")")
        } catch {
            show("The practice desk didn't respond.")
        }
    }

    /// `sync` false leaves the change for the next round to find, as a
    /// desk edit made while the phone is away would be.
    func planAtTheDesk(line: String = "- [ ] 16:00 - 16:30 Review the week's goals", sync: Bool = true) async {
        guard let world, let store else { return }
        let path = store.config.dailyPath(.today())
        do {
            try await world.desk.edit { disk in
                guard let note = disk[path] else { return }
                var write = WriteDocument(clientID: UUID().uuidString.lowercased(), kind: .append, path: path, madeAt: "", deviceID: "desk")
                write.heading = HeadingRef(text: "Day planner")
                write.lines = [line]
                write.placement = .beforeChildren
                disk[path] = SyncCore.apply(existing: note, write: write).text
            }
            guard sync else { return }
            await engine?.sync()
            show("The desk added a line to today")
        } catch {
            show("The practice desk didn't respond.")
        }
    }

    /// The practice desk replaces today's note with a desk template's shape
    /// (council round 11).
    func templateAtTheDesk() async {
        guard let world, let store else { return }
        let path = store.config.dailyPath(.today())
        do {
            try await world.desk.edit { disk in
                disk[path] = "# Journal\n\n___\n\n# Day planner\n\n- [ ] Stretch\n- [ ] Read a psalm\n- [ ] 09:00 - 11:40 \n- [ ] \n\n## From your agents\n\n- agent · one line\n"
            }
            await engine?.sync()
        } catch {
            show("The practice desk didn't respond.")
        }
    }

    /// The practice desk enables the Health Routine: its manifest, the
    /// check-in's questions and a medication.
    func healthAtTheDesk() async {
        guard let world else { return }
        do {
            try await world.desk.edit { disk in
                // Turning a Routine on is a registry entry (V7); the files follow.
                let config = disk[VaultConfig.configPath] ?? "schema = 1\n"
                if !VaultConfig(config: config).isRoutineEnabled(Health.routineID) {
                    disk[VaultConfig.configPath] = config + "\n[[routines.installed]]\nid = \"health\"\nenabled = true\nversion = 1\n"
                }
                disk["routines/health/routine.toml"] = disk["routines/health/routine.toml"] ?? "id = \"health\"\nname = \"Health\"\n"
                disk[Health.checkInPath] = disk[Health.checkInPath] ?? "# Check-in\n\nBedtime: 21:30\n\n## Symptoms\n\n- Headache\n- Brain fog\n\n## Exposures\n\n- Alcohol\n- Late meal\n"
                disk[Health.medicationsPath] = disk[Health.medicationsPath] ?? "# Medications\n\n## Vitamin D3\n\n- Dose: 2000 IU\n- Schedule: daily\n- Since: 2026-11-02\n"
            }
            await engine?.sync()
        } catch {
            show("The practice desk didn't respond.")
        }
    }

    func setPracticeLapsed(_ lapsed: Bool) async {
        await world?.backend.setLapsed(lapsed)
        await engine?.sync()
        revision += 1
    }
}
