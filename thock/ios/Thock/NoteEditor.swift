import SwiftUI
import ThockKit
import UIKit

/// The day or the week as one document (V64): the note's Markdown in one
/// text view, styled by `NoteSyntax`, saved by `NoteDiff`. Nothing here
/// parses Markdown or decides what a write is; it draws and it listens.

extension NSAttributedString.Key {
    /// Characters drawn as nothing: a marker, or syntax off the active line.
    static let noteHidden = NSAttributedString.Key("thock.note.hidden")
    /// What the gutter draws for the paragraph (`NoteGutter`).
    static let noteGutter = NSAttributedString.Key("thock.note.gutter")
    /// A hairline above the paragraph: a level-2 heading.
    static let noteRule = NSAttributedString.Key("thock.note.rule")
    /// A hairline through the paragraph: a `---` the person wrote.
    static let noteHairline = NSAttributedString.Key("thock.note.hairline")
    /// The agent's block: its grey left rule.
    static let noteAgent = NSAttributedString.Key("thock.note.agent")
    /// Words drawn at the right end of the paragraph's first line.
    static let noteAside = NSAttributedString.Key("thock.note.aside")
    /// The aside counts things still waiting, so it takes amber; a complete
    /// count and the agent's label take the section label's grey.
    static let noteAsideWaiting = NSAttributedString.Key("thock.note.asideWaiting")
    /// The aside is a control (the Journal's *New entry*): amber, as actions are.
    static let noteAsideAction = NSAttributedString.Key("thock.note.asideAction")
    /// A reminder's chip, drawn after the paragraph's last word (`NoteChipBox`).
    static let noteChip = NSAttributedString.Key("thock.note.chip")
    /// A tap target on a line that is not being edited: a time or a link.
    static let noteTap = NSAttributedString.Key("thock.note.tap")
    /// A newline inside a paragraph, drawn as a space: the file keeps its
    /// line breaks, the phone wraps for display only.
    static let noteSoftBreak = NSAttributedString.Key("thock.note.softBreak")
    /// The paragraph the cursor is in, drawn on a raised band.
    static let noteActive = NSAttributedString.Key("thock.note.active")
    /// A table or fenced code: one sunken block with its own padding.
    static let noteBlock = NSAttributedString.Key("thock.note.block")
    /// A table's inner `|`, drawn as a tab to the next column's stop.
    static let noteCellTab = NSAttributedString.Key("thock.note.cellTab")
}

enum NoteGutter: Equatable {
    case task(done: Bool)
    /// An open task whose words are struck: a dash in the box.
    case dropped
    case bullet
    case number(String)
    case quote
}

/// What a tap that is not for the cursor lands on.
enum NoteHit: Equatable {
    case checkbox(line: Int)
    /// A reminder's chip: *Reschedule…*.
    case chip(line: Int)
    case time(line: Int)
    case link(LinkTarget)
    /// The agent's section, which takes no cursor.
    case agent
    /// The Journal label's *New entry*.
    case newJournalEntry
}

final class NoteGutterBox: NSObject {
    let gutter: NoteGutter
    init(_ gutter: NoteGutter) { self.gutter = gutter }
}

final class NoteChipBox: NSObject {
    let text: NSAttributedString
    /// Drawn on a line of its own under the words, when it doesn't fit
    /// after the last word (set once the paragraph is laid out).
    var below = false
    init(_ text: NSAttributedString) { self.text = text }
}

final class NoteLinkBox: NSObject {
    let target: LinkTarget
    init(_ target: LinkTarget) { self.target = target }
}

enum NoteStyle {
    static let gutter: CGFloat = 30
    /// The active paragraph's band: the soft rule's tone, the one token that
    /// sits the same step (about 1.15:1) off the ground in both themes, so
    /// the cue reads alike in the dark and the light (council round 7).
    static let activeBand = Theme.ruleSoftUI
    /// The one indent between the margin and a task's words: a bullet's
    /// words, a quote's and the agent's body all start here, so the page
    /// has three left edges (council round 7).
    static let bulletIndent: CGFloat = 22
    static let nest: CGFloat = 16
    /// How far above a section label's line its rule is drawn, inside the
    /// label's spacing before.
    static let ruleAbove: CGFloat = 20

    static func font(_ size: CGFloat, weight: UIFont.Weight = .regular, italic: Bool = false, style: UIFont.TextStyle = .body) -> UIFont {
        var font = UIFont.systemFont(ofSize: size, weight: weight)
        if italic, let descriptor = font.fontDescriptor.withSymbolicTraits(.traitItalic) {
            font = UIFont(descriptor: descriptor, size: size)
        }
        return UIFontMetrics(forTextStyle: style).scaledFont(for: font)
    }

    static func mono(_ size: CGFloat, weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(for: .monospacedSystemFont(ofSize: size, weight: weight))
    }

    /// The card label, drawn from the person's own letters: small capitals
    /// stand in for `uppercased()`, which would change the text.
    static func label() -> UIFont {
        let base = UIFont.systemFont(ofSize: 15.5, weight: .semibold)
        let descriptor = base.fontDescriptor.addingAttributes([
            .featureSettings: [
                [UIFontDescriptor.FeatureKey.type: kLowerCaseType, UIFontDescriptor.FeatureKey.selector: kLowerCaseSmallCapsSelector],
                [UIFontDescriptor.FeatureKey.type: kUpperCaseType, UIFontDescriptor.FeatureKey.selector: kUpperCaseSmallCapsSelector],
            ],
        ])
        return UIFontMetrics(forTextStyle: .footnote).scaledFont(for: UIFont(descriptor: descriptor, size: 15.5))
    }

    static func paragraph(indent: CGFloat = 0, before: CGFloat = 0, after: CGFloat = 0, line: CGFloat? = nil, tail: CGFloat = 0) -> NSParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.firstLineHeadIndent = indent
        style.headIndent = indent
        style.paragraphSpacingBefore = before
        style.paragraphSpacing = after
        style.lineSpacing = 3
        style.tailIndent = tail
        if let line {
            style.minimumLineHeight = line
            style.maximumLineHeight = line
            style.lineSpacing = 0
        }
        return style
    }

    /// The words of each cell of a table row, as ranges of the line: what
    /// lies between its pipes, without the spaces around it. An empty cell
    /// is an empty range where its words would start.
    static func tableCells(_ text: String) -> [NSRange] {
        let units = Array(text.utf16)
        var pipes: [Int] = []
        var index = 0
        while index < units.count {
            if units[index] == 92 { index += 2; continue }
            if units[index] == 124 { pipes.append(index) }
            index += 1
        }
        guard let first = pipes.first else { return [] }
        let leadingOnly = units[..<first].allSatisfy { $0 == 32 || $0 == 9 }
        var bounds = leadingOnly ? pipes : [-1] + pipes
        if let last = pipes.last, !units[(last + 1)...].allSatisfy({ $0 == 32 || $0 == 9 }) {
            bounds.append(units.count)
        }
        var cells: [NSRange] = []
        for (left, right) in zip(bounds, bounds.dropFirst()) {
            var from = left + 1
            var to = right
            while from < to, units[from] == 32 || units[from] == 9 { from += 1 }
            while to > from, units[to - 1] == 32 || units[to - 1] == 9 { to -= 1 }
            cells.append(NSRange(location: from, length: to - from))
        }
        return cells
    }

    /// A cell of the row under a table's header made only of `-` and `:`.
    static func isTableDelimiter(_ text: String, _ cell: NSRange) -> Bool {
        let words = (text as NSString).substring(with: cell)
        return words.contains("-") && words.allSatisfy { $0 == "-" || $0 == ":" }
    }

    /// The pipe between two cells, as an offset in the line.
    static func pipe(in text: String, between from: Int, and to: Int) -> Int? {
        let units = Array(text.utf16)
        return (from..<min(to, units.count)).first { units[$0] == 124 }
    }

    /// The face of a shown list marker: the file's own characters, condensed
    /// so `- [ ]` fits the checkbox's column without squeezing a hyphen into
    /// a dash or the space out of the brackets (council round 4).
    /// Medium, so the shown marker holds its secondary grey: condensed
    /// regular strokes thinned it to near nothing on the light band
    /// (council round 7).
    static func leadFont() -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(for: .systemFont(ofSize: 15, weight: .medium, width: .condensed))
    }

    /// The kerning that makes a shown lead (`  - [ ] `) exactly as wide as
    /// what it stands in for: the nesting, then the marker's column, the
    /// marker drawn at its own widths when it fits with a gap before the
    /// words, and narrower only when it would not.
    static func leadKerns(_ lead: String, column: CGFloat, total: CGFloat, font: UIFont) -> [(NSRange, CGFloat)] {
        let units = Array(lead.utf16)
        guard !units.isEmpty else { return [] }
        let widths = units.map { unit in
            (String(utf16CodeUnits: [unit], count: 1) as NSString).size(withAttributes: [.font: font]).width
        }
        let isSpace: (UInt16) -> Bool = { $0 == 32 || $0 == 9 }
        let leading = units.prefix(while: isSpace).count
        let visibleEnd = (units.lastIndex { !isSpace($0) } ?? (leading - 1)) + 1
        let visible = max(visibleEnd - leading, 0)
        let trailing = units.count - max(visibleEnd, leading)
        let markerColumn = min(column, total)
        var kerns: [(NSRange, CGFloat)] = []
        if leading > 0 {
            let target = max(total - markerColumn, 0) / CGFloat(leading)
            for offset in 0..<leading {
                kerns.append((NSRange(location: offset, length: 1), target - widths[offset]))
            }
        }
        let gap: CGFloat = trailing > 0 ? 6 : 0
        let room = max(markerColumn - gap, 0)
        var drawn: CGFloat = 0
        if visible > 0 {
            let marker = leading..<(leading + visible)
            let natural = marker.reduce(0) { $0 + widths[$1] }
            var scale: (glyph: CGFloat, space: CGFloat) = (1, 1)
            let spaceWidth = marker.filter { isSpace(units[$0]) }.reduce(0) { $0 + widths[$1] }
            if natural < room, spaceWidth > 0 {
                // A condensed space is a sliver; spare room in the column goes
                // to the spaces, up to twice their width, so `[ ]` reads open.
                scale.space = min((spaceWidth + room - natural) / spaceWidth, 2)
            } else if natural > room {
                // When the marker must narrow, its inner spaces give way first.
                let glyphs = natural - spaceWidth
                let spaceRoom = max(room - glyphs, min(spaceWidth, 2))
                scale.space = spaceWidth > 0 ? min(spaceRoom / spaceWidth, 1) : 1
                scale.glyph = glyphs > 0 ? max(room - spaceWidth * scale.space, 0) / glyphs : 1
            }
            for offset in marker {
                let width = widths[offset] * (isSpace(units[offset]) ? scale.space : scale.glyph)
                drawn += width
                if width != widths[offset] {
                    kerns.append((NSRange(location: offset, length: 1), width - widths[offset]))
                }
            }
        }
        if trailing > 0 {
            let target = max(markerColumn - drawn, 0) / CGFloat(trailing)
            for offset in (units.count - trailing)..<units.count {
                kerns.append((NSRange(location: offset, length: 1), target - widths[offset]))
            }
        }
        return kerns
    }

    /// The attributes of one line. `active` is the line the cursor is on,
    /// which shows its syntax; a protected line never does.
    static func attributes(for line: SyntaxLine, active: Bool, groupColor: (String) -> UIColor) -> (base: [NSAttributedString.Key: Any], runs: [(NSRange, [NSAttributedString.Key: Any])]) {
        let showsSyntax = active && !line.isProtected
        // The active line shows its list marker or stamp as typed. A list
        // marker fills exactly the gutter the checkbox or bullet leaves, so the
        // words never move on focus (council round 2).
        let hasStamp = line.spans.contains { $0.style == .stamp }
        let revealsLead = showsSyntax && line.contentStart > 0 && (line.kind.isListItem || line.kind == .quote || hasStamp)
        let leadAttributes: [NSAttributedString.Key: Any] = hasStamp
            ? [.foregroundColor: Theme.mutedUI]
            : [.font: leadFont(), .foregroundColor: Theme.mutedUI]
        var base: [NSAttributedString.Key: Any] = [.font: font(17), .foregroundColor: Theme.inkUI]
        var runs: [(NSRange, [NSAttributedString.Key: Any])] = []
        let length = line.text.utf16.count
        let agentInset: CGFloat = line.role == .agent ? bulletIndent : 0
        var indent = agentInset
        var textColor = Theme.inkUI
        var size: CGFloat = 17
        var weight: UIFont.Weight = .regular
        var bodyFont = font(17)

        switch line.kind {
        case .heading(let level):
            // The agent's labels sit on the page margin under a rule, like any
            // section's; only its body is set in beside its bar (council
            // round 6).
            if line.role == .agent { indent = 0 }
            switch level {
            case 1:
                if line.role == .agent {
                    bodyFont = label()
                    textColor = Theme.mutedUI
                    base[.kern] = 1.1
                    base[.noteRule] = true
                    base[.paragraphStyle] = paragraph(indent: indent, before: 26, after: 0)
                    base[.noteAside] = "written by Thock"
                } else {
                    bodyFont = Theme.serifUI(22, weight: 600, style: .title2)
                    size = 22
                    weight = .semibold
                    base[.paragraphStyle] = paragraph(indent: indent, before: 10, after: 4)
                }
            case 2:
                bodyFont = label()
                textColor = Theme.mutedUI
                base[.kern] = 1.1
                base[.noteRule] = true
                // More room between the rule and the label than between the
                // label and its first line: the label heads what follows
                // (council round 6).
                base[.paragraphStyle] = paragraph(indent: indent, before: 26, after: 0)
            case 3:
                size = 13
                weight = .semibold
                bodyFont = font(13, weight: .semibold)
                let name = String(line.text.drop { $0 == "#" || $0 == " " })
                textColor = line.role == .calendar ? Theme.calUI : line.role == .reminders ? Theme.amberUI : groupColor(name)
                // More room above than below, so the label binds to its
                // rows; the blank line under it is closed up too (council
                // round 8).
                base[.paragraphStyle] = paragraph(indent: indent, before: 12, after: 4)
            default:
                size = 15
                weight = .semibold
                bodyFont = font(15, weight: .semibold)
                textColor = Theme.mutedUI
                base[.paragraphStyle] = paragraph(indent: indent, before: 8)
            }
        case .task(let done):
            indent += gutter + CGFloat(line.depth) * nest
            base[.paragraphStyle] = paragraph(indent: indent, before: 4, after: 4)
            base[.noteGutter] = NoteGutterBox(line.isDropped ? .dropped : .task(done: done))
            if line.isDropped {
                textColor = Theme.mutedUI
            }
            if done {
                textColor = Theme.mutedUI
                // The time stays readable: only the words are struck.
                var start = line.contentStart
                if let time = line.spans.first(where: { $0.style == .time && $0.range.start == line.contentStart }) {
                    start = time.range.end
                    let units = Array(line.text.utf16)
                    while start < units.count, units[start] == 32 { start += 1 }
                }
                runs.append((NSRange(location: start, length: max(line.strikeEnd - start, 0)), [.strikethroughStyle: NSUnderlineStyle.single.rawValue, .strikethroughColor: Theme.mutedUI]))
            }
        case .bullet:
            indent += bulletIndent + CGFloat(line.depth) * nest
            base[.paragraphStyle] = paragraph(indent: indent, before: 3, after: 3)
            base[.noteGutter] = NoteGutterBox(.bullet)
        case .numbered(let marker):
            indent += gutter + CGFloat(line.depth) * nest
            base[.paragraphStyle] = paragraph(indent: indent, before: 2, after: 2)
            base[.noteGutter] = NoteGutterBox(.number(marker))
        case .quote:
            indent += bulletIndent + CGFloat(line.depth) * nest
            textColor = Theme.mutedUI
            base[.paragraphStyle] = paragraph(indent: indent)
            base[.noteGutter] = NoteGutterBox(.quote)
        case .hint:
            size = 15
            bodyFont = font(15, italic: true)
            textColor = Theme.mutedUI
            base[.paragraphStyle] = paragraph(indent: indent)
        case .blank:
            base[.paragraphStyle] = active ? paragraph(indent: indent) : paragraph(indent: indent, line: 9)
        case .rule:
            if active {
                textColor = Theme.dimUI
                base[.paragraphStyle] = paragraph(indent: indent)
            } else if line.drawsRule {
                // A rule of the person's draws as one; the section closer
                // before a heading draws nothing, the heading has its line.
                bodyFont = font(2)
                base[.paragraphStyle] = paragraph(indent: indent, line: 17)
                base[.noteHairline] = true
            } else {
                bodyFont = font(2)
                base[.paragraphStyle] = paragraph(indent: indent, line: 2)
            }
        case .comment:
            if active {
                bodyFont = mono(13)
                textColor = Theme.dimUI
                base[.paragraphStyle] = paragraph(indent: indent)
            } else {
                bodyFont = font(2)
                base[.paragraphStyle] = paragraph(indent: indent, line: 2)
            }
        case .code, .table:
            bodyFont = mono(14)
            textColor = Theme.mutedUI
            base[.noteBlock] = true
            base[.paragraphStyle] = paragraph(indent: indent + 12, tail: -12)
        case .paragraph:
            base[.paragraphStyle] = paragraph(indent: indent)
        }
        var isHeading = false
        if case .heading = line.kind { isHeading = true }
        if line.role == .agent, !isHeading {
            base[.noteAgent] = true
            if line.kind != .blank, let style = base[.paragraphStyle] as? NSParagraphStyle, let copy = style.mutableCopy() as? NSMutableParagraphStyle {
                copy.paragraphSpacing = max(copy.paragraphSpacing, 10)
                base[.paragraphStyle] = copy
            }
            size = 16
            bodyFont = font(16)
        }
        base[.font] = bodyFont
        base[.foregroundColor] = textColor

        for span in line.spans {
            let range = NSRange(location: span.range.start, length: span.range.length)
            switch span.style {
            case .bold:
                runs.append((range, [.font: font(size, weight: .semibold)]))
            case .italic:
                runs.append((range, [.font: font(size, weight: weight, italic: true)]))
            case .code:
                // In a hint the example reads as part of the hint.
                // In the hint the example is part of the sentence: the hint's
                // own italic, so its dashes don't read as a code block's.
                if line.kind != .hint {
                    runs.append((range, [.font: mono(size - 2), .backgroundColor: Theme.sunkenUI]))
                }
            case .strike:
                runs.append((range, [.strikethroughStyle: NSUnderlineStyle.single.rawValue, .strikethroughColor: Theme.dimUI]))
            case .link(let target):
                let color: UIColor
                if case .note = target { color = Theme.amberUI } else { color = Theme.calUI }
                runs.append((range, [.foregroundColor: color, .noteTap: NoteLinkBox(target)]))
            case .time:
                let done = line.kind == .task(done: true)
                let color = done ? Theme.mutedUI : (line.role == .calendar || line.text.contains("<!--gcal:") ? Theme.calUI : Theme.amberUI)
                runs.append((range, [.font: mono(14, weight: .medium), .foregroundColor: color, .noteTap: "time" as NSString]))
            case .stamp:
                // The smallest text takes the section label's grey: dim is too
                // faint at 13 pt in the dark (council round 4).
                runs.append((range, [.font: font(13, weight: .semibold), .foregroundColor: Theme.mutedUI, .kern: 0.4]))
                // The ` · ` after it is hidden; the gap is drawn as spacing.
                if !revealsLead {
                    runs.append((NSRange(location: range.location + range.length - 1, length: 1), [.kern: 9]))
                }
            case .comment:
                runs.append((range, [.font: mono(12), .foregroundColor: Theme.dimUI]))
            }
        }
        // A hidden character takes no room, kerning included.
        let hidden: [NSAttributedString.Key: Any] = [.noteHidden: true, .kern: 0]
        for range in line.marker {
            let revealed = revealsLead && range.end <= line.contentStart
            runs.append((NSRange(location: range.start, length: range.length), revealed ? leadAttributes : hidden))
        }
        if revealsLead, !hasStamp, let style = base[.paragraphStyle] as? NSParagraphStyle,
           let copy = style.mutableCopy() as? NSMutableParagraphStyle
        {
            let lead = (line.text as NSString).substring(to: min(line.contentStart, (line.text as NSString).length))
            let column: CGFloat
            switch line.kind {
            case .bullet, .quote: column = bulletIndent
            default: column = gutter
            }
            for (range, kern) in leadKerns(lead, column: column, total: style.headIndent - agentInset, font: leadFont()) {
                runs.append((range, [.kern: kern]))
            }
            copy.firstLineHeadIndent = agentInset
            base[.paragraphStyle] = copy
            base.removeValue(forKey: .noteGutter)
        }
        if active {
            base[.noteActive] = true
        }
        if line.kind == .rule || line.kind == .comment, !active {
            runs.append((NSRange(location: 0, length: length), hidden))
        }
        for range in line.syntax {
            let nsRange = NSRange(location: range.start, length: range.length)
            if showsSyntax {
                runs.append((nsRange, [.foregroundColor: Theme.dimUI]))
            } else {
                runs.append((nsRange, hidden))
            }
        }
        // A reminder's chip stands in for its token off the active line: after
        // the last word when it fits there, otherwise on a line of its own
        // (`NoteEditorController.placeChips`).
        if let chip = line.chip, !showsSyntax {
            let color: UIColor
            switch chip.state {
            case .upcoming, .today: color = Theme.amberUI
            case .overdue: color = Theme.warnUI
            case .closed, .noDay: color = Theme.dimUI
            }
            let label = line.role == .reminders ? chip.label : "⏰ " + chip.label
            let text = NSAttributedString(string: label, attributes: [.font: font(13, weight: .medium), .foregroundColor: color])
            base[.noteChip] = NoteChipBox(text)
        }
        return (base, runs)
    }
}

