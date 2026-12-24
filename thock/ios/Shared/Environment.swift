import Foundation
import ThockKit

/// Where the app, the share sheet and the widgets meet: one container, one
/// store, one place to leave a note for the app about what to open.
enum ThockEnvironment {
    static let appGroup = "group.com.thethock.ios"

    static var container: URL {
        if let shared = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroup) {
            return shared
        }
        // Without the group (a build signed without it) the app still works
        // on its own; only the extensions lose sight of the vault.
        let fallback = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        try? FileManager.default.createDirectory(at: fallback, withIntermediateDirectories: true)
        return fallback
    }

    static var defaults: UserDefaults {
        UserDefaults(suiteName: appGroup) ?? .standard
    }

    static func openStore() throws -> VaultStore {
        try VaultStore(url: container.appendingPathComponent("vault.sqlite"))
    }

    static var practiceWorldURL: URL {
        container.appendingPathComponent("practice-desk.json")
    }
}

/// What an entry point outside the app asks it to open (V33 §12).
enum EntryPoint: String, Sendable {
    case idea
    case journal
    case clip
    case ask
    /// The bedtime check-in (V59 §11.2).
    case healthCheckIn = "checkin"
    /// The energy picker (V63 §10).
    case energy

    private static let key = "pending-entry"
    private static let dayKey = "pending-entry-day"

    /// Left by a control or shortcut for the app to pick up when it opens.
    /// `day` travels with it: the check-in day a notification rang for.
    /// Leaving an entry without one clears any left before.
    static func leave(_ entry: EntryPoint, day: VaultDay? = nil) {
        let defaults = ThockEnvironment.defaults
        defaults.set(entry.rawValue, forKey: key)
        if let day {
            defaults.set(day.iso, forKey: dayKey)
        } else {
            defaults.removeObject(forKey: dayKey)
        }
    }

    static func take() -> (entry: EntryPoint, day: VaultDay?)? {
        let defaults = ThockEnvironment.defaults
        let day = defaults.string(forKey: dayKey).flatMap(VaultDay.init(iso:))
        defaults.removeObject(forKey: dayKey)
        guard let raw = defaults.string(forKey: key) else { return nil }
        defaults.removeObject(forKey: key)
        return EntryPoint(rawValue: raw).map { ($0, day) }
    }
}
