import Foundation

// Tags (V59 §5.1): `#name` with optional `/sub` segments, where a tag counts
// in a note, and the date a tagged line belongs to. A port of the desk's
// `thock_sync_core::tags`, held to the same vectors (`tags.json`), so both
// devices see the same tagged lines.
//
// Like the reminder port, it reads UTF-8 bytes: ranges are UTF-8 offsets
// into the line, and line indexes count from 0 over the note split on `\n`.

/// One tag on a line: its lowercase name, and the source range from the `#`
/// through its last character.
public struct LineTag: Hashable, Sendable {
    public var tag: String
    public var range: Range<Int>
}

/// A line of a note that carries at least one tag.
public struct TaggedLine: Hashable, Sendable {
    /// The line's index in the note, counting from 0.
    public var line: Int
    /// The line's tags, lowercase, each once, in the order they first appear.
    public var tags: [String]
    /// The nearest heading above the line, as written without its `#`s.
    public var heading: String?
    /// The line without its trailing HTML comments, trimmed.
    public var text: String
    /// The daily note's day, else a date opening the line, else the front
    /// matter's `date:`. `nil` leaves it to the caller.
    public var date: VaultDay?
}

public enum Tags {
    /// The tags on a single line read out of context: as if it were the
    /// whole note, so a heading, a fence delimiter or a front-matter line has
    /// none.
    public static func lineTags(_ line: String) -> [LineTag] {
        scanNote(TextFile(line)).first { $0.line == 0 }?.tags ?? []
    }

    /// Every tag in `text` read as one note, by line index.
    public static func noteTags(_ text: String) -> [(line: Int, tags: [LineTag])] {
        scanNote(TextFile(text)).map { ($0.line, $0.tags) }
    }

    /// Every tagged line of the note at the vault-relative `path`, top to
    /// bottom. Headings, fenced code, front matter and HTML comments carry
    /// no tags.
    public static func parseNote(_ text: String, path: String, daily: DailyNotes) -> [TaggedLine] {
        let file = TextFile(text)
        let noteDate = daily.day(of: path)
        let frontMatter = frontMatterDate(text)
        return scanNote(file).map { found in
            let line = found.line < file.lines.count ? file.lines[found.line].text : ""
            var names: [String] = []
            for tag in found.tags where !names.contains(where: { Health.sameBytes($0, tag.tag) }) {
                names.append(tag.tag)
            }
            return TaggedLine(line: found.line, tags: names, heading: found.heading, text: taggedText(line),
                              date: noteDate ?? lineDate(line) ?? frontMatter)
        }
    }

    private struct ScannedLine {
        var line: Int
        var tags: [LineTag]
        var heading: String?
    }

    private static func scanNote(_ file: TextFile) -> [ScannedLine] {
        let protected = file.contentMask().map { !$0 }
        let headings = file.headings()
        var nextHeading = 0
        var heading: String?
        var inComment = false
        var scanned: [ScannedLine] = []
        for (index, line) in file.lines.enumerated() where !protected[index] {
            let startsInComment = inComment
            let (tags, commentOpen) = scanLine(Array(line.text.utf8)[...], inComment: inComment)
            inComment = commentOpen
            let isHeading = nextHeading < headings.count && headings[nextHeading].index == index
            if isHeading {
                nextHeading += 1
            }
            // A heading line carries no tags, but a comment it opens or
            // closes still counts; one that begins inside a comment is
            // comment text, not a heading.
            if isHeading, !startsInComment {
                heading = headings[nextHeading - 1].text
                continue
            }
            if !tags.isEmpty {
                scanned.append(ScannedLine(line: index, tags: tags, heading: heading))
            }
        }
        return scanned
    }

    /// `line` without its trailing HTML comments (and any comment it leaves
    /// open), trimmed: how a tagged line is shown.
    public static func taggedText(_ line: String) -> String {
        let bytes = Array(line.utf8)[...]
        let writable = bytes.prefix(Reminders.writableEnd(bytes))
        return Bytes.string(Bytes.trimmed(writable.prefix(Reminders.trailingCommentsStart(writable))))
    }

    /// A `YYYY-MM-DD` at the start of the line's text, after its
    /// indentation, list marker and checkbox, followed by the end of the line
    /// or a character that is neither a letter, a digit nor `-`.
    public static func lineDate(_ line: String) -> VaultDay? {
        let text = Bytes.stripCheckbox(Bytes.stripListMarker(Bytes.trimStart(Array(line.utf8)[...])))
        guard text.count >= 10, let date = Reminders.parseISODate(text.prefix(10)) else { return nil }
        guard let next = Bytes.string(text.dropFirst(10)).unicodeScalars.first else { return date }
        return isAlphanumeric(next) || next == "-" ? nil : date
    }