/// Draws what the text holds only as syntax: checkboxes, bullets, numbers,
/// the quote's rule, the hairline over a section, the agent's block.
final class NoteLayoutManager: NSLayoutManager, NSLayoutManagerDelegate {
    /// Where each paragraph's chip was last drawn, by the paragraph's first
    /// character, in container coordinates: what a tap on it hits.
    var chipRects: [Int: CGRect] = [:]
    static let asideFont = UIFont.systemFont(ofSize: 13, weight: .medium)
    static let newJournalEntry = "+ New entry"

    override init() {
        super.init()
        delegate = self
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    func layoutManager(_ layoutManager: NSLayoutManager, shouldUse action: NSLayoutManager.ControlCharacterAction, forControlCharacterAt charIndex: Int) -> NSLayoutManager.ControlCharacterAction {
        if textStorage?.attribute(.noteSoftBreak, at: charIndex, effectiveRange: nil) != nil {
            return .whitespace
        }
        if textStorage?.attribute(.noteCellTab, at: charIndex, effectiveRange: nil) != nil {
            return .horizontalTab
        }
        // Hidden characters keep their place on their own line, with no
        // width. As null glyphs, TextKit hung those starting a line on the
        // line above, and the words lost their paragraph's spacing.
        if textStorage?.attribute(.noteHidden, at: charIndex, effectiveRange: nil) != nil {
            return .zeroAdvancement
        }
        return action
    }

    func layoutManager(
        _ layoutManager: NSLayoutManager,
        shouldGenerateGlyphs glyphs: UnsafePointer<CGGlyph>,
        properties: UnsafePointer<NSLayoutManager.GlyphProperty>,
        characterIndexes: UnsafePointer<Int>,
        font: UIFont,
        forGlyphRange glyphRange: NSRange
    ) -> Int {
        guard let storage = textStorage else { return 0 }
        var hidden = false
        let first = characterIndexes[0]
        let last = characterIndexes[glyphRange.length - 1]
        storage.enumerateAttribute(.noteHidden, in: NSRange(location: first, length: last - first + 1)) { value, _, stop in
            if value != nil {
                hidden = true
                stop.pointee = true
            }
        }
        guard hidden else { return 0 }
        var changed = [NSLayoutManager.GlyphProperty](repeating: [], count: glyphRange.length)
        for index in 0..<glyphRange.length {
            changed[index] = properties[index]
            let character = characterIndexes[index]
            if storage.attribute(.noteHidden, at: character, effectiveRange: nil) != nil {
                changed[index] = .controlCharacter
            }
        }
        changed.withUnsafeBufferPointer { buffer in
            setGlyphs(glyphs, properties: buffer.baseAddress!, characterIndexes: characterIndexes, font: font, forGlyphRange: glyphRange)
        }
        return glyphRange.length
    }

    override func drawBackground(forGlyphRange glyphsToShow: NSRange, at origin: CGPoint) {
        guard let storage = textStorage, let container = textContainers.first else {
            super.drawBackground(forGlyphRange: glyphsToShow, at: origin)
            return
        }
        drawAgentBlocks(in: storage, container: container, origin: origin)
        drawBands(.noteActive, in: storage, container: container, origin: origin, color: NoteStyle.activeBand, outset: 6, padding: 2)
        drawBands(.noteBlock, in: storage, container: container, origin: origin, color: Theme.sunkenUI, outset: 0, padding: 6)
        super.drawBackground(forGlyphRange: glyphsToShow, at: origin)
        let string = storage.string as NSString
        guard string.length > 0 else { return }
        let characters = characterRange(forGlyphRange: glyphsToShow, actualGlyphRange: nil)
        string.enumerateSubstrings(in: string.paragraphRange(for: characters), options: [.byParagraphs, .substringNotRequired]) { _, _, enclosing, _ in
            guard enclosing.length > 0 else { return }
            let glyphs = self.glyphRange(forCharacterRange: enclosing, actualCharacterRange: nil)
            guard glyphs.length > 0 else { return }
            // Hidden glyphs at a line's start can sit on the line before;
            // the first drawn one is on the paragraph's own first line.
            var visible = enclosing.location
            while visible < enclosing.location + enclosing.length - 1, storage.attribute(.noteHidden, at: visible, effectiveRange: nil) != nil {
                visible += 1
            }
            let anchor = self.glyphIndexForCharacter(at: visible)
            let first = self.lineFragmentRect(forGlyphAt: anchor, effectiveRange: nil)
            let used = self.lineFragmentUsedRect(forGlyphAt: anchor, effectiveRange: nil)
            let attributes = storage.attributes(at: enclosing.location, effectiveRange: nil)
            let style = attributes[.paragraphStyle] as? NSParagraphStyle
            if let hairline = attributes[.noteHairline] {
                // A table's hairline ends at its last column; a rule spans the column.
                let indent = style?.headIndent ?? 0
                let width = (hairline as? NSNumber).map { CGFloat($0.doubleValue) } ?? container.size.width - indent
                Theme.ruleUI.setFill()
                UIBezierPath(rect: CGRect(x: origin.x + indent, y: origin.y + first.midY, width: min(width, container.size.width - indent), height: 1)).fill()
            }
            if attributes[.noteRule] != nil {
                Theme.ruleUI.setFill()
                UIBezierPath(rect: CGRect(x: origin.x, y: origin.y + used.minY - NoteStyle.ruleAbove, width: container.size.width, height: 1)).fill()
            }
            if let aside = attributes[.noteAside] as? String {
                let font = Self.asideFont
                let color = attributes[.noteAsideWaiting] != nil || attributes[.noteAsideAction] != nil ? Theme.amberUI : Theme.mutedUI
                let text = NSAttributedString(string: aside, attributes: [.font: font, .foregroundColor: color])
                let size = text.size()
                // The agent's label ends on the column's edge, as the planner's
                // count does; only the rule is inset (council round 3).
                text.draw(at: CGPoint(x: origin.x + container.size.width - size.width, y: origin.y + used.midY - size.height / 2))
            }
            if let chip = attributes[.noteChip] as? NoteChipBox {
                var last = NSMaxRange(enclosing) - 1
                while last > visible, storage.attribute(.noteHidden, at: last, effectiveRange: nil) != nil || (storage.string as NSString).character(at: last) == 10 {
                    last -= 1
                }
                let lineRect = self.lineFragmentUsedRect(forGlyphAt: self.glyphIndexForCharacter(at: last), effectiveRange: nil)
                let size = chip.text.size()
                let point = chip.below
                    ? CGPoint(x: (style?.headIndent ?? 0), y: lineRect.maxY + 3)
                    : CGPoint(x: lineRect.maxX + 8, y: lineRect.maxY - size.height - 4)
                chip.text.draw(at: CGPoint(x: origin.x + point.x, y: origin.y + point.y))
            }
            guard let box = attributes[.noteGutter] as? NoteGutterBox, let style else { return }
            let font = (attributes[.font] as? UIFont) ?? NoteStyle.font(17)
            let lineHeight = min(used.height, font.lineHeight + 2)
            let centre = origin.y + used.minY + lineHeight / 2
            let left = origin.x + style.headIndent
            switch box.gutter {
            case .task(let done):
                let box = CGRect(x: left - NoteStyle.gutter + Checkbox.inset, y: centre - Checkbox.box / 2, width: Checkbox.box, height: Checkbox.box)
                Self.drawCheckbox(in: box, done: done)
            case .dropped:
                let box = CGRect(x: left - NoteStyle.gutter + Checkbox.inset, y: centre - Checkbox.box / 2, width: Checkbox.box, height: Checkbox.box)
                Self.drawCheckbox(in: box, done: false)
                Theme.mutedUI.setFill()
                UIBezierPath(roundedRect: CGRect(x: box.minX + 5, y: box.midY - 0.75, width: box.width - 10, height: 1.5), cornerRadius: 0.75).fill()
            case .bullet:
                Theme.mutedUI.setFill()
                UIBezierPath(ovalIn: CGRect(x: left - NoteStyle.bulletIndent + 6, y: centre - 2.5, width: 5, height: 5)).fill()
            case .number(let marker):
                let text = NSAttributedString(string: marker, attributes: [.font: NoteStyle.font(16), .foregroundColor: Theme.mutedUI])
                let size = text.size()
                text.draw(at: CGPoint(x: left - size.width - 8, y: centre - size.height / 2))
            case .quote:
                // The words' own lines, not the spacing below them: a bar
                // reaching into the gap ran on into the line under the quote
                // (council round 6).
                var area = used
                self.enumerateLineFragments(forGlyphRange: NSRange(location: anchor, length: max(NSMaxRange(glyphs) - anchor, 1))) { _, usedRect, _, _, _ in
                    area = area.union(usedRect)
                }
                Theme.ruleUI.setFill()
                UIBezierPath(rect: CGRect(x: left - NoteStyle.bulletIndent, y: origin.y + area.minY + 1, width: 2, height: area.height - 2)).fill()
            }
        }
    }

    static func drawCheckbox(in box: CGRect, done: Bool) {
        let path = UIBezierPath(roundedRect: box, cornerRadius: Checkbox.cornerRadius)
        if done {
            Theme.amberUI.setFill()
            path.fill()
            let check = UIBezierPath()
            let points = Checkbox.check(in: box)
            check.move(to: points[0])
            points.dropFirst().forEach { check.addLine(to: $0) }
            check.lineWidth = 2
            check.lineCapStyle = .round
            check.lineJoinStyle = .round
            Theme.amberInkUI.setStroke()
            check.stroke()
        } else {
            Theme.mutedUI.setStroke()
            path.lineWidth = 1.5
            path.stroke()
        }
    }

    /// One rounded band behind each run of paragraphs carrying `key`: the
    /// active paragraph, or a table or code block. `outset` reaches past the
    /// text's margins, `padding` above the first line and below the last.
    private func drawBands(_ key: NSAttributedString.Key, in storage: NSTextStorage, container: NSTextContainer, origin: CGPoint, color: UIColor, outset: CGFloat, padding: CGFloat) {
        var bands: [CGRect] = []
        storage.enumerateAttribute(key, in: NSRange(location: 0, length: storage.length)) { value, range, _ in
            guard value != nil else { return }
            var start = range.location
            while start < NSMaxRange(range) - 1, storage.attribute(.noteHidden, at: start, effectiveRange: nil) != nil { start += 1 }
            var end = NSMaxRange(range)
            // The run's closing newline would reach the next line's fragment.
            if end > start + 1, (storage.string as NSString).character(at: end - 1) == 10 { end -= 1 }
            let glyphs = self.glyphRange(forCharacterRange: NSRange(location: start, length: max(end - start, 0)), actualCharacterRange: nil)
            var area: CGRect?
            if glyphs.length == 0 {
                // An empty last line has no glyph; its band is the extra fragment.
                let extra = self.extraLineFragmentRect
                if extra.height > 0 { area = extra }
            } else {
                self.enumerateLineFragments(forGlyphRange: glyphs) { _, used, _, _, _ in
                    area = area.map { $0.union(used) } ?? used
                }
            }
            guard let area else { return }
            bands.append(CGRect(x: -outset, y: area.minY - padding, width: container.size.width + outset * 2, height: area.height + padding * 2))
        }
        color.setFill()
        for band in bands {
            UIBezierPath(roundedRect: band.offsetBy(dx: origin.x, dy: origin.y), cornerRadius: 8).fill()
        }
    }

    /// The agent's sections as a quoted part of the file: a grey bar beside
    /// the body, heavier than a quote's so the two don't read alike, and no
    /// ground of their own (council rounds 2 and 6). The label above is a
    /// section's, on the margin.
    private func drawAgentBlocks(in storage: NSTextStorage, container: NSTextContainer, origin: CGPoint) {
        var blocks: [CGRect] = []
        storage.enumerateAttribute(.noteAgent, in: NSRange(location: 0, length: storage.length)) { value, range, _ in
            guard value != nil else { return }
            // The heading's hidden `# ` can sit on the line above; the block
            // starts at its first drawn character.
            var start = range.location
            while start < NSMaxRange(range) - 1, storage.attribute(.noteHidden, at: start, effectiveRange: nil) != nil { start += 1 }
            let glyphs = self.glyphRange(forCharacterRange: NSRange(location: start, length: NSMaxRange(range) - start), actualCharacterRange: nil)
            var area: CGRect?
            self.enumerateLineFragments(forGlyphRange: glyphs) { _, used, _, _, _ in
                // A blank line at either end draws no bar of its own.
                guard used.height > 0, used.width > 1 else { return }
                // From the first words' line to the last's, clear of the
                // label above it (council round 6).
                let line = CGRect(x: 0, y: used.minY + 2, width: container.size.width, height: used.height - 2)
                area = area.map { $0.union(line) } ?? line
            }
            if let area { blocks.append(area) }
        }
        for block in blocks {
            let rect = block.offsetBy(dx: origin.x, dy: origin.y)
            // The section labels' grey, as its tag: amber is for actions and
            // what waits (council round 5).
            Theme.mutedUI.setFill()
            UIBezierPath(roundedRect: CGRect(x: rect.minX, y: rect.minY, width: 3, height: rect.height), cornerRadius: 1.5).fill()
        }
    }
}

final class NoteTextView: UITextView {
    let layout = NoteLayoutManager()
    let tap = UITapGestureRecognizer()
    var header: UIView?
    var hitTest: ((CGPoint) -> NoteHit?)?
    /// Where and when the last touch came down, for caret placement.
    var lastTouch: (point: CGPoint, at: Date)?

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        if event?.type == .touches, self.point(inside: point, with: event) {
            lastTouch = (point, Date())
        }
        return super.hitTest(point, with: event)
    }

