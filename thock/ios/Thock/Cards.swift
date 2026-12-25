import SwiftUI
import ThockKit

struct Checkbox: View {
    var checked: Bool
    var size: CGFloat = 20

    var body: some View {
        RoundedRectangle(cornerRadius: size * 0.3)
            .fill(checked ? Theme.amber : .clear)
            // Inside the frame, so the box's edge sits on the text margin.
            .overlay(RoundedRectangle(cornerRadius: size * 0.3).strokeBorder(checked ? Theme.amber : Theme.muted, lineWidth: 1.5))
            .overlay {
                if checked {
                    Image(systemName: "checkmark")
                        .font(.system(size: size * 0.55, weight: .bold))
                        .foregroundStyle(Theme.amberInk)
                }
            }
            .frame(width: size, height: size)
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