    /// The `date:` key of the note's front matter, read as `YYYY-MM-DD`,
    /// quoted or not, and possibly followed by a time (`2026-10-14T09:30`).
    public static func frontMatterDate(_ text: String) -> VaultDay? {
        let file = TextFile(text)
        guard let first = file.lines.first, first.text == "---", file.contentMask().first == false else { return nil }
        for line in file.lines.dropFirst() {
            if line.text == "---" || line.text == "..." {
                return nil
            }
            let bytes = Array(line.text.utf8)[...]
            guard let colon = bytes.firstIndex(of: UInt8(ascii: ":")) else { continue }
            guard Bytes.string(Bytes.trimmed(bytes[..<colon])).lowercased() == "date",
                  Bytes.trimmed(bytes[..<colon]).allSatisfy({ $0 < 0x80 })
            else { continue }
            var value = Bytes.trimmed(bytes[(colon + 1)...])
            while let quote = value.first, quote == UInt8(ascii: "\"") || quote == UInt8(ascii: "'") {
                value = value.dropFirst()
            }
            while let quote = value.last, quote == UInt8(ascii: "\"") || quote == UInt8(ascii: "'") {
                value = value.dropLast()
            }
            guard value.count >= 10, let date = Reminders.parseISODate(value.prefix(10)) else { return nil }
            switch value.dropFirst(10).first {
            case nil, UInt8(ascii: "T"), UInt8(ascii: " "): return date
            default: return nil
            }
        }
        return nil
    }

    /// The tag a person or an agent names, as stored: one leading `#`
    /// optional, lowercased, and it must be a whole tag. `nil` when it is not
    /// one.
    public static func normalize(_ text: String) -> String? {
        var body = Bytes.trimmed(Array(text.utf8)[...])
        if body.first == UInt8(ascii: "#") {
            body = body.dropFirst()
        }
        guard !body.isEmpty, tagLength(body) == body.count else { return nil }
        return lowercased(Bytes.string(body))
    }

    /// Whether the stored `tag` answers `query` (both normalized): the same
    /// tag, or one below it on whole segments.
    public static func matches(_ tag: String, query: String) -> Bool {
        let tagBytes = Array(tag.utf8)
        let queryBytes = Array(query.utf8)
        return tagBytes == queryBytes
            || (tagBytes.starts(with: queryBytes) && tagBytes.count > queryBytes.count && tagBytes[queryBytes.count] == UInt8(ascii: "/"))
    }

    /// The tags on one line and whether an HTML comment is still open at its
    /// end.
    private static func scanLine(_ line: ArraySlice<UInt8>, inComment: Bool) -> ([LineTag], Bool) {
        let scan = Reminders.scanInline(line, inComment: inComment)
        let excluded = scan.excluded + linkRanges(line) + urlRanges(line)
        var tags: [LineTag] = []
        var previous: Unicode.Scalar?
        var skipUntil = 0
        var offset = 0
        for scalar in Bytes.string(line).unicodeScalars {
            let here = offset
            offset += scalar.utf8.count
            let before = previous
            previous = scalar
            guard here >= skipUntil, scalar == "#" else { continue }
            if let before, !(before.properties.isWhitespace || before == "(") {
                continue
            }
            if excluded.contains(where: { $0.contains(here) }) {
                continue
            }
            let body = line.dropFirst(here + 1)
            let length = tagLength(body)
            guard length > 0 else { continue }
            let end = here + 1 + length
            tags.append(LineTag(tag: lowercased(Bytes.string(body.prefix(length))), range: here..<end))
            skipUntil = end
        }
        return (tags, scan.commentOpen)
    }

    /// The byte length of the tag at the start of `text` (after its `#`): a
    /// segment, then any number of `/segment`. Zero when there is none.
    static func tagLength(_ text: ArraySlice<UInt8>) -> Int {
        var length = segmentLength(text)
        guard length > 0 else { return 0 }
        while text.dropFirst(length).first == UInt8(ascii: "/") {
            let segment = segmentLength(text.dropFirst(length + 1))
            guard segment > 0 else { break }
            length += 1 + segment
        }
        return length
    }

    /// A letter, then letters, digits, `-` or `_`.
    private static func segmentLength(_ text: ArraySlice<UInt8>) -> Int {
        var length = 0
        for scalar in Bytes.string(text).unicodeScalars {
            if length == 0 {
                guard scalar.properties.isAlphabetic else { return 0 }
            } else if !(isAlphanumeric(scalar) || scalar == "-" || scalar == "_") {
                break
            }
            length += scalar.utf8.count
        }
        return length
    }

    /// Rust's `char::is_alphanumeric`: Alphabetic, or a number (Nd, Nl, No).
    static func isAlphanumeric(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.properties.isAlphabetic { return true }
        switch scalar.properties.generalCategory {
        case .decimalNumber, .letterNumber, .otherNumber: return true
        default: return false
        }
    }