    init() {
        let storage = NSTextStorage()
        let container = NSTextContainer(size: CGSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        container.widthTracksTextView = true
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        super.init(frame: .zero, textContainer: container)
        backgroundColor = Theme.groundUI
        tintColor = Theme.amberUI
        textContainer.lineFragmentPadding = 0
        textContainerInset = UIEdgeInsets(top: 0, left: 22, bottom: 120, right: 22)
        keyboardDismissMode = .interactive
        alwaysBounceVertical = true
        autocorrectionType = .default
        smartQuotesType = .no
        smartDashesType = .no
        // UIKit's smart delete removes a space it thinks is left over; in the
        // Markdown source that space can be the one that makes `- [ ] ` a
        // task (round 6).
        smartInsertDeleteType = .no
        linkTextAttributes = [:]
        adjustsFontForContentSizeCategory = true
        addGestureRecognizer(tap)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    /// Taps on a checkbox, a time, a link or the agent's block are ours: the
    /// text view's own recognisers don't start, so the cursor stays put.
    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        let hit = hitTest?(gestureRecognizer.location(in: self))
        if gestureRecognizer === tap { return hit != nil }
        if hit != nil, gestureRecognizer is UITapGestureRecognizer || gestureRecognizer is UILongPressGestureRecognizer {
            if case .agent = hit {} else if gestureRecognizer is UILongPressGestureRecognizer { return super.gestureRecognizerShouldBegin(gestureRecognizer) }
            return false
        }
        return super.gestureRecognizerShouldBegin(gestureRecognizer)
    }

    /// While the note is being read, not written, VoiceOver gets its lines
    /// as drawn; while writing, the text view's own reading of the source.
    var readingElements: (() -> [Any])?

    override var isAccessibilityElement: Bool {
        get { isFirstResponder ? super.isAccessibilityElement : false }
        set { super.isAccessibilityElement = newValue }
    }

    /// Built once per change of the text: VoiceOver walks them by index
    /// and must see the same elements on every call.
    var cachedElements: [Any]?

    override var accessibilityElements: [Any]? {
        get {
            guard !isFirstResponder else { return super.accessibilityElements }
            if cachedElements == nil { cachedElements = readingElements?() }
            return cachedElements
        }
        set { super.accessibilityElements = newValue }
    }

    /// Called when the text container's width changes: on the first layout
    /// it is still 0, and chips placed then were placed against nothing.
    var onWidthChange: (() -> Void)?
    private var placedWidth: CGFloat = 0

    override func layoutSubviews() {
        super.layoutSubviews()
        let width = textContainer.size.width
        if width > 0, abs(width - placedWidth) > 0.5 {
            placedWidth = width
            DispatchQueue.main.async { [weak self] in self?.onWidthChange?() }
        }
        guard let header else { return }
        let size = header.sizeThatFits(CGSize(width: bounds.width, height: .greatestFiniteMagnitude))
        header.frame = CGRect(x: 0, y: 0, width: bounds.width, height: size.height)
        if abs(textContainerInset.top - size.height) > 0.5 {
            textContainerInset.top = size.height
        }
    }

    /// The caret spans the line's own font, on its baseline: UIKit's follows
    /// the line box, which a trailing emoji makes taller than the active
    /// band (council round 5).
    override func caretRect(for position: UITextPosition) -> CGRect {
        let rect = super.caretRect(for: position)
        let index = offset(from: beginningOfDocument, to: position)
        guard index >= 0, index < textStorage.length else { return rect }
        var font = (textStorage.attribute(.font, at: index, effectiveRange: nil) as? UIFont) ?? (typingAttributes[.font] as? UIFont)
        if font?.fontName.contains("Emoji") == true {
            font = typingAttributes[.font] as? UIFont
        }
        guard let font else { return rect }
        let glyph = layout.glyphIndexForCharacter(at: index)
        let fragment = layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
        let top = textContainerInset.top + fragment.minY
        // At a wrap the caret can be drawn on the line before the character's.
        guard rect.midY > top, rect.midY < top + fragment.height else { return rect }
        let baseline = top + layout.location(forGlyphAt: glyph).y
        let height = font.ascender - font.descender
        return CGRect(x: rect.minX, y: baseline - font.ascender, width: rect.width, height: height)
    }

    /// The paragraph range of each line of the text, without its newline.
    var lineRanges: [NSRange] {
        let string = textStorage.string as NSString
        var ranges: [NSRange] = []
        var location = 0
        while location <= string.length {
            let rest = NSRange(location: location, length: string.length - location)
            let newline = string.range(of: "\n", options: [], range: rest)
            if newline.location == NSNotFound {
                ranges.append(NSRange(location: location, length: string.length - location))
                break
            }
            ranges.append(NSRange(location: location, length: newline.location - location))
            location = newline.location + 1
        }
        return ranges
    }

    func line(at location: Int, in ranges: [NSRange]) -> Int {
        ranges.lastIndex { $0.location <= location } ?? 0
    }

    func characterIndex(at point: CGPoint) -> Int? {
        let inContainer = CGPoint(x: point.x - textContainerInset.left, y: point.y - textContainerInset.top)
        guard textStorage.length > 0 else { return nil }
        var fraction: CGFloat = 0
        let glyph = layout.glyphIndex(for: inContainer, in: textContainer, fractionOfDistanceThroughGlyph: &fraction)
        let rect = layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
        guard inContainer.y >= rect.minY, inContainer.y <= rect.maxY else { return nil }
        return layout.characterIndexForGlyph(at: glyph)
    }
}

/// Everything the editor does between the text view and the vault.
@MainActor
final class NoteEditorController: NSObject, UITextViewDelegate {
    let note: NoteID
    let textView = NoteTextView()
    weak var model: AppModel?

    /// The note as the store held it when the editor last opened, saved or
    /// merged: what the next save is diffed against.
    private(set) var base = ""
    /// The title and front matter, above what the text view holds.
    private var prefix = ""
    private var reading = NoteReading(lines: [], bodyStart: 0, protectedRuns: []) {
        didSet { readText = text }
    }
    /// The text `reading` was read from.
    private var readText = ""

    /// UIKit reports a new selection before the edit that moved it: the
    /// caret rules must not judge a fresh keystroke by the line before it.
    private func readIfStale() {
        let current = text
        if current != readText { reading = readNote(current) }
    }
    private var activeLine: Int?
    private var enteredText: String?
    private var applying = false
    private var saveTask: Task<Void, Never>?
    /// A journal line whose first letter was just typed, to stamp.
    private var stampLine: Int?
    /// Where a space goes after a letter typed against a reminder token.
    private var spaceAt: Int?
    /// The caret came into the Journal from elsewhere since the last stamp:
    /// the next new paragraph there is a new moment (V64 §6 rule 4).
    private var arrivedInJournal = false
    /// Where the caret was before this change of selection.
    private var lastCaret: Int?
    /// The unsavable changes already told about, by their lines: a new one
    /// is said, one that only moved is not said again.
    private var refusedTold: Set<[String]> = []
    private var bar: NoteBar?

