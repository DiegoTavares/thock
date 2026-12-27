import Foundation

/// Where the person was when they left the app (V46 §5): the canvas, the
/// sheet over it, the line open in its editor, and what a capture held. It
/// is restored on the way back unless it is home.
public struct ResumePoint: Codable, Equatable, Sendable {
    public enum Canvas: Codable, Equatable, Sendable {
        case day(VaultDay)
        case week(VaultWeek)
        case backlog
        case reminders
    }

    public enum Sheet: Codable, Equatable, Sendable {
        case capture(entry: String, preset: CaptureDestination?)
        case clip
        case ask
        case receipts
        case you
        case calendar
    }

    /// What a capture or a clip held: nothing of it is in the vault until
    /// the person saves it (V46 §5.3).
    public struct Draft: Codable, Equatable, Sendable {
        public var markdown = ""
        public var destination: CaptureDestination?
        /// A reminder chip's time, as `ReminderDue.description` writes it.
        public var due: String?
        public var images: [ImageAttachment] = []
        public var link = ""
        public var why = ""

        public init() {}
    }

    public var canvas: Canvas
    public var sheet: Sheet?
    public var draft: Draft?
    /// The cursor's offset in the live editor.
    public var cursor: Int?
    /// The day the app was left on: the day canvas showing it is home.
    public var leftOn: VaultDay

    public init(canvas: Canvas, sheet: Sheet? = nil, draft: Draft? = nil, cursor: Int? = nil, leftOn: VaultDay) {
        self.canvas = canvas
        self.sheet = sheet
        self.draft = draft
        self.cursor = cursor
        self.leftOn = leftOn
    }

    /// Today's canvas with nothing over it (V46 §5.2). Coming back to it
    /// opens on the new today instead of restoring anything.
    public var isHome: Bool {
        sheet == nil && canvas == .day(leftOn)
    }

    /// Whether showing it reads the vault, so it waits for the owner. A
    /// capture or a clip shows only what the person typed (V33 §4.6).
    public var needsUnlock: Bool {
        switch sheet {
        case .capture?, .clip?: return false
        default: return true
        }
    }

    public static func load(from url: URL) -> ResumePoint? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(ResumePoint.self, from: data)
    }

    public func save(to url: URL) throws {
        try JSONEncoder().encode(self).write(to: url, options: [.atomic, .completeFileProtection])
    }
}
