import SwiftUI
import ThockKit

/// The note's checkbox (`NoteLayoutManager.drawCheckbox`) for SwiftUI
/// rows: the same box, check and place in the gutter, so a task reads the
/// same in the Backlog as in the note (council round 5).
struct Checkbox: View {
    var checked: Bool

    static let box: CGFloat = 18
    static let cornerRadius: CGFloat = 5.5
    /// The box sits 1 pt inside the gutter, so its stroke ends on the margin.
    static let inset: CGFloat = 1
    /// From the view's edge to the words: the note's gutter in all.
    static let gap = NoteStyle.gutter - box - inset * 2

    /// The tick's three points inside a box.
    static func check(in box: CGRect) -> [CGPoint] {
        [
            CGPoint(x: box.minX + 4.5, y: box.midY + 0.5),
            CGPoint(x: box.minX + 7.8, y: box.maxY - 5),
            CGPoint(x: box.maxX - 4.2, y: box.minY + 5.2),
        ]
    }

    /// Centres the box on a 17 pt line, as the note does.
    static func baseline(_ dimensions: ViewDimensions) -> CGFloat {
        dimensions.height / 2 + 5
    }

    var body: some View {
        Canvas { context, _ in
            let rect = CGRect(x: Self.inset, y: Self.inset, width: Self.box, height: Self.box)
            let path = Path(roundedRect: rect, cornerRadius: Self.cornerRadius)
            if checked {
                context.fill(path, with: .color(Theme.amber))
                var tick = Path()
                tick.addLines(Self.check(in: rect))
                context.stroke(tick, with: .color(Theme.amberInk), style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
            } else {
                context.stroke(path, with: .color(Theme.muted), lineWidth: 1.5)
            }
        }
        .frame(width: Self.box + Self.inset * 2, height: Self.box + Self.inset * 2)
    }
}

enum Rich {
    /// Inline runs as styled text: bold, italic, code and links the way the
    /// desk's conceal mode shows them.
    static func text(_ runs: [InlineRun]) -> AttributedString {
        var output = AttributedString()
        for run in runs where !run.comment {
            var piece = AttributedString(run.text)
            var intent: InlinePresentationIntent = []
            if run.bold { intent.insert(.stronglyEmphasized) }
            if run.italic { intent.insert(.emphasized) }
            if run.code { intent.insert(.code) }
            if run.strike { intent.insert(.strikethrough) }
            if !intent.isEmpty { piece.inlinePresentationIntent = intent }
            switch run.link {
            case .note?: piece.foregroundColor = Theme.amber
            case .web?: piece.foregroundColor = Theme.cal
            case nil: break
            }
            output += piece
        }
        return output
    }
}

/// The desk hashes a subsection's name into its palette (V8 §11.2); the phone
/// does the same over its own few tones, so a section keeps one colour.
enum PlannerPalette {
    static let uiTones: [UIColor] = [
        Theme.dynamic(dark: 0xC9A27A, light: 0x8A5F33),
        Theme.dynamic(dark: 0x9DB89A, light: 0x4C7350),
        Theme.dynamic(dark: 0xC79AA6, light: 0x8C4A5C),
        Theme.dynamic(dark: 0xA9A2D0, light: 0x5A528F),
        Theme.dynamic(dark: 0x8FBDBE, light: 0x3C7376),
        Theme.dynamic(dark: 0xCFC08A, light: 0x7C6A25),
    ]

    static func color(for name: String) -> Color {
        Color(uiColor(for: name))
    }

    static func uiColor(for name: String) -> UIColor {
        var hash: UInt64 = 0xCBF2_9CE4_8422_2325
        for byte in name.trimmingCharacters(in: .whitespaces).lowercased().utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x100_0000_01B3
        }
        return uiTones[Int(hash % UInt64(uiTones.count))]
    }
}