    init(note: NoteID, model: AppModel) {
        self.note = note
        self.model = model
        super.init()
        textView.delegate = self
        textView.hitTest = { [weak self] point in self?.hit(at: point) }
        textView.readingElements = { [weak self] in self?.accessibilityLines() ?? [] }
        // Chips are placed against the container's width; restyling resets
        // the room they took and places them again (round 5).
        textView.onWidthChange = { [weak self] in self?.restyle() }
        textView.tap.addTarget(self, action: #selector(tapped(_:)))
        let bar = NoteBar(controller: self)
        textView.inputAccessoryView = bar
        self.bar = bar
        load()
    }

    var config: VaultConfig { model?.session?.config ?? VaultConfig(config: nil) }
    var clockNow: String { model?.session?.writes().clock ?? "00:00" }

    /// The note read for drawing, with reminder chips relative to today.
    func readNote(_ text: String) -> NoteReading {
        NoteSyntax.read(text, kind: kind, config: config, day: note.day, today: .today())
    }
    var headerHost: UIHostingController<AnyView>?
    var kind: NoteKind { note.kind }
    var isToday: Bool { note == .day(.today()) }

    /// The whole note as the editor holds it.
    var text: String { prefix + textView.textStorage.string }

    private func load() {
        guard let stored = model?.session?.editorText(note) else { return }
        base = stored
        show(stored)
    }

    /// Puts a whole note in the view, keeping what did not change, so the
    /// cursor and the scroll stay where they were.
    private func show(_ note: String) {
        let next = readNote(note)
        let lines = TextFile(note).lines
        prefix = lines.prefix(next.bodyStart).map { $0.text + $0.terminator }.joined()
        var body = lines.dropFirst(next.bodyStart).map(\.text).joined(separator: "\n")
        if let last = lines.last, !last.terminator.isEmpty, lines.count > next.bodyStart {
            body += "\n"
        }
        let storage = textView.textStorage
        let old = storage.string as NSString
        let new = body as NSString
        if old as String != body {
            var start = 0
            while start < old.length, start < new.length, old.character(at: start) == new.character(at: start) { start += 1 }
            var oldEnd = old.length
            var newEnd = new.length
            while oldEnd > start, newEnd > start, old.character(at: oldEnd - 1) == new.character(at: newEnd - 1) {
                oldEnd -= 1
                newEnd -= 1
            }
            let selection = textView.selectedRange
            applying = true
            storage.replaceCharacters(in: NSRange(location: start, length: oldEnd - start), with: new.substring(with: NSRange(location: start, length: newEnd - start)))
            applying = false
            // The store changed the text outside the undo history; what it
            // holds now names ranges that moved.
            textView.undoManager?.removeAllActions()
            // Going back past it would undo the desk's lines too.
            history.removeAll()
            burstStart = nil
            let delta = (newEnd - start) - (oldEnd - start)
            if selection.location >= oldEnd {
                textView.selectedRange = NSRange(location: selection.location + delta, length: selection.length)
            } else if selection.location > start {
                textView.selectedRange = NSRange(location: min(selection.location, start + (newEnd - start)), length: 0)
            }
        }
        reading = next
        restyle()
    }

    // MARK: Styling

    private func restyle(only lines: Set<Int>? = nil) {
        let storage = textView.textStorage
        let ranges = textView.lineRanges
        let body = Array(reading.lines.dropFirst(reading.bodyStart))
        let isEditing = textView.isFirstResponder
        // A paragraph's lines reveal together: the cursor's line and the
        // lines of the same paragraph around it.
        var active = Set<Int>()
        if isEditing, let line = activeLine, line < body.count {
            active.insert(line)
            // A stamped line starts a paragraph; only unmarked lines go on.
            func paragraph(_ index: Int) -> Bool {
                body.indices.contains(index) && body[index].kind == .paragraph && body[index].role == body[line].role
            }
            if body[line].kind == .paragraph {
                var up = line - 1
                while paragraph(up), body[up + 1].marker.isEmpty { active.insert(up); up -= 1 }
                var down = line + 1
                while paragraph(down), body[down].marker.isEmpty { active.insert(down); down += 1 }
            }
        }
        // What draws nothing above the first line that does (the blank and
        // the `___` under the title) takes no room, so the first rule sits
        // under the chips as close as a label under its rule (council round 5).
        let silent = body.prefix { line in
            line.kind == .blank || line.kind == .comment || (line.kind == .rule && !line.drawsRule)
        }.count
        storage.beginEditing()
        for (index, range) in ranges.enumerated() where lines?.contains(index) ?? true {
            guard index < body.count else {
                storage.setAttributes([.font: NoteStyle.font(17), .foregroundColor: Theme.inkUI, .paragraphStyle: NoteStyle.paragraph()], range: range)
                continue
            }
            let line = body[index]
            let paragraph = NSRange(location: range.location, length: min(range.length + 1, storage.length - range.location))
            let styled = NoteStyle.attributes(for: line, active: active.contains(index)) { name in
                PlannerPalette.uiColor(for: name)
            }
            var base = styled.base
            if index < silent, !active.contains(index) {
                base[.paragraphStyle] = NoteStyle.paragraph(line: 0.1)
            }
            if line.kind == .blank, !active.contains(index), index > 0, body[index - 1].kind == .heading(level: 3) {
                base[.paragraphStyle] = NoteStyle.paragraph(line: 0.1)
            }
            if reading.bodyStart + index == reading.plannerHeading, let count = reading.plannerCount {
                // The planner's own tasks; the calendar's lines are not counted.
                base[.noteAside] = count
                if !reading.plannerComplete { base[.noteAsideWaiting] = true }
            }
            if index == journalEntryLabel {
                base[.noteAside] = NoteLayoutManager.newJournalEntry
                base[.noteAsideAction] = true
            }
            // A table or code block keeps its padding clear of the lines around it.
            if line.kind == .table || line.kind == .code, let style = base[.paragraphStyle] as? NSParagraphStyle,
               let padded = style.mutableCopy() as? NSMutableParagraphStyle
            {
                if index == 0 || body[index - 1].kind != line.kind { padded.paragraphSpacingBefore += 12 }
                if index + 1 >= body.count || body[index + 1].kind != line.kind { padded.paragraphSpacing += 12 }
                base[.paragraphStyle] = padded
            }
            // The line under a quote, once it is written on, sits a blank
            // line's gap below it: a caret straight under the quote's bar read
            // as the bar going on (council round 6).
            if line.kind == .quote, let style = base[.paragraphStyle] as? NSParagraphStyle,
               let spaced = style.mutableCopy() as? NSMutableParagraphStyle,
               index + 1 >= body.count || (body[index + 1].kind != .quote && (body[index + 1].kind != .blank || active.contains(index + 1)))
            {
                spaced.paragraphSpacing = max(spaced.paragraphSpacing, 9)
                base[.paragraphStyle] = spaced
            }
            storage.setAttributes(base, range: paragraph)
            for (runRange, attributes) in styled.runs where runRange.location + runRange.length <= range.length {
                storage.addAttributes(attributes, range: NSRange(location: range.location + runRange.location, length: runRange.length))
            }
            // Two lines of one paragraph, neither being edited, read as one.
            if !active.contains(index), paragraph.length > range.length, range.length > 0, index + 1 < body.count,
               line.kind == .paragraph, body[index + 1].kind == .paragraph, line.role == body[index + 1].role,
               body[index + 1].marker.isEmpty
            {
                storage.addAttribute(.noteSoftBreak, value: true, range: NSRange(location: range.location + range.length, length: 1))
                // The newline takes no room; the word before it makes the gap.
                let space = (" " as NSString).size(withAttributes: [.font: NoteStyle.font(17)]).width
                storage.addAttribute(.kern, value: space, range: NSRange(location: range.location + range.length - 1, length: 1))
            }
        }
        layOutTables(body: body, ranges: ranges, active: active)
        storage.endEditing()
        let all = NSRange(location: 0, length: storage.length)
        textView.layout.invalidateGlyphs(forCharacterRange: all, changeInLength: 0, actualCharacterRange: nil)
        textView.layout.invalidateLayout(forCharacterRange: all, actualCharacterRange: nil)
        placeChips()
        textView.setNeedsDisplay()
        textView.cachedElements = nil
        textView.typingAttributes = typingAttributes()
    }

    /// A table the cursor is not in reads as aligned columns over its
    /// untouched source (council round 2): its pipes and the spaces around
    /// them take no room, each inner pipe tabs to its column, and the
    /// delimiter row is a hairline under the header. A table too wide for
    /// the screen, or the one being edited, stays as its source.
    private func layOutTables(body: [SyntaxLine], ranges: [NSRange], active: Set<Int>) {
        let storage = textView.textStorage
        let width = textView.textContainer.size.width
        guard width > 0 else { return }
        var start = 0
        while start < body.count {
            guard body[start].kind == .table, body[start].role != .agent else {
                start += 1
                continue
            }
            var end = start
            while end + 1 < body.count, body[end + 1].kind == .table { end += 1 }
            let rows = Array(start...end)
            start = end + 1
            guard rows.allSatisfy({ !active.contains($0) && $0 < ranges.count }) else { continue }
            let cells = rows.map { NoteStyle.tableCells(body[$0].text) }
            guard cells.allSatisfy({ !$0.isEmpty }) else { continue }
            let delimiter = zip(rows, cells).map { index, row in row.allSatisfy { NoteStyle.isTableDelimiter(body[index].text, $0) } }
            let header = rows.count > 1 && delimiter[1] ? 0 : nil
            // Body rows at the list's size and rhythm, so a table sits in the
            // note's line height (council round 3).
            func font(_ row: Int) -> UIFont { row == header ? NoteStyle.font(15, weight: .semibold) : NoteStyle.font(17) }
            let columns = cells.map(\.count).max() ?? 0
            var widths = [CGFloat](repeating: 0, count: columns)
            for (row, line) in cells.enumerated() where !delimiter[row] {
                let text = body[rows[row]].text as NSString
                for (column, cell) in line.enumerated() {
                    let size = text.substring(with: cell).size(withAttributes: [.font: font(row)])
                    widths[column] = max(widths[column], ceil(size.width))
                }
            }
            let gap: CGFloat = 20
            let tableWidth = widths.reduce(0, +) + gap * CGFloat(max(columns - 1, 0))
            guard tableWidth <= width else { continue }
            var stops: [NSTextTab] = []
            var x: CGFloat = 0
            for column in widths.dropLast() {
                x += column + gap
                stops.append(NSTextTab(textAlignment: .left, location: x))
            }
            for (row, index) in rows.enumerated() {
                let range = ranges[index]
                let paragraph = NSRange(location: range.location, length: min(range.length + 1, storage.length - range.location))
                // A task's 4 pt above and below each row; the first row starts
                // where a paragraph would (council round 5), the last keeps
                // 8 pt more below it.
                let style = delimiter[row]
                    ? NoteStyle.paragraph(line: 9)
                    : NoteStyle.paragraph(before: row == 0 ? 0 : 4, after: row == rows.count - 1 ? 12 : 4)
                let tabbed = (style.mutableCopy() as? NSMutableParagraphStyle) ?? NSMutableParagraphStyle()
                tabbed.tabStops = stops
                tabbed.defaultTabInterval = 0
                storage.removeAttribute(.noteBlock, range: paragraph)
                storage.addAttributes([
                    .paragraphStyle: tabbed,
                    .font: font(row),
                    .foregroundColor: row == header ? Theme.mutedUI : Theme.inkUI,
                ], range: paragraph)
                let hidden: [NSAttributedString.Key: Any] = [.noteHidden: true, .kern: 0]
                if delimiter[row] {
                    storage.addAttributes(hidden, range: range)
                    storage.addAttribute(.noteHairline, value: NSNumber(value: Double(tableWidth)), range: paragraph)
                    continue
                }
                // Everything that is not a cell's words is hidden; the pipe
                // between two cells is the tab.
                var cursor = 0
                for (column, cell) in cells[row].enumerated() {
                    if cell.location > cursor {
                        storage.addAttributes(hidden, range: NSRange(location: range.location + cursor, length: cell.location - cursor))
                        if column > 0, let pipe = NoteStyle.pipe(in: body[index].text, between: cursor, and: cell.location) {
                            storage.addAttribute(.noteCellTab, value: true, range: NSRange(location: range.location + pipe, length: 1))
                        }
                    }
                    cursor = cell.location + cell.length
                }
                if range.length > cursor {
                    storage.addAttributes(hidden, range: NSRange(location: range.location + cursor, length: range.length - cursor))
                }
            }
        }
    }

    /// A chip goes after the paragraph's last word when it fits on that line;
    /// otherwise the paragraph gets room below its words and the chip goes
    /// there. Reserving its width after the word pushed words onto a line of
    /// their own (round 3).
    private func placeChips() {
        let storage = textView.textStorage
        let layout = textView.layout
        layout.chipRects = [:]
        let width = textView.textContainer.size.width
        guard width > 0 else { return }
        var rightmost: CGFloat = 0
        var chips: [(NoteChipBox, NSRange)] = []
        defer {
            #if DEBUG
            // What script/smoke checks: every chip inside the container.
            if !chips.isEmpty {
                try? "\(rightmost <= width + 0.5 ? "inside" : "overflow") width=\(Int(width)) right=\(Int(rightmost))\n"
                    .write(toFile: NSTemporaryDirectory() + "chips.txt", atomically: true, encoding: .utf8)
            }
            #endif
        }
        storage.enumerateAttribute(.noteChip, in: NSRange(location: 0, length: storage.length)) { value, range, _ in
            if let chip = value as? NoteChipBox { chips.append((chip, range)) }
        }
        for (chip, range) in chips {
            let paragraph = (storage.string as NSString).paragraphRange(for: NSRange(location: range.location, length: 0))
            var last = NSMaxRange(paragraph) - 1
            while last > paragraph.location, storage.attribute(.noteHidden, at: last, effectiveRange: nil) != nil || (storage.string as NSString).character(at: last) == 10 {
                last -= 1
            }
            layout.ensureLayout(forCharacterRange: paragraph)
            let used = layout.lineFragmentUsedRect(forGlyphAt: layout.glyphIndexForCharacter(at: last), effectiveRange: nil)
            let size = chip.text.size()
            chip.below = used.maxX + 8 + size.width > width
            let origin = chip.below ? CGPoint(x: used.minX, y: used.maxY + 3) : CGPoint(x: used.maxX + 8, y: used.maxY - size.height - 4)
            // Where a tap on it lands, generous as a finger is.
            layout.chipRects[paragraph.location] = CGRect(origin: origin, size: size).insetBy(dx: -10, dy: -8)
            rightmost = max(rightmost, origin.x + size.width)
            if chip.below, let style = storage.attribute(.paragraphStyle, at: paragraph.location, effectiveRange: nil) as? NSParagraphStyle,
               let roomy = style.mutableCopy() as? NSMutableParagraphStyle
            {
                roomy.paragraphSpacing += chip.text.size().height + 4
                storage.addAttribute(.paragraphStyle, value: roomy, range: paragraph)
            }
        }
    }

    private func typingAttributes() -> [NSAttributedString.Key: Any] {
        let ranges = textView.lineRanges
        let index = textView.line(at: textView.selectedRange.location, in: ranges)
        let body = Array(reading.lines.dropFirst(reading.bodyStart))
        var attributes: [NSAttributedString.Key: Any] = [.font: NoteStyle.font(17), .foregroundColor: Theme.inkUI]
        if index < body.count {
            attributes = NoteStyle.attributes(for: body[index], active: true) { PlannerPalette.uiColor(for: $0) }.base
            attributes.removeValue(forKey: .noteAside)
            attributes.removeValue(forKey: .noteAsideWaiting)
            attributes.removeValue(forKey: .noteAsideAction)
            attributes.removeValue(forKey: .noteRule)
        }
        // An empty last line has no character to carry the quote's spacing
        // below it; the typing attributes place that line (council round 6).
        if ranges.indices.contains(index), ranges[index].length == 0, index > 0, body.indices.contains(index - 1), body[index - 1].kind == .quote {
            let style = ((attributes[.paragraphStyle] as? NSParagraphStyle) ?? NoteStyle.paragraph()).mutableCopy() as? NSMutableParagraphStyle
            style?.paragraphSpacingBefore = 9
            attributes[.paragraphStyle] = style
        }
        return attributes
    }

    // MARK: Lines

    private var bodyLines: [SyntaxLine] {
        Array(reading.lines.dropFirst(reading.bodyStart))
    }

    /// The Journal heading's file line: the first line the Journal holds.
    private var journalHeading: Int? {
        reading.lines.indices.first { index in
            guard reading.lines[index].role == .journal, case .heading = reading.lines[index].kind else { return false }
            return true
        }
    }

    /// The body line whose label carries *New entry*: today's Journal
    /// heading, while the note can be written. Stamps are for today only,
    /// so a past day keeps its label plain.
    var journalEntryLabel: Int? {
        guard isToday, model?.isReadOnly == false, let heading = journalHeading, heading >= reading.bodyStart else { return nil }
        return heading - reading.bodyStart
    }

    /// Where *New entry* is drawn, in the text view's coordinates, grown to
    /// a finger's 44 points.
    func journalEntryRect() -> CGRect? {
        let ranges = textView.lineRanges
        guard let label = journalEntryLabel, ranges.indices.contains(label), ranges[label].length > 0 else { return nil }
        let layout = textView.layout
        let used = layout.lineFragmentUsedRect(forGlyphAt: layout.glyphIndexForCharacter(at: NSMaxRange(ranges[label]) - 1), effectiveRange: nil)
        let size = NSAttributedString(string: NoteLayoutManager.newJournalEntry, attributes: [.font: NoteLayoutManager.asideFont]).size()
        let width = textView.textContainer.size.width
        let rect = CGRect(x: width - size.width + textView.textContainerInset.left, y: used.midY - size.height / 2 + textView.textContainerInset.top, width: size.width, height: size.height)
        return rect.insetBy(dx: -12, dy: -(44 - size.height) / 2)
    }

    private func syntax(_ index: Int) -> SyntaxLine? {
        let lines = bodyLines
        return lines.indices.contains(index) ? lines[index] : nil
    }

    /// An edit the editor makes itself (a rule, the bar, a tick, Undo), as
    /// one step of the undo history. `checked: false` only for a tick on a
    /// protected line and for Undo's restore of a state the note was in.
    func replace(_ range: NSRange, with text: String, cursor: Int? = nil, checked: Bool = true) {
        if !restoring { noteChange() }
        guard rewrite(range, with: text, checked: checked) else { return }
        if let cursor {
            textView.selectedRange = NSRange(location: cursor, length: 0)
        }
        textChanged()
    }

    /// Writes the editor's own change straight into the text storage. Never
    /// through UIKit's text input (`replace(_:withText:)`), which runs text
    /// substitution over what it inserts: it turned a re-inserted reminder id's
    /// `--` into em dashes (round 7). The keyboard is told before and after,
    /// so autocorrect keeps its place. Returns false when the change would
    /// break something the desk keeps, and then changes nothing.
    @discardableResult
    private func rewrite(_ range: NSRange, with replacement: String, checked: Bool = true) -> Bool {
        let storage = textView.textStorage
        guard range.location >= 0, NSMaxRange(range) <= storage.length else { return false }
        if checked {
            let after = (storage.string as NSString).replacingCharacters(in: range, with: replacement)
            guard NoteProtection.allows(before: text, after: prefix + after, kind: kind, config: config) else {
                refuseProtected(syntax(textView.line(at: range.location, in: textView.lineRanges)), many: true)
                return false
            }
        }
        applying = true
        textView.inputDelegate?.textWillChange(textView)
        storage.replaceCharacters(in: range, with: NSAttributedString(string: replacement, attributes: textView.typingAttributes))
        textView.inputDelegate?.textDidChange(textView)
        // UIKit's own undo stack didn't see this change, so its ranges are
        // stale; the bar's Undo works from the editor's history instead.
        textView.undoManager?.removeAllActions()
        applying = false
        return true
    }



    // MARK: UITextViewDelegate

    func textView(_ textView: UITextView, shouldChangeTextIn range: NSRange, replacementText text: String) -> Bool {
        if applying { return true }
        guard model?.isReadOnly == false else { return false }
        readIfStale()
        let ranges = self.textView.lineRanges
        let index = self.textView.line(at: range.location, in: ranges)
        let lineRange = ranges[index]
        let line = syntax(index)

        if range.length > 0, let line, NSMaxRange(range) <= NSMaxRange(lineRange) {
            let clamped = NoteInput.clamped(start: range.location - lineRange.location, end: NSMaxRange(range) - lineRange.location, in: line)
            if clamped.start != range.location - lineRange.location {
                let target = NSRange(location: lineRange.location + clamped.start, length: clamped.end - clamped.start)
                let after = (self.textView.textStorage.string as NSString).replacingCharacters(in: target, with: text)
                guard NoteProtection.allows(before: self.text, after: prefix + after, kind: kind, config: config) else {
                    refuseProtected(line, many: true)
                    return false
                }
                replace(target, with: text, cursor: target.location + text.utf16.count)
                return false
            }
        }
        if range.length == 0, textView.markedTextRange == nil, let line {
            // The letter goes in as typed and the space after it, as with
            // the journal's stamp: replacing a keystroke confuses autocorrect.
            if NoteInput.typedAtWordsEnd(text, offset: range.location - lineRange.location, in: line) != text {
                spaceAt = range.location + text.utf16.count
            }
        }
        if text == "\n", range.length == 0, textView.markedTextRange == nil, let line, !line.isProtected {
            let cursor = range.location - lineRange.location
            if let edit = NoteInput.returnKey(line: line.text, cursor: cursor, context: context(index)) {
                enteredText = nil
                replace(lineRange, with: edit.text, cursor: lineRange.location + edit.cursor)
                self.textView.scrollRangeToVisible(self.textView.selectedRange)
                return false
            }
        }
        if text.isEmpty, textView.selectedRange.length == 0, textView.markedTextRange == nil {
            return backspace(range)
        }
        if isToday, range.length == 0, textView.markedTextRange == nil, let line, line.role == .journal, line.text.isEmpty,
           text.count == 1, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           NoteInput.stampsNewEntry(previous: syntax(index - 1), lastStamp: lastStamp(above: index), now: clockNow, arrived: arrivedInJournal)
        {
            // The letter goes in as typed, then the stamp in front of it:
            // replacing the keystroke itself confuses the keyboard's idea of
            // the word being typed.
            stampLine = index
            arrivedInJournal = false
        }
        if text.count > 1, text.contains("\n"), textView.markedTextRange == nil {
            // A paste: at most one blank line where it meets the note.
            let string = self.textView.textStorage.string as NSString
            let pasted = NoteInput.pasted(text, before: string.substring(to: range.location), after: string.substring(from: NSMaxRange(range)))
            if pasted != text {
                let after = string.replacingCharacters(in: range, with: pasted)
                guard NoteProtection.allows(before: self.text, after: prefix + after, kind: kind, config: config) else {
                    refuseProtected(line, many: true)
                    return false
                }
                replace(range, with: pasted, cursor: range.location + pasted.utf16.count)
                return false
            }
        }

        let after = (self.textView.textStorage.string as NSString).replacingCharacters(in: range, with: text)
        guard NoteProtection.allows(before: self.text, after: prefix + after, kind: kind, config: config) else {
            refuseProtected(line, many: self.textView.line(at: NSMaxRange(range), in: ranges) != index)
            return false
        }
        noteChange()
        return true
    }

    /// The stamp of the nearest journal entry above a line, if any.
    private func lastStamp(above index: Int) -> String? {
        let lines = bodyLines
        var above = min(index, lines.count) - 1
        while above >= 0, lines[above].role == .journal {
            if let stamp = lines[above].spans.first(where: { $0.style == .stamp }) {
                return String(decoding: Array(lines[above].text.utf16)[stamp.range.start..<stamp.range.end], as: UTF16.self)
            }
            above -= 1
        }
        return nil
    }

    /// Backspace with nothing selected, decided here rather than by UIKit:
    /// around hidden glyphs its range can land on the wrong side of the
    /// caret (V64 §5). Right after a marker the marker goes; at a line's
    /// start the line joins the one above; otherwise the character before
    /// the caret goes. Nothing after the caret is ever removed.
    private func backspace(_ proposed: NSRange) -> Bool {
        let caret = textView.selectedRange.location
        guard caret > 0 else { return false }
        let ranges = textView.lineRanges
        let index = textView.line(at: caret, in: ranges)
        let lineRange = ranges[index]
        let offset = caret - lineRange.location
        let string = textView.textStorage.string as NSString
        var target: NSRange
        var replacement = ""
        // Where the caret ends: where the deleted text was, after a joining
        // space, and at the start of the words when a marker goes.
        var caretAfter: Int?
        if let line = syntax(index), line.contentStart > 0, offset > 0, offset <= line.contentStart {
            if line.isProtected {
                refuseProtected(line)
                return false
            }
            target = lineRange
            replacement = NoteInput.backspace(line: line, cursor: line.contentStart) ?? ""
        } else if offset == 0, index > 0, let above = syntax(index - 1), let wordsEnd = above.wordsEnd {
            // Joining onto a line whose end is the desk's (an id, a token):
            // the words go before it, never after the id.
            let previous = ranges[index - 1]
            let units = Array(above.text.utf16)
            let words = String(decoding: units[0..<wordsEnd], as: UTF16.self)
            let tail = String(decoding: units[wordsEnd...], as: UTF16.self)
            let current = string.substring(with: lineRange)
            let gap = NoteInput.joinGap(above: above, words: words, joined: current)
            let joined = words + gap + current + tail
            let whole = NSRange(location: previous.location, length: NSMaxRange(lineRange) - previous.location)
            let after = string.replacingCharacters(in: whole, with: joined)
            guard NoteProtection.allows(before: text, after: prefix + after, kind: kind, config: config) else {
                refuseProtected(above)
                return false
            }
            replace(whole, with: joined, cursor: previous.location + wordsEnd + gap.utf16.count)
            return false
        } else if offset == 0, index > 0, let above = syntax(index - 1),
                  !NoteInput.joinGap(above: above, words: above.text, joined: string.substring(with: lineRange)).isEmpty
        {
            // Joining two list items' words: one space between, not none.
            target = NSRange(location: caret - 1, length: 1)
            replacement = " "
            caretAfter = caret
        } else if offset == 0 {
            target = NSRange(location: caret - 1, length: 1)
        } else if proposed.length > 1, NSMaxRange(proposed) == caret, proposed.location >= lineRange.location {
            // A word or a line at once (option- or command-backspace).
            target = proposed
        } else {
            target = string.rangeOfComposedCharacterSequence(at: caret - 1)
        }
        let after = string.replacingCharacters(in: target, with: replacement)
        guard NoteProtection.allows(before: text, after: prefix + after, kind: kind, config: config) else {
            refuseProtected(syntax(textView.line(at: target.location, in: ranges)))
            return false
        }
        replace(target, with: replacement, cursor: caretAfter ?? target.location)
        return false
    }

    /// What the typing rules know about where a body line sits.
    private func context(_ index: Int) -> NoteInput.Context {
        let lines = bodyLines
        let role = lines.indices.contains(index) ? lines[index].role : .plain
        var above = index - 1
        let blankAbove = lines.indices.contains(above) && lines[above].kind == .blank
        while above >= 0, lines.indices.contains(above), lines[above].kind == .blank { above -= 1 }
        // Above the body is the title, a heading of its own.
        let kind: LineKind? = above >= 0 && lines.indices.contains(above) ? lines[above].kind : (reading.bodyStart > 0 ? .heading(level: 1) : nil)
        return NoteInput.Context(role: role, above: kind, blankAbove: blankAbove)
    }

    /// `many` is a change across lines (a selection, a paste): it is refused
    /// whole, so the toast says nothing of it was lost.
    private func refuseProtected(_ line: SyntaxLine?, many: Bool = false) {
        if many {
            model?.show("Some of this is kept by the desk; nothing was deleted.", action: "")
            return
        }
        // Every refusal says so: an edit that silently does nothing reads as
        // a broken keyboard (round 6).
        switch line?.role {
        case .calendar?: model?.show("Meetings come from your calendar.", action: "")
        case .agent?: model?.show("This part is Thock's. Write above it.", action: "")
        case .reminders?: model?.show("Reminders are kept from their own notes.", action: "")
        default: model?.show("That line is kept by the desk.", action: "")
        }
    }

    func textViewDidChange(_ textView: UITextView) {
        if let location = spaceAt {
            spaceAt = nil
            let caret = textView.selectedRange.location
            replace(NSRange(location: location, length: 0), with: " ", cursor: caret)
            return
        }
        if let index = stampLine {
            stampLine = nil
            let ranges = self.textView.lineRanges
            if ranges.indices.contains(index) {
                let stamp = NoteInput.stamp(clock: clockNow)
                let caret = textView.selectedRange.location
                replace(NSRange(location: ranges[index].location, length: 0), with: stamp, cursor: caret + stamp.utf16.count)
                return
            }
        }
        textChanged()
    }

    private func textChanged() {
        reading = readNote(text)
        restyle()
        bar?.refresh()
        scheduleSave()
    }

    func textViewDidChangeSelection(_ textView: UITextView) {
        guard !applying else { return }
        readIfStale()
        let ranges = self.textView.lineRanges
        let index = self.textView.line(at: textView.selectedRange.location, in: ranges)
        // A caret inside a hidden marker, its start included, is moved out
        // of it (V64 §5): back to the end of the line above when that is
        // where the finger was or the caret came from, otherwise to where the
        // words start.
        if textView.selectedRange.length == 0, let line = syntax(index) {
            let caret = textView.selectedRange.location
            let offset = caret - ranges[index].location
            if offset < line.contentStart, line.contentStart > 0 {
                let wordsStart = ranges[index].location + line.contentStart
                let cameFromWords = lastCaret == wordsStart
                if index > 0, cameFromWords || touchIsAbove(line: index) {
                    let previous = ranges[index - 1]
                    textView.selectedRange = NSRange(location: previous.location + previous.length, length: 0)
                } else {
                    textView.selectedRange = NSRange(location: wordsStart, length: 0)
                }
                return
            }
            // Past the words are the desk's comments, and a reminder token
            // that shows only while its line is edited: the caret stops at the
            // end of the words, or inside the token while it is visible.
            if let wordsEnd = line.wordsEnd, offset > wordsEnd {
                let token = line.syntax.first { $0.start == wordsEnd }
                var target = wordsEnd
                if index == activeLine, textView.isFirstResponder, let token {
                    // Right after the token's leading space is where a wrapped
                    // line breaks: still the end of the words, not the token.
                    let units = Array(line.text.utf16)
                    var spaces = token.start
                    while spaces < token.end, units[spaces] == 32 { spaces += 1 }
                    target = offset <= spaces ? wordsEnd : min(offset, token.end)
                }
                if target != offset {
                    textView.selectedRange = NSRange(location: ranges[index].location + target, length: 0)
                    return
                }
            }
            if line.role == .agent, let edge = lastWritableEnd(before: index, ranges: ranges) {
                textView.selectedRange = NSRange(location: edge, length: 0)
                return
            }
        }
        lastCaret = textView.selectedRange.location
        guard textView.isFirstResponder else { return }
        if index != activeLine {
            let left = activeLine
            endBurst()
            let leftRole = left.flatMap { syntax($0)?.role }
            leave(left)
            let refreshed = self.textView.lineRanges
            activeLine = self.textView.line(at: textView.selectedRange.location, in: refreshed)
            if leftRole != .journal, syntax(activeLine ?? 0)?.role == .journal {
                arrivedInJournal = true
            }
            enteredText = syntax(activeLine ?? 0)?.text
            restyle()
            if left != nil { save() }
        }
        bar?.refresh()
    }

    /// Whether the last touch was higher than the line's first drawn glyph:
    /// a tap to the right of the line above lands on this line's hidden
    /// marker, but it was meant for the end of that line.
    private func touchIsAbove(line index: Int) -> Bool {
        guard let touch = textView.lastTouch, Date().timeIntervalSince(touch.at) < 1 else { return false }
        let ranges = textView.lineRanges
        guard let line = syntax(index) else { return false }
        let visible = min(ranges[index].location + line.contentStart, max(textView.textStorage.length - 1, 0))
        let glyph = textView.layout.glyphIndexForCharacter(at: visible)
        let used = textView.layout.lineFragmentUsedRect(forGlyphAt: glyph, effectiveRange: nil)
        return touch.point.y - textView.textContainerInset.top < used.minY
    }

    /// The end of the last line above the agent's section, where the
    /// person's own text ends.
    private func lastWritableEnd(before index: Int, ranges: [NSRange]) -> Int? {
        var line = index
        while line >= 0, syntax(line)?.role == .agent { line -= 1 }
        while line > 0, syntax(line)?.kind == .blank { line -= 1 }
        return line >= 0 ? ranges[line].location + ranges[line].length : nil
    }

    /// The line the cursor left: what was typed there is read for where it
    /// is (V64 §6) once the person moves on.
    private func leave(_ index: Int?) {
        guard let index, let line = syntax(index), !line.isProtected, line.text != enteredText else { return }
        guard let rewritten = NoteInput.leave(line: line.text, context: context(index)) else { return }
        let ranges = textView.lineRanges
        guard ranges.indices.contains(index) else { return }
        let range = ranges[index]
        let selection = textView.selectedRange
        let delta = rewritten.utf16.count - range.length
        guard rewrite(range, with: rewritten) else { return }
        applying = true
        textView.selectedRange = selection.location >= range.location + range.length
            ? NSRange(location: selection.location + delta, length: selection.length)
            : selection
        applying = false
        reading = readNote(text)
    }

    /// The body as it stood before each burst of editing, newest last: what
    /// the bar's Undo goes back to. UIKit's own history goes when the
    /// keyboard does and its undo of a deletion came back with a stray space;
    /// in a document that saves as it goes, undo must restore exactly
    /// (round 6).
    private var history: [String] = []
    /// The body before the current burst, until the burst ends.
    private var burstStart: String?
    private var burstTask: Task<Void, Never>?

    /// Called before any change: the first one of a burst keeps the body.
    private func noteChange() {
        if burstStart == nil { burstStart = textView.textStorage.string }
        burstTask?.cancel()
        burstTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 1_000_000_000)
            guard !Task.isCancelled else { return }
            self?.endBurst()
        }
    }