    /// Rust's `str::to_lowercase`: each scalar's full lowercase mapping, and
    /// a capital sigma that ends a word becomes the final form `ς`, so a
    /// tag is stored the same on both devices.
    static func lowercased(_ text: String) -> String {
        let scalars = Array(text.unicodeScalars)
        func casedNext<S: Sequence>(_ sequence: S) -> Bool where S.Element == Unicode.Scalar {
            sequence.first { !$0.properties.isCaseIgnorable }?.properties.isCased ?? false
        }
        var output = ""
        for (index, scalar) in scalars.enumerated() {
            if scalar == "\u{03A3}" {
                let final = casedNext(scalars[..<index].reversed()) && !casedNext(scalars[(index + 1)...])
                output += final ? "\u{03C2}" : "\u{03C3}"
            } else {
                output += scalar.properties.lowercaseMapping
            }
        }
        return output
    }

    /// Where a link points: an inline link's `(destination)`, a
    /// `[[wikilink]]`'s inside, and a reference definition's destination.
    private static func linkRanges(_ line: ArraySlice<UInt8>) -> [Range<Int>] {
        let bytes = Array(line)
        var ranges: [Range<Int>] = []
        var search = 0
        while let found = Bytes.firstRange(of: "](", in: bytes[search...]) {
            let start = found.upperBound
            var depth = 1
            var end = bytes.count
            var index = start
            while index < bytes.count {
                if bytes[index] == UInt8(ascii: "(") {
                    depth += 1
                } else if bytes[index] == UInt8(ascii: ")") {
                    depth -= 1
                    if depth == 0 {
                        end = index
                        break
                    }
                }
                index += 1
            }
            ranges.append(start..<end)
            search = max(end, start)
        }
        search = 0
        while let found = Bytes.firstRange(of: "[[", in: bytes[search...]) {
            let start = found.upperBound
            guard let close = Bytes.firstRange(of: "]]", in: bytes[start...]) else { break }
            ranges.append(start..<close.lowerBound)
            search = close.upperBound
        }
        if let destination = referenceDestination(bytes) {
            ranges.append(destination)
        }
        return ranges
    }

    /// The destination of a link reference definition, `[label]:
    /// destination`: at most three spaces of indent, a label with no
    /// brackets that is not a footnote, the colon right after it, and the
    /// destination up to the next whitespace.
    private static func referenceDestination(_ line: [UInt8]) -> Range<Int>? {
        let indent = line.prefix { $0 == UInt8(ascii: " ") }.count
        guard indent <= 3, line.dropFirst(indent).first == UInt8(ascii: "[") else { return nil }
        let labelStart = indent + 1
        guard let close = line[labelStart...].firstIndex(of: UInt8(ascii: "]")) else { return nil }
        let label = line[labelStart..<close]
        guard !Bytes.trimmed(label).isEmpty, !label.contains(UInt8(ascii: "[")), label.first != UInt8(ascii: "^"),
              close + 1 < line.count, line[close + 1] == UInt8(ascii: ":")
        else { return nil }
        let after = line[(close + 2)...]
        let start = close + 2 + (after.count - Bytes.trimStart(after).count)
        var end = start
        for scalar in Bytes.string(line[start...]).unicodeScalars {
            if scalar.properties.isWhitespace { break }
            end += scalar.utf8.count
        }
        return end > start ? start..<end : nil
    }

    /// Bare URLs (`scheme://…` up to whitespace or `>`).
    private static func urlRanges(_ line: ArraySlice<UInt8>) -> [Range<Int>] {
        let bytes = Array(line)
        var ranges: [Range<Int>] = []
        var search = 0
        while search <= bytes.count, let found = Bytes.firstRange(of: "://", in: bytes[search...]) {
            let separator = found.lowerBound
            var schemeStart = separator
            while schemeStart > 0 {
                let byte = bytes[schemeStart - 1]
                let isScheme = (byte >= 0x30 && byte <= 0x39) || (byte >= 0x41 && byte <= 0x5A) || (byte >= 0x61 && byte <= 0x7A)
                    || byte == UInt8(ascii: "+") || byte == UInt8(ascii: ".") || byte == UInt8(ascii: "-")
                guard isScheme else { break }
                schemeStart -= 1
            }
            var end = separator
            for scalar in Bytes.string(bytes[separator...]).unicodeScalars {
                if scalar.properties.isWhitespace || scalar == ">" { break }
                end += scalar.utf8.count
            }
            if schemeStart < separator {
                ranges.append(schemeStart..<end)
            }
            search = max(end, separator + 3)
        }
        return ranges
    }
}