    /// A pause, a new line, a dismissal: the burst becomes one step back.
    private func endBurst() {
        burstTask?.cancel()
        guard let start = burstStart else { return }
        burstStart = nil
        guard start != textView.textStorage.string else { return }
        history.append(start)
        if history.count > 100 { history.removeFirst() }
    }

    /// Whether the bar's Undo has a step to take back.
    var canUndo: Bool {
        let body = textView.textStorage.string
        return (burstStart.map { $0 != body } ?? false) || history.contains { $0 != body }
    }

    func undo() {
        endBurst()
        let body = textView.textStorage.string
        while let last = history.last, last == body { history.removeLast() }
        guard let previous = history.popLast() else { return }
        let caret = min(textView.selectedRange.location, (previous as NSString).length)
        restoring = true
        replace(NSRange(location: 0, length: (body as NSString).length), with: previous, cursor: caret, checked: false)
        restoring = false
        burstStart = nil
        save()
    }

    /// Undo's own change, which is not a step to undo.
    private var restoring = false

    func textViewDidBeginEditing(_ textView: UITextView) {
        model?.isEditingNote = true
        activeLine = self.textView.line(at: textView.selectedRange.location, in: self.textView.lineRanges)
        arrivedInJournal = syntax(activeLine ?? 0)?.role == .journal
        enteredText = syntax(activeLine ?? 0)?.text
        restyle()
        // A tap that leaves the caret where it was changes no selection, so
        // the bar would keep the controls it was built with, Outdent among
        // them on a line that is not nested (council round 9).
        bar?.refresh()
        // A finger's tap focuses the view and then asks for the closest
        // position to the point, with no layout pass between: against the
        // layout the restyle invalidated, that position was the note's end
        // (council round 6).
        self.textView.layout.ensureLayout(for: self.textView.textContainer)
    }

    func textViewDidEndEditing(_ textView: UITextView) {
        endBurst()
        leave(activeLine)
        activeLine = nil
        enteredText = nil
        restyle()
        save()
        model?.isEditingNote = false
    }

    // MARK: Saving

    private func scheduleSave() {
        saveTask?.cancel()
        saveTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled else { return }
            self?.save()
        }
    }

    /// Writes what changed since `base` (V64 §8). Lines a write could not
    /// express stay on screen and are tried again next time.
    func save() {
        saveTask?.cancel()
        guard let model, let session = model.session, !model.isReadOnly, textView.markedTextRange == nil else { return }
        mergeFromStore()
        let current = text
        guard TextFile(current).lines.map(\.text) != TextFile(base).lines.map(\.text) else { return }
        // The last guard: whatever path an edit took, a note whose desk ids
        // were changed is not written (round 7).
        guard NoteProtection.keepsIDs(before: base, after: current) else {
            model.show("A reminder's link was about to be changed, so this wasn't saved. Undo to go back.", action: "")
            return
        }
        do {
            let plan = try session.saveNote(note, base: base, text: current)
            base = session.noteText(note) ?? plan.text
            let news = NoteDiff.news(refused: plan.refused, told: refusedTold)
            if let sentence = news.sentence {
                model.show(sentence, action: "")
            }
            refusedTold = news.told
        } catch VaultSessionError.readOnly {
            model.show("This phone is read-only until Thock Plus is renewed.", action: "")
        } catch {
            model.show("That didn't save. It's still here; try again.", action: "")
        }
    }

    /// A sync changed the note under the editor: take what the store has
    /// where the editor has nothing of its own, and keep the cursor.
    func mergeFromStore() {
        guard textView.markedTextRange == nil, let stored = model?.session?.editorText(note) else { return }
        guard stored != base else { return }
        let mine = text
        let merged = mine == base ? stored : LineMerge.merge(base: base, mine: mine, theirs: stored)
        base = stored
        if merged != mine {
            show(merged)
        }
    }

    // MARK: Taps

    func hit(at point: CGPoint) -> NoteHit? {
        let inContainer = CGPoint(x: point.x - textView.textContainerInset.left, y: point.y - textView.textContainerInset.top)
        if let entry = journalEntryRect(), entry.contains(point) { return .newJournalEntry }
        if model?.isReadOnly == false, let start = textView.layout.chipRects.first(where: { $0.value.contains(inContainer) })?.key {
            let index = textView.line(at: start, in: textView.lineRanges)
            if index != activeLine || !textView.isFirstResponder { return .chip(line: index) }
        }
        guard let character = textView.characterIndex(at: point) else { return nil }
        let ranges = textView.lineRanges
        let index = textView.line(at: character, in: ranges)
        guard let line = syntax(index) else { return nil }
        if line.role == .agent { return .agent }
        let storage = textView.textStorage
        let range = ranges[index]
        if case .task = line.kind, line.checkbox != nil, range.length > 0 {
            let style = storage.attribute(.paragraphStyle, at: range.location, effectiveRange: nil) as? NSParagraphStyle
            let indent = (style?.headIndent ?? NoteStyle.gutter) + textView.textContainerInset.left
            if point.x < indent + 4, point.x > indent - NoteStyle.gutter - 14 {
                return .checkbox(line: index)
            }
        }
        let editing = textView.isFirstResponder && index == activeLine
        guard !editing, character < storage.length else { return nil }
        let value = storage.attribute(.noteTap, at: character, effectiveRange: nil)
        if let link = value as? NoteLinkBox { return .link(link.target) }
        if value as? String == "time", note.kind == .daily, !line.isProtected { return .time(line: index) }
        return nil
    }

    @objc private func tapped(_ recognizer: UITapGestureRecognizer) {
        guard let hit = hit(at: recognizer.location(in: textView)) else { return }
        switch hit {
        case .checkbox(let index):
            toggle(line: index)
        case .time(let index):
            if let item = item(at: index) { model?.lineSheet = LineSheet(kind: .time, item: item, note: note) }
        case .chip(let index):
            if let item = item(at: index) { model?.lineSheet = LineSheet(kind: .remind, item: item, note: note) }
        case .link(let target):
            model?.follow(target)
        case .agent:
            break
        case .newJournalEntry:
            startJournalEntry()
        }
    }

    /// Ticks or unticks a task: the one change a protected line takes.
    func toggle(line index: Int) {
        guard model?.isReadOnly == false, let line = syntax(index), let checkbox = line.checkbox else { return }
        let ranges = textView.lineRanges
        let location = ranges[index].location + checkbox
        let done = line.kind == .task(done: true)
        let selection = textView.selectedRange
        // A tick is the one change a protected line takes.
        replace(NSRange(location: location, length: 1), with: done ? " " : "x", checked: false)
        textView.selectedRange = selection
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        save()
    }

    /// The planner line drawn at a body line, as the row actions name it.
    func item(at index: Int) -> PlannerItem? {
        save()
        let fileLine = reading.bodyStart + index
        guard let view = model?.session?.view(note) else { return nil }
        if let item = view.planner.items.first(where: { $0.line == fileLine }) { return item }
        return view.cards.flatMap(\.items).first { $0.line == fileLine }
    }

    var currentLine: Int {
        textView.line(at: textView.selectedRange.location, in: textView.lineRanges)
    }

    var currentSyntax: SyntaxLine? { syntax(currentLine) }

    // MARK: Edit menu

    func textView(_ textView: UITextView, editMenuForTextIn range: NSRange, suggestedActions: [UIMenuElement]) -> UIMenu? {
        var actions: [UIMenuElement] = []
        if range.length > 0 {
            actions.append(UIAction(title: "Bold") { [weak self] _ in self?.wrap(range, with: "**") })
            actions.append(UIAction(title: "Italic") { [weak self] _ in self?.wrap(range, with: "_") })
        } else if model?.isReadOnly == false, syntax(self.textView.line(at: range.location, in: self.textView.lineRanges))?.kind == .paragraph {
            // Return starts a new paragraph; a soft break is a choice.
            actions.append(UIAction(title: "Line break") { [weak self] _ in
                self?.replace(range, with: "\n", cursor: range.location + 1)
            })
        }
        let index = self.textView.line(at: range.location, in: self.textView.lineRanges)
        if let line = syntax(index), case .task = line.kind, model?.isReadOnly == false {
            actions += rowActions(line: line, index: index)
        }
        guard !actions.isEmpty else { return nil }
        return UIMenu(children: actions + suggestedActions)
    }

    func rowActions(line: SyntaxLine, index: Int) -> [UIMenuElement] {
        guard let model else { return [] }
        if line.role == .reminders {
            return [UIAction(title: "Open Reminders") { _ in model.openReminders() }]
        }
        guard !line.isProtected else { return [] }
        var actions = timeActions(line: line, index: index)
        actions.append(UIAction(title: "Move to Soon") { [weak self] _ in
            guard let self, let item = self.item(at: index) else { return }
            if model.perform({ try $0.moveToSoon(item, note: self.note) }) {
                model.show("Moved to Backlog · Soon", action: "Show") { model.openBacklog() }
            }
        })
        actions.append(UIAction(title: "Remove", attributes: .destructive) { [weak self] _ in
            self?.removeLine(index)
        })
        return actions
    }

    /// What the bar's clock offers on a task: its time and its reminder.
    func timeActions(line: SyntaxLine, index: Int) -> [UIMenuElement] {
        guard let model, line.role != .reminders, !line.isProtected else { return [] }
        var actions: [UIMenuElement] = []
        if line.role == .planner, note.kind == .daily {
            actions.append(UIAction(title: "Set a time…") { [weak self] _ in
                guard let self, let item = self.item(at: index) else { return }
                model.lineSheet = LineSheet(kind: .time, item: item, note: self.note)
            })
        }
        // An id with no token is still a reminder at the desk.
        let hasReminder = line.text.contains("(@") || line.text.contains("<!--rem:")
        actions.append(UIAction(title: hasReminder ? "Reschedule…" : "Remind me…") { [weak self] _ in
            guard let self, let item = self.item(at: index) else { return }
            model.lineSheet = LineSheet(kind: .remind, item: item, note: self.note)
        })
        return actions
    }

    /// Removes a line, with the toast's undo putting it back where it was.
    private func removeLine(_ index: Int) {
        let ranges = textView.lineRanges
        guard ranges.indices.contains(index) else { return }
        let range = ranges[index]
        let removed = (textView.textStorage.string as NSString).substring(with: range)
        let above = index > 0 ? (textView.textStorage.string as NSString).substring(with: ranges[index - 1]) : nil
        let whole = NSRange(location: range.location, length: min(range.length + 1, textView.textStorage.length - range.location))
        replace(whole, with: "")
        save()
        model?.show("Line removed") { [weak self] in
            guard let self else { return }
            let lines = self.textView.lineRanges
            let string = self.textView.textStorage.string as NSString
            let at = above.flatMap { text in lines.firstIndex { string.substring(with: $0) == text } }.map { lines[$0].location + lines[$0].length + 1 } ?? 0
            self.replace(NSRange(location: min(at, string.length), length: 0), with: removed + "\n")
            self.save()
        }
    }

    /// The bar's Bold and Italic: the selection wrapped in `**` or `_`.
    /// Wraps the selection, or with none the word at the caret, keeping the
    /// caret where it was in the word; away from a word it starts the
    /// markers at the caret, so Bold and Italic always apply (council
    /// round 9).
    func wrapSelection(with delimiter: String) {
        let range = textView.selectedRange
        if range.length > 0 {
            wrap(range, with: delimiter)
            return
        }
        let length = delimiter.utf16.count
        if let word = wordAtCaret() {
            let string = textView.textStorage.string as NSString
            replace(word, with: delimiter + string.substring(with: word) + delimiter, cursor: range.location + length)
        } else {
            replace(range, with: delimiter + delimiter, cursor: range.location + length)
        }
    }

    private func wordAtCaret() -> NSRange? {
        guard let caret = textView.selectedTextRange?.start else { return nil }
        let tokenizer = textView.tokenizer
        let word = tokenizer.rangeEnclosingPosition(caret, with: .word, inDirection: .storage(.backward))
            ?? tokenizer.rangeEnclosingPosition(caret, with: .word, inDirection: .storage(.forward))
        guard let word else { return nil }
        let location = textView.offset(from: textView.beginningOfDocument, to: word.start)
        let length = textView.offset(from: word.start, to: word.end)
        return length > 0 ? NSRange(location: location, length: length) : nil
    }

    /// Whether the caret's list line can go one level deeper: only under
    /// an item at least as deep, which it would then belong to.
    var canIndent: Bool {
        guard let line = currentSyntax, let above = syntax(currentLine - 1) else { return false }
        return above.kind.isListItem && above.depth >= line.depth && !above.isProtected
    }

    private func wrap(_ range: NSRange, with delimiter: String) {
        let string = textView.textStorage.string as NSString
        replace(range, with: delimiter + string.substring(with: range) + delimiter, cursor: range.location + range.length + delimiter.utf16.count * 2)
    }

    // MARK: The bar

    /// Tints the caret's line while its actions are open, or clears it.
    func tint(_ on: Bool) {
        guard on else {
            restyle()
            return
        }
        let ranges = textView.lineRanges
        let index = currentLine
        guard ranges.indices.contains(index) else { return }
        textView.textStorage.addAttribute(.backgroundColor, value: Theme.amberSoftUI, range: ranges[index])
    }

    /// Sets the line's marker: a task, a bullet, a heading level or none.
    func setMarker(_ marker: String) {
        let ranges = textView.lineRanges
        let index = currentLine
        guard let line = syntax(index), !line.isProtected else { return }
        var words = String(decoding: Array(line.text.utf16)[line.contentStart...], as: UTF16.self)
        if case .heading = line.kind {
            words = String(words.drop { $0 == "#" }.drop { $0 == " " })
        }
        let indent = String(line.text.prefix { $0 == " " || $0 == "\t" })
        let next = (marker.hasPrefix("#") ? "" : indent) + marker + words
        let caret = textView.selectedRange.location - ranges[index].location - line.contentStart
        replace(ranges[index], with: next, cursor: ranges[index].location + min(max(caret, 0) + marker.utf16.count + (marker.hasPrefix("#") ? 0 : indent.utf16.count), next.utf16.count))
    }

    func cycleTask() {
        guard let line = currentSyntax else { return }
        switch line.kind {
        case .task(let done): done ? setMarker("") : toggle(line: currentLine)
        default: setMarker("- [ ] ")
        }
    }

    func cycleBullet() {
        if currentSyntax?.kind == .bullet { setMarker("") } else { setMarker("- ") }
    }

    func indent(_ deeper: Bool) {
        let ranges = textView.lineRanges
        let index = currentLine
        guard let line = syntax(index), !line.isProtected else { return }
        let selection = textView.selectedRange
        if deeper {
            replace(NSRange(location: ranges[index].location, length: 0), with: "  ", cursor: selection.location + 2)
        } else if line.text.hasPrefix("  ") {
            replace(NSRange(location: ranges[index].location, length: 2), with: "", cursor: max(selection.location - 2, ranges[index].location))
        }
    }

    /// The clock: a time on a planner task, a stamp in the journal.
    func clock() {
        guard let line = currentSyntax else { return }
        if line.role == .journal {
            let stamp = NoteInput.stamp(clock: clockNow)
            replace(textView.selectedRange, with: stamp, cursor: textView.selectedRange.location + stamp.utf16.count)
        } else if case .task = line.kind, line.role == .planner, let item = item(at: currentLine) {
            model?.lineSheet = LineSheet(kind: .time, item: item, note: note)
        }
    }

    func insertLink(_ target: String) {
        guard let query = linkQuery() else { return }
        replace(query.range, with: "[[\(target)]] ", cursor: query.range.location + target.utf16.count + 5)
    }

    /// The text after an unclosed `[[` before the cursor, if any.
    func linkQuery() -> (range: NSRange, query: String)? {
        guard textView.selectedRange.length == 0 else { return nil }
        let ranges = textView.lineRanges
        let line = ranges[currentLine]
        let string = textView.textStorage.string as NSString
        let before = string.substring(with: NSRange(location: line.location, length: textView.selectedRange.location - line.location)) as NSString
        let open = before.range(of: "[[", options: .backwards)
        guard open.location != NSNotFound else { return nil }
        let query = before.substring(from: open.location + 2)
        guard !query.contains("]"), !query.contains("["), query.count <= 40 else { return nil }
        return (NSRange(location: line.location + open.location, length: before.length - open.location), query)
    }

    func suggestions() -> [String]? {
        guard let query = linkQuery() else { return nil }
        return model?.session?.noteTitles(matching: query.query)
    }

    // MARK: Entry points

    /// *New entry* on the Journal's label, and the dock's *journal*: the
    /// cursor on a new paragraph after today's last entry, above the
    /// section's closing rule, where the first letter typed takes the stamp.
    /// A second tap while that empty line is still waiting adds no other.
    func startJournalEntry() {
        guard let heading = journalHeading, heading >= reading.bodyStart else {
            textView.becomeFirstResponder()
            return
        }
        let ranges = textView.lineRanges
        if textView.isFirstResponder, let line = currentSyntax, line.role == .journal, line.kind == .blank,
           NoteInput.startsJournalEntry(previous: syntax(currentLine - 1)), currentLine > heading - reading.bodyStart
        {
            arrivedInJournal = true
            return
        }
        let spot = NoteInput.newJournalEntry(in: reading.lines, heading: heading)
        let last = spot.after - reading.bodyStart
        guard ranges.indices.contains(last) else { return }
        textView.becomeFirstResponder()
        let end = ranges[last].location + ranges[last].length
        replace(NSRange(location: end, length: 0), with: spot.insertion, cursor: end + spot.insertion.utf16.count)
        arrivedInJournal = true
        textView.scrollRangeToVisible(textView.selectedRange)
    }

    /// The cursor at the end of the first line starting with `prefix`, or
    /// at the end of the person's own text.
    func focus(atLineStartingWith prefix: String?) {
        let ranges = textView.lineRanges
        let string = textView.textStorage.string as NSString
        textView.becomeFirstResponder()
        if let prefix, let index = ranges.firstIndex(where: { string.substring(with: $0).hasPrefix(prefix) }) {
            textView.selectedRange = NSRange(location: ranges[index].location + ranges[index].length, length: 0)
        } else if let edge = lastWritableEnd(before: ranges.count - 1, ranges: ranges) {
            textView.selectedRange = NSRange(location: edge, length: 0)
        }
    }

    #if DEBUG
    /// A tap 30 points to the right of a line's last word, placed the way
    /// UIKit places a tap's caret (its closest position to the point).
    /// A line that is exactly the prefix wins, so an empty task (`- [ ] `)
    /// can be reached past the tasks it prefixes.
    func tap(rightOfLineStartingWith prefix: String) {
        let ranges = textView.lineRanges
        let string = textView.textStorage.string as NSString
        let exact = ranges.firstIndex { string.substring(with: $0) == prefix }
        guard let index = exact ?? ranges.firstIndex(where: { string.substring(with: $0).hasPrefix(prefix) }), ranges[index].length > 0 else { return }
        textView.layoutIfNeeded()
        let last = NSRange(location: NSMaxRange(ranges[index]) - 1, length: 1)
        let glyphs = textView.layout.glyphRange(forCharacterRange: last, actualCharacterRange: nil)
        let rect = textView.layout.boundingRect(forGlyphRange: glyphs, in: textView.textContainer)
        let point = CGPoint(x: min(rect.maxX + 30 + textView.textContainerInset.left, textView.bounds.width - 8), y: rect.midY + textView.textContainerInset.top)
        textView.lastTouch = (point, Date())
        // The point is taken from the note as drawn before the tap and the
        // caret placed straight after focus, with no layout pass between,
        // as UIKit does: the focus restyle once left the layout invalid and
        // a tap on a task put the caret at the note's end (council round 6).
        textView.becomeFirstResponder()
        if let position = textView.closestPosition(to: point) {
            textView.selectedTextRange = textView.textRange(from: position, to: position)
        }
    }

    /// A tap on a line's reminder chip, through the same hit test a finger
    /// goes through.
    /// A tap on the Journal label's *New entry*, through the same hit test
    /// a finger's goes through.
    func tapNewJournalEntry() {
        textView.layoutIfNeeded()
        guard let rect = journalEntryRect() else { return }
        let point = CGPoint(x: rect.midX, y: rect.midY)
        textView.lastTouch = (point, Date())
        if hit(at: point) == .newJournalEntry { startJournalEntry() }
    }

    func tapChip(ofLineStartingWith prefix: String) {
        textView.layoutIfNeeded()
        let ranges = textView.lineRanges
        let string = textView.textStorage.string as NSString
        guard let index = ranges.firstIndex(where: { string.substring(with: $0).hasPrefix(prefix) }),
              let rect = textView.layout.chipRects[ranges[index].location]
        else { return }
        let point = CGPoint(x: rect.midX + textView.textContainerInset.left, y: rect.midY + textView.textContainerInset.top)
        textView.lastTouch = (point, Date())
        if case .chip(let line)? = hit(at: point), let item = item(at: line) {
            model?.lineSheet = LineSheet(kind: .remind, item: item, note: note)
        }
    }

    /// `-thock-type "<keys>"` types through the same delegate path as the
    /// keyboard (`\n` return, `\b` backspace, `\h` Cmd-Left, `\w` select the
    /// line's words from its start, `\u` the bar's Undo, `\e` the end of the
    /// visible reminder token, `\i` the style menu's Bold with no
    /// selection), then saves and leaves the
    /// note's file in the app's `tmp/editor-dump.md`.
    func type(_ script: String) {
        let keys = script.replacingOccurrences(of: "\\n", with: "\n").replacingOccurrences(of: "\\b", with: "\u{8}").replacingOccurrences(of: "\\h", with: "\u{1}").replacingOccurrences(of: "\\w", with: "\u{2}").replacingOccurrences(of: "\\u", with: "\u{3}").replacingOccurrences(of: "\\e", with: "\u{4}").replacingOccurrences(of: "\\i", with: "\u{5}")
        press(Array(keys)[...])
    }

    /// One key per turn of the run loop, as a keyboard sends them: UIKit
    /// settles the selection between keys, and a backspace sent in the same
    /// turn as the edit before it is decided against a stale one.
    private func press(_ keys: ArraySlice<Character>) {
        // Without the keyboard, as with a sheet up, keys go nowhere.
        if !keys.isEmpty, !textView.isFirstResponder {
            press(keys.dropFirst(keys.count))
            return
        }
        guard let character = keys.first else {
            textView.resignFirstResponder()
            save()
            try? (model?.session?.noteText(note) ?? text).write(toFile: NSTemporaryDirectory() + "editor-dump.md", atomically: true, encoding: .utf8)
            return
        }
        if character == "\u{5}" {
            wrapSelection(with: "**")
        } else if character == "\u{4}" {
            // The caret at the end of the line's visible reminder token.
            let ranges = textView.lineRanges
            let index = textView.line(at: textView.selectedRange.location, in: ranges)
            if let line = syntax(index), let wordsEnd = line.wordsEnd, let token = line.syntax.first(where: { $0.start == wordsEnd }),
               let position = textView.position(from: textView.beginningOfDocument, offset: ranges[index].location + token.end)
            {
                textView.selectedTextRange = textView.textRange(from: position, to: position)
            }
        } else if character == "\u{3}" {
            undo()
        } else if character == "\u{2}" {
            // A selection from the line's start through its words and the
            // space after them, as Cmd-Left then Shift-Cmd-Right can make.
            let ranges = textView.lineRanges
            let index = textView.line(at: textView.selectedRange.location, in: ranges)
            if let line = syntax(index) {
                let end = min((line.wordsEnd ?? ranges[index].length) + 1, ranges[index].length)
                if let start = textView.position(from: textView.beginningOfDocument, offset: ranges[index].location),
                   let stop = textView.position(from: start, offset: end)
                {
                    textView.selectedTextRange = textView.textRange(from: start, to: stop)
                }
            }
        } else if character == "\u{1}" {
            // Cmd-Left: the start of the line, as the selection rules see it.
            let ranges = textView.lineRanges
            let start = ranges[textView.line(at: textView.selectedRange.location, in: ranges)].location
            if let position = textView.position(from: textView.beginningOfDocument, offset: start) {
                textView.selectedTextRange = textView.textRange(from: position, to: position)
            }
        } else if character == "\u{8}" {
            // As the keyboard does: ask the delegate about the character
            // before the caret, then delete. A bare `deleteBackward()` from
            // code skips the delegate.
            let caret = textView.selectedRange.location
            let proposed = textView.selectedRange.length > 0 ? textView.selectedRange : NSRange(location: max(caret - 1, 0), length: caret > 0 ? 1 : 0)
            if proposed.length > 0, textView(textView, shouldChangeTextIn: proposed, replacementText: "") {
                textView.deleteBackward()
            }
        } else if textView(textView, shouldChangeTextIn: textView.selectedRange, replacementText: String(character)) {
            textView.insertText(String(character))
        }
        DispatchQueue.main.async { [weak self] in self?.press(keys.dropFirst()) }
    }
    #endif
}

/// A bar button that says when its menu opens and closes.
final class MenuButton: UIButton {
    var onMenu: ((Bool) -> Void)?

    override func contextMenuInteraction(_ interaction: UIContextMenuInteraction, willDisplayMenuFor configuration: UIContextMenuConfiguration, animator: UIContextMenuInteractionAnimating?) {
        super.contextMenuInteraction(interaction, willDisplayMenuFor: configuration, animator: animator)
        onMenu?(true)
    }

    override func contextMenuInteraction(_ interaction: UIContextMenuInteraction, willEndFor configuration: UIContextMenuConfiguration, animator: UIContextMenuInteractionAnimating?) {
        super.contextMenuInteraction(interaction, willEndFor: configuration, animator: animator)
        onMenu?(false)
    }
}

/// The note's ground fading in over the line above the bar.
final class NoteBarFade: UIView {
    override class var layerClass: AnyClass { CAGradientLayer.self }

    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        isAccessibilityElement = false
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (fade: NoteBarFade, _: UITraitCollection) in
            fade.setNeedsLayout()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard let gradient = layer as? CAGradientLayer else { return }
        let ground = Theme.groundUI.resolvedColor(with: traitCollection)
        gradient.colors = [ground.withAlphaComponent(0).cgColor, ground.cgColor]
    }
}

/// The bar above the keyboard (V64 §9).
final class NoteBar: UIInputView {
    private weak var controller: NoteEditorController?
    private let stack = UIStackView()
    private let scroll = UIScrollView()
    private let chips = UIStackView()
    private var clock: UIButton?
    private var undo: UIButton?
    private var style: UIButton?
    private var indent: UIButton?
    private var outdent: UIButton?
    private var indentGroup: UIView?

    init(controller: NoteEditorController) {
        self.controller = controller
        super.init(frame: CGRect(x: 0, y: 0, width: 320, height: BarStyle.height), inputViewStyle: .keyboard)
        allowsSelfSizing = false
        backgroundColor = Theme.surfaceUI
        let rule = UIView()
        rule.backgroundColor = Theme.ruleSoftUI
        rule.translatesAutoresizingMaskIntoConstraints = false
        addSubview(rule)
        // A short fade above the bar, as above the dock: a section's rule
        // scrolled to the bar's edge goes under it instead of doubling its
        // hairline (council round 9).
        let fade = NoteBarFade()
        fade.translatesAutoresizingMaskIntoConstraints = false
        addSubview(fade)
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = BarStyle.groupSpacing
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        scroll.showsHorizontalScrollIndicator = false
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.isHidden = true
        addSubview(scroll)
        chips.axis = .horizontal
        chips.spacing = 6
        chips.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(chips)
        NSLayoutConstraint.activate([
            rule.topAnchor.constraint(equalTo: topAnchor),
            rule.leadingAnchor.constraint(equalTo: leadingAnchor),
            rule.trailingAnchor.constraint(equalTo: trailingAnchor),
            rule.heightAnchor.constraint(equalToConstant: 1),
            fade.bottomAnchor.constraint(equalTo: topAnchor),
            fade.leadingAnchor.constraint(equalTo: leadingAnchor),
            fade.trailingAnchor.constraint(equalTo: trailingAnchor),
            fade.heightAnchor.constraint(equalToConstant: ComposeDock.fade),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            stack.centerYAnchor.constraint(equalTo: centerYAnchor),
            scroll.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            scroll.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            scroll.topAnchor.constraint(equalTo: topAnchor, constant: 8),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -8),
            chips.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            chips.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            chips.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            chips.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            chips.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor),
        ])
        build()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    private func button(_ barAction: BarAction, action: @escaping (NoteEditorController) -> Void) -> MenuButton {
        BarStyle.button(barAction) { [weak self] in
            guard let controller = self?.controller else { return }
            action(controller)
            self?.refresh()
        }
    }

    /// The bar both editors share (`BarStyle`). Pictures don't apply to a
    /// note; the depth control shows only where a line can change depth.
    private func build() {
        let clock = button(.time) { $0.clock() }
        // The menu covers the line it acts on; the line shows through tinted.
        clock.onMenu = { [weak self] open in self?.controller?.tint(open) }
        self.clock = clock
        let style = button(.style) { _ in }
        style.showsMenuAsPrimaryAction = true
        self.style = style
        // Outdent shows beside Indent while the line is nested, not in a
        // menu behind it (council round 4).
        let indent = button(.indent) { $0.indent(true) }
        self.indent = indent
        let outdent = button(.outdent) { $0.indent(false) }
        self.outdent = outdent
        let undo = button(.undo) { $0.undo() }
        self.undo = undo
        let groups = BarStyle.fill(stack, with: [
            .task: button(.task) { $0.cycleTask() },
            .list: button(.list) { $0.cycleBullet() },
            .style: style,
            .time: clock,
            .link: button(.link) { controller in
                controller.replace(controller.textView.selectedRange, with: "[[", cursor: controller.textView.selectedRange.location + 2)
            },
            .outdent: outdent,
            .indent: indent,
            .undo: undo,
            .hide: button(.hide) { $0.textView.resignFirstResponder() },
        ])
        indentGroup = groups[.indent]
    }

    /// Heading levels for the line, and Bold and Italic for the selection
    /// or the word at the caret. The levels carry no glyphs, which never
    /// formed a scale; the checkmark shows the line's (council round 9).
    private func styleMenu(_ controller: NoteEditorController) -> UIMenu? {
        guard let line = controller.currentSyntax, !line.isProtected else { return nil }
        var level = 0
        if case .heading(let current) = line.kind { level = current }
        let levels = [("Heading", "## ", 2), ("Subheading", "### ", 3), ("Body", "", 0)]
        return UIMenu(children: [
            UIMenu(options: .displayInline, children: levels.map { title, marker, value in
                UIAction(title: title, state: level == value ? .on : .off) { [weak self] _ in
                    self?.controller?.setMarker(marker)
                    self?.refresh()
                }
            }),
            UIMenu(options: .displayInline, children: [("Bold", "**", "bold"), ("Italic", "_", "italic")].map { title, delimiter, symbol in
                UIAction(title: title, image: UIImage(systemName: symbol)) { [weak self] _ in
                    self?.controller?.wrapSelection(with: delimiter)
                    self?.refresh()
                }
            }),
        ])
    }

    /// While a `[[` is open the bar offers note names instead. On a task the
    /// clock holds the line's time and reminder (V64 §9).
    func refresh() {
        // Undo that would do nothing looks it.
        undo?.isEnabled = controller?.canUndo ?? false
        style?.menu = controller.flatMap(styleMenu)
        style?.isEnabled = style?.menu != nil
        if let controller, let line = controller.currentSyntax, line.kind.isListItem || line.kind == .quote, !line.isProtected,
           controller.canIndent || line.text.hasPrefix("  ")
        {
            outdent?.isHidden = !line.text.hasPrefix("  ")
            indent?.isEnabled = controller.canIndent
            indentGroup?.isHidden = false
        } else {
            indentGroup?.isHidden = true
        }
        // The clock only ever does something about time; a task's other
        // actions (Move to Soon, Remove) are in the line's own menu.
        if let controller, let line = controller.currentSyntax, case .task = line.kind {
            let actions = controller.timeActions(line: line, index: controller.currentLine)
            clock?.menu = actions.isEmpty ? nil : UIMenu(children: actions)
            clock?.showsMenuAsPrimaryAction = !actions.isEmpty
        } else {
            clock?.menu = nil
            clock?.showsMenuAsPrimaryAction = false
        }
        guard let suggestions = controller?.suggestions(), !suggestions.isEmpty else {
            scroll.isHidden = true
            stack.isHidden = false
            return
        }
        chips.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for name in suggestions {
            var configuration = UIButton.Configuration.plain()
            configuration.attributedTitle = AttributedString(name, attributes: AttributeContainer([.font: UIFont.systemFont(ofSize: 15, weight: .medium)]))
            configuration.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 12, bottom: 0, trailing: 12)
            configuration.background.backgroundColor = Theme.sunkenUI
            configuration.background.cornerRadius = 9
            configuration.baseForegroundColor = Theme.amberUI
            chips.addArrangedSubview(UIButton(configuration: configuration, primaryAction: UIAction { [weak self] _ in
                self?.controller?.insertLink(name)
                self?.refresh()
            }))
        }
        scroll.isHidden = false
        stack.isHidden = true
    }
}

/// Where an editor was: kept while the lock replaces the canvas, so coming
/// back from the background puts the person where they were (V64 §5).
struct EditorMemory {
    var selection: NSRange
    var offset: CGPoint
    var editing: Bool
}

extension NoteEditorController {
    var memory: EditorMemory {
        EditorMemory(selection: textView.selectedRange, offset: textView.contentOffset, editing: textView.isFirstResponder)
    }

    func restore(_ memory: EditorMemory) {
        let length = textView.textStorage.length
        textView.layoutIfNeeded()
        let maxOffset = max(textView.contentSize.height + textView.adjustedContentInset.bottom - textView.bounds.height, -textView.adjustedContentInset.top)
        textView.setContentOffset(CGPoint(x: 0, y: min(memory.offset.y, maxOffset)), animated: false)
        textView.selectedRange = NSRange(location: min(memory.selection.location, length), length: 0)
        if memory.editing {
            textView.becomeFirstResponder()
            textView.setContentOffset(CGPoint(x: 0, y: min(memory.offset.y, maxOffset)), animated: false)
        }
    }
}

/// One line as VoiceOver reads it: the words as drawn, not the Markdown.
final class NoteLineElement: UIAccessibilityElement {
    var activate: (() -> Bool)?

    override func accessibilityActivate() -> Bool {
        activate?() ?? false
    }
}

extension NoteEditorController {
    /// The header, then one element per line with something to read. A task
    /// is a button whose value is done or not done and whose activation
    /// ticks it; a heading is a header; any other line puts the caret there.
    func accessibilityLines() -> [Any] {
        // The header is a subview VoiceOver finds on its own; listing it
        // here too read the date and the chips twice.
        var elements: [Any] = []
        textView.layoutIfNeeded()
        let ranges = textView.lineRanges
        let lines = Array(reading.lines.dropFirst(reading.bodyStart))
        let layout = textView.layout
        for (index, range) in ranges.enumerated() where index < lines.count {
            let line = lines[index]
            let words = line.visibleText
            guard !words.isEmpty, range.length > 0 else { continue }
            let element = NoteLineElement(accessibilityContainer: textView)
            let glyphs = layout.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            var rect = layout.boundingRect(forGlyphRange: glyphs, in: textView.textContainer)
            rect.origin.x += textView.textContainerInset.left
            rect.origin.y += textView.textContainerInset.top
            element.accessibilityFrameInContainerSpace = rect.insetBy(dx: -4, dy: -2)
            element.accessibilityLabel = line.role == .agent ? "Written by Thock: \(words)" : words
            switch line.kind {
            case .heading:
                element.accessibilityTraits = .header
            case .task(let done):
                element.accessibilityTraits = .button
                element.accessibilityValue = (line.isDropped ? "Skipped" : done ? "Done" : "Not done") + (line.chip.map { ", reminder \($0.label)" } ?? "")
                if line.role == .calendar || line.text.contains("<!--gcal:") {
                    element.accessibilityHint = "From your calendar"
                }
                element.activate = { [weak self] in
                    self?.toggle(line: index)
                    return true
                }
            case .hint:
                element.accessibilityTraits = .staticText
                element.accessibilityHint = "The template's prompt"
            default:
                element.accessibilityTraits = .staticText
            }
            if element.activate == nil, line.role != .agent, model?.isReadOnly == false {
                element.accessibilityHint = element.accessibilityHint ?? "Double-tap to write here"
                element.activate = { [weak self] in
                    guard let self else { return false }
                    self.textView.becomeFirstResponder()
                    self.textView.selectedRange = NSRange(location: range.location + range.length, length: 0)
                    return true
                }
            }
            elements.append(element)
            if index == journalEntryLabel, let rect = journalEntryRect() {
                let entry = NoteLineElement(accessibilityContainer: textView)
                entry.accessibilityFrameInContainerSpace = rect
                entry.accessibilityLabel = "New journal entry"
                entry.accessibilityHint = "Starts a new entry with the time"
                entry.accessibilityTraits = .button
                entry.activate = { [weak self] in
                    self?.startJournalEntry()
                    return true
                }
                elements.append(entry)
            }
        }
        return elements
    }
}

/// A row action's sheet over the editor: a time, or a reminder.
struct LineSheet: Identifiable, Equatable {
    enum Kind { case time, remind }
    var kind: Kind
    var item: PlannerItem
    var note: NoteID
    var id: String { "\(kind)-\(item.line)" }
}

/// The note editor in SwiftUI, with the header and the chips scrolling
/// above the text.
struct NoteEditorView<Header: View>: UIViewRepresentable {
    @Environment(AppModel.self) private var model
    var note: NoteID
    var header: Header

    func makeCoordinator() -> NoteEditorController {
        NoteEditorController(note: note, model: model)
    }

    func makeUIView(context: Context) -> NoteTextView {
        let controller = context.coordinator
        let view = controller.textView
        let host = UIHostingController(rootView: AnyView(header.environment(model)))
        host.view.backgroundColor = .clear
        host.sizingOptions = .intrinsicContentSize
        view.addSubview(host.view)
        view.header = host.view
        context.coordinator.headerHost = host
        view.isEditable = !model.isReadOnly
        model.register(controller)
        if let memory = model.takeEditorMemory(note) {
            // The lock tore the canvas down; put the caret and the scroll back.
            DispatchQueue.main.async { controller.restore(memory) }
        }
        return view
    }

    func updateUIView(_ view: NoteTextView, context: Context) {
        let _ = model.revision
        view.isEditable = !model.isReadOnly
        context.coordinator.headerHost?.rootView = AnyView(header.environment(model))
        context.coordinator.mergeFromStore()
        view.setNeedsLayout()
    }

    static func dismantleUIView(_ view: NoteTextView, coordinator: NoteEditorController) {
        coordinator.save()
        coordinator.model?.keepEditorMemory(coordinator.memory, for: coordinator.note)
        coordinator.model?.unregister(coordinator)
    }
}


