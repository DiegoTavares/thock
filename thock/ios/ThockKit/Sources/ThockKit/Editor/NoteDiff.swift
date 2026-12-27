import Foundation

/// Turns what the editor holds into the phone's ordinary writes (V64 §8).
/// Every write is checked by running the shared applier on the text it will
/// meet, so the desk ends with exactly the lines the phone shows.
public enum NoteDiff {
    /// A run of changed lines: `old` at `start` in the text it was diffed
    /// against became `new`.
    public struct Hunk: Equatable, Sendable {
        public var start: Int
        public var old: [String]
        public var new: [String]
    }

    public struct Plan: Equatable, Sendable {
        public var writes: [WriteDocument]
        /// The note once the writes are applied: what the editor's base
        /// becomes. Equal to the editor's text unless a hunk was refused.
        public var text: String
        /// Hunks no write could express exactly. Their lines stay in the
        /// editor and are tried again on the next save.
        public var refused: [Hunk]
        /// Changes to blank lines only (the same words in the same order),
        /// which are not worth a write.
        public var blankOnly = 0
    }

    /// `make` stamps a write document with the phone's identity, for a kind.
    public static func plan(base: String, current: String, make: (WriteKind) -> WriteDocument) -> Plan {
        var file = TextFile(base)
        let new = TextFile(current).lines.map(\.text)
        var plan = Plan(writes: [], text: base, refused: [])
        var offset = 0
        for hunk in joiningBlankMoves(hunks(base: file.lines.map(\.text), current: new), in: file.lines.map(\.text)) {
            if hunk.old.filter({ !isBlank($0) }) == hunk.new.filter({ !isBlank($0) }) {
                plan.blankOnly += 1
                continue
            }
            let at = hunk.start + offset
            var expected = file.lines.map(\.text)
            guard at >= 0, at + hunk.old.count <= expected.count, Array(expected[at..<(at + hunk.old.count)]) == hunk.old else {
                plan.refused.append(hunk)
                continue
            }
            expected.replaceSubrange(at..<(at + hunk.old.count), with: hunk.new)
            let placed = Hunk(start: at, old: hunk.old, new: hunk.new)
            if let (writes, result) = express(placed, in: file, expected: expected, make: make) {
                plan.writes += writes
                file = result
                offset += hunk.new.count - hunk.old.count
            } else if let (writes, result) = expressLoosely(placed, in: file, expected: expected, make: make) {
                plan.writes += writes
                // The blank lines around the words differ from `expected`, so
                // the hunks below are placed by the first line with words
                // after this one, wherever the write left it.
                let lines = result.lines.map(\.text)
                let after = (at + hunk.new.count..<expected.count).first { !isBlank(expected[$0]) } ?? expected.count
                let words = expected[..<after].filter { !isBlank($0) }.count
                let landed = lines.indices.filter { !isBlank(lines[$0]) }.dropFirst(words).first ?? lines.count
                offset += hunk.new.count - hunk.old.count + landed - after
                file = result
            } else {
                plan.refused.append(hunk)
            }
        }
        plan.text = file.text
        return plan
    }

    /// Two hunks with only blank lines between them that together keep the
    /// same words are one blank-line move: a line with words taken out and
    /// put back across a blank line (`A, ""` against `"", A`) is not a
    /// removal and an insertion.
    static func joiningBlankMoves(_ hunks: [Hunk], in base: [String]) -> [Hunk] {
        var joined: [Hunk] = []
        for hunk in hunks {
            // A slid hunk can start inside the one before it; those stay apart.
            if let last = joined.last, last.start + last.old.count <= hunk.start {
                let gap = Array(base[(last.start + last.old.count)..<hunk.start])
                let both = Hunk(start: last.start, old: last.old + gap + hunk.old, new: last.new + gap + hunk.new)
                if gap.allSatisfy(isBlank), both.old.filter({ !isBlank($0) }) == both.new.filter({ !isBlank($0) }) {
                    joined[joined.count - 1] = both
                    continue
                }
            }
            joined.append(hunk)
        }
        return joined
    }

    static func isBlank(_ line: String) -> Bool {
        line.trimmingCharacters(in: .whitespaces).isEmpty
    }

    // MARK: Telling

    /// What to tell the person about the hunks a save refused, once per stuck
    /// change: `told` holds the changes already said, keyed by their lines,
    /// so one that only moved (a line typed above it) is not said again
    /// (council round 11). A change with no words (an empty task) loses
    /// nothing and is not said.
    public static func news(refused: [Hunk], told: Set<[String]>) -> (sentence: String?, told: Set<[String]>) {
        let keys = refused.map { $0.old + ["\u{0}"] + $0.new }
        let fresh = zip(refused, keys).filter { !told.contains($0.1) }.compactMap { hunk, _ in sentence(for: hunk) }
        return (fresh.first, Set(keys))
    }

    static func sentence(for hunk: Hunk) -> String? {
        // A task that is only a time (`- [ ] 09:00 - 11:40`) has no line
        // identity but is still something the person wrote.
        func shown(_ line: String) -> String? {
            let identity = SyncCore.lineIdentity(line)
            if !identity.isEmpty { return identity }
            var rest = SyncCore.strippingListMarker(line.trimmingCharacters(in: .whitespaces)[...])
            for checkbox in ["[ ] ", "[x] ", "[X] "] where rest.hasPrefix(checkbox) {
                rest = rest.dropFirst(checkbox.count)
            }
            return TimePrefix.parse(rest).map(\.raw)
        }
        func words(_ lines: [String]) -> String? {
            lines.lazy.compactMap(shown).first
        }
        func quoted(_ text: String) -> String {
            "\u{201C}" + (text.count > 32 ? text.prefix(31).trimmingCharacters(in: .whitespaces) + "\u{2026}" : text) + "\u{201D}"
        }
        if let added = words(hunk.new) {
            return quoted(added) + " can't be saved from the phone yet."
        }
        if let removed = words(hunk.old) {
            return "Removing " + quoted(removed) + " can't be saved from the phone yet."
        }
        return nil
    }

    // MARK: Hunks

    static func hunks(base: [String], current: [String]) -> [Hunk] {
        let difference = current.difference(from: base)
        var removed = Set<Int>()
        var inserted = Set<Int>()
        for change in difference {
            switch change {
            case .remove(let offset, _, _): removed.insert(offset)
            case .insert(let offset, _, _): inserted.insert(offset)
            }
        }
        var hunks: [Hunk] = []
        var old = 0
        var new = 0
        while old < base.count || new < current.count {
            if old < base.count, new < current.count, !removed.contains(old), !inserted.contains(new) {
                old += 1
                new += 1
                continue
            }
            var hunk = Hunk(start: old, old: [], new: [])
            var progressed = true
            while progressed {
                progressed = false
                while old < base.count, removed.contains(old) {
                    hunk.old.append(base[old])
                    old += 1
                    progressed = true
                }
                while new < current.count, inserted.contains(new) {
                    hunk.new.append(current[new])
                    new += 1
                    progressed = true
                }
            }
            hunks.append(slid(hunk, in: base))
        }
        return hunks
    }

    /// A pure insertion or removal that starts right after a blank line is
    /// moved up while that says the same thing, so it hangs off a line with
    /// words: `A, "", [C, ""]` reads as `A, ["", C], ""`.
    static func slid(_ hunk: Hunk, in base: [String]) -> Hunk {
        var hunk = hunk
        func blank(_ line: String) -> Bool { line.trimmingCharacters(in: .whitespaces).isEmpty }
        if hunk.old.isEmpty {
            while hunk.start > 0, blank(base[hunk.start - 1]), let last = hunk.new.last, last == base[hunk.start - 1] {
                hunk.new = [base[hunk.start - 1]] + hunk.new.dropLast()
                hunk.start -= 1
            }
        } else if hunk.new.isEmpty {
            while hunk.start > 0, blank(base[hunk.start - 1]), let last = hunk.old.last, last == base[hunk.start - 1] {
                hunk.old = [base[hunk.start - 1]] + hunk.old.dropLast()
                hunk.start -= 1
            }
        }
        return hunk
    }

    // MARK: Writes

    /// The narrowest writes that turn `file` into `expected` at this hunk.
    static func express(_ hunk: Hunk, in file: TextFile, expected: [String], make: (WriteKind) -> WriteDocument) -> ([WriteDocument], TextFile)? {
        let scopes = self.scopes(above: hunk.start, in: file)
        for scope in scopes {
            for strategy in fineStrategies(hunk) {
                if let found = run(strategy, hunk: hunk, scope: scope, file: file, expected: expected, make: make) {
                    return found
                }
            }
        }
        for scope in scopes where scope != nil {
            if let found = run([.section], hunk: hunk, scope: scope, file: file, expected: expected, make: make) {
                return found
            }
        }
        return nil
    }

    /// The last resort: writes whose result has every line the person sees
    /// in order but not every blank line between them. A blank line is not
    /// addressable, so words typed onto the blank line beside a section's
    /// closing rule (`# Journal`, a blank, `___`) can only land with the blank
    /// line kept (council round 11). The editor's next save sees a
    /// blank-only difference and writes nothing.
    static func expressLoosely(_ hunk: Hunk, in file: TextFile, expected: [String], make: (WriteKind) -> WriteDocument) -> ([WriteDocument], TextFile)? {
        var words = Array(hunk.new.drop(while: isBlank))
        while let last = words.last, isBlank(last) { words.removeLast() }
        guard !words.isEmpty else { return nil }
        var candidates = [Hunk(start: hunk.start, old: hunk.old, new: words)]
        if hunk.old.allSatisfy(isBlank) {
            // The blank lines stay; the words go in on either side of them,
            // or straight under the line with words above (a closing rule,
            // which only the whole file's scope can name).
            var under = hunk.start
            while under > 0, isBlank(file.lines[under - 1].text) { under -= 1 }
            candidates += [hunk.start, hunk.start + hunk.old.count, under].map { Hunk(start: $0, old: [], new: words) }
        }
        for candidate in candidates {
            let scopes = self.scopes(above: candidate.start, in: file)
            for scope in scopes {
                for strategy in fineStrategies(candidate) {
                    if let found = run(strategy, hunk: candidate, scope: scope, file: file, expected: expected, loose: true, make: make) {
                        return found
                    }
                }
            }
        }
        return nil
    }

    /// The heading the hunk sits under, then each heading that contains it,
    /// then the whole file (`nil`).
    static func scopes(above line: Int, in file: TextFile) -> [HeadingLine?] {
        let headings = file.headings()
        var scopes: [HeadingLine?] = []
        var level = Int.max
        for heading in headings.reversed() where heading.index < line && heading.level < level {
            scopes.append(heading)
            level = heading.level
        }
        scopes.append(nil)
        return scopes
    }

    /// One step of a strategy, resolved against the text as it stands when
    /// the step runs.
    enum Step {
        /// Replace the line at this offset into the hunk.
        case replace(Int)
        /// Remove the hunk's first remaining old line.
        case remove
        /// Insert the new lines from this offset on after the line above.
        case insertAfter(Int)
        case insertAt(Placement, from: Int)
        case section
    }

    static func fineStrategies(_ hunk: Hunk) -> [[Step]] {
        let old = hunk.old.count
        let new = hunk.new.count
        if old == 0 {
            return [[.insertAfter(0)], [.insertAt(.end, from: 0)], [.insertAt(.beforeChildren, from: 0)]]
        }
        if new == 0 {
            return [Array(repeating: .remove, count: old)]
        }
        if old == new {
            return [(0..<old).map(Step.replace)]
        }
        // Also: take the old lines out, then put the new ones in after the
        // line above. It is the one shape that reaches a line no write can
        // address once replaced (an emptied `> `), and at the whole-file
        // scope it carries a closing rule a section's body leaves out.
        let removeThenInsert = Array(repeating: Step.remove, count: old) + [.insertAfter(0)]
        if old < new {
            return [(0..<old).map(Step.replace) + [.insertAfter(old)], removeThenInsert]
        }
        return [(0..<new).map(Step.replace) + Array(repeating: .remove, count: old - new), removeThenInsert]
    }

    static func run(_ steps: [Step], hunk: Hunk, scope: HeadingLine?, file: TextFile, expected: [String], loose: Bool = false, make: (WriteKind) -> WriteDocument) -> ([WriteDocument], TextFile)? {
        var text = file
        var writes: [WriteDocument] = []
        let start = hunk.start
        var replaced = 0
        for step in steps {
            let heading = scope.map { reference($0, in: text) }
            var write: WriteDocument
            switch step {
            case .replace(let offset):
                guard let anchor = anchor(start + offset, in: text, scope: scope) else { return nil }
                write = make(.replaceLine)
                write.heading = heading
                write.lineHash = anchor.lineHash
                write.ordinal = anchor.ordinal
                write.newLine = hunk.new[offset]
                replaced += 1
            case .remove:
                // Each removal pulls the next old line up into its place.
                guard let anchor = anchor(start + replaced, in: text, scope: scope) else { return nil }
                write = make(.removeLine)
                write.heading = heading
                write.lineHash = anchor.lineHash
                write.ordinal = anchor.ordinal
            case .insertAfter(let from):
                guard let anchor = anchor(start + from - 1, in: text, scope: scope) else { return nil }
                write = make(.append)
                write.heading = heading
                write.lines = Array(hunk.new[from...])
                write.after = anchor
            case .insertAt(let placement, let from):
                write = make(.append)
                write.heading = heading
                write.placement = placement
                write.lines = Array(hunk.new[from...])
            case .section:
                guard let scope else { return nil }
                let section = text.section(of: scope)
                let after = TextFile(expected.joined(separator: "\n") + "\n")
                guard let moved = after.headings().first(where: { $0.index == scope.index && $0.text == scope.text }) else { return nil }
                write = make(.replaceSection)
                write.heading = heading
                write.baseHash = SyncCore.sectionHash(lines: text.lines[section.body].map(\.text))
                write.lines = after.lines[after.section(of: moved).body].map(\.text)
            }
            guard !SyncCore.effectPresent(content: text.text, write: write) else { return nil }
            let applied = SyncCore.apply(existing: text.text, write: write)
            // Anything but a clean apply (a kept-both, a new heading) is not
            // what the person sees, so it is not this write.
            guard applied.outcome == .applied, SyncCore.effectPresent(content: applied.text, write: write) else { return nil }
            text = TextFile(applied.text)
            writes.append(write)
        }
        if loose {
            guard text.lines.map(\.text).filter({ !isBlank($0) }) == expected.filter({ !isBlank($0) }) else { return nil }
        } else {
            guard text.lines.map(\.text) == expected else { return nil }
        }
        return (writes, text)
    }

    /// How a write names the line at `index`: its hash, and which of the
    /// lines with that hash in the scope's body it is.
    static func anchor(_ index: Int, in file: TextFile, scope: HeadingLine?) -> LineAnchor? {
        let section = scope.map { file.section(of: $0) } ?? file.wholeFile()
        let mask = file.contentMask()
        guard section.body.contains(index), mask[index], !SyncCore.lineIdentity(file.lines[index].text).isEmpty else { return nil }
        let hash = SyncCore.lineHash(file.lines[index].text)
        let twins = section.body.filter { mask[$0] && !SyncCore.lineIdentity(file.lines[$0].text).isEmpty && SyncCore.lineHash(file.lines[$0].text) == hash }
        guard let ordinal = twins.firstIndex(of: index) else { return nil }
        return LineAnchor(lineHash: hash, ordinal: ordinal)
    }

    static func reference(_ heading: HeadingLine, in file: TextFile) -> HeadingRef {
        NoteView.reference(heading, in: file.headings())
    }
}

/// A three-way merge by line (V64 §8.1): what the editor changed since
/// `base`, over what the store holds now. Lines only one side changed take
/// that side. Where both changed the same lines, both versions stay, the
/// editor's first: a later save never writes over words the desk added.
public enum LineMerge {
    public static func merge(base: String, mine: String, theirs: String) -> String {
        let baseLines = TextFile(base).lines.map(\.text)
        let ours = NoteDiff.hunks(base: baseLines, current: TextFile(mine).lines.map(\.text)).map { Entry(hunk: $0, mine: true) }
        let others = NoteDiff.hunks(base: baseLines, current: TextFile(theirs).lines.map(\.text)).map { Entry(hunk: $0, mine: false) }
        // An insertion sorts before a change starting at the same line: it
        // goes in above it, and the two do not overlap.
        let sorted = (ours + others).sorted { left, right in
            if left.hunk.start != right.hunk.start { return left.hunk.start < right.hunk.start }
            return left.hunk.old.isEmpty && !right.hunk.old.isEmpty
        }

        var clusters: [[Entry]] = []
        var end = 0
        for entry in sorted {
            let start = entry.hunk.start
            if var last = clusters.last, let first = last.first {
                let lastIsPoint = end == first.hunk.start && last.allSatisfy { $0.hunk.old.isEmpty }
                if start < end || (lastIsPoint && entry.hunk.old.isEmpty && start == end) {
                    last.append(entry)
                    clusters[clusters.count - 1] = last
                    end = max(end, start + entry.hunk.old.count)
                    continue
                }
            }
            clusters.append([entry])
            end = start + entry.hunk.old.count
        }

        var output: [String] = []
        var position = 0
        for cluster in clusters {
            let start = cluster.map(\.hunk.start).min() ?? position
            let stop = cluster.map { $0.hunk.start + $0.hunk.old.count }.max() ?? start
            output += baseLines[position..<start]
            let mineRegion = region(cluster.filter(\.mine), start: start, end: stop, base: baseLines)
            let theirRegion = region(cluster.filter { !$0.mine }, start: start, end: stop, base: baseLines)
            if !cluster.contains(where: { !$0.mine }) {
                output += mineRegion
            } else if !cluster.contains(where: \.mine) {
                output += theirRegion
            } else {
                output += mineRegion
                if theirRegion != mineRegion { output += theirRegion }
            }
            position = stop
        }
        output += baseLines[position...]
        guard !output.isEmpty else { return "" }
        return output.joined(separator: "\n") + (theirs.hasSuffix("\n") || mine.hasSuffix("\n") ? "\n" : "")
    }

    struct Entry {
        var hunk: NoteDiff.Hunk
        var mine: Bool
    }

    /// One side's text for `base[start..<end]`: its hunks there, in order.
    static func region(_ entries: [Entry], start: Int, end: Int, base: [String]) -> [String] {
        var lines: [String] = []
        var cursor = start
        for entry in entries.sorted(by: { $0.hunk.start < $1.hunk.start }) {
            lines += base[cursor..<entry.hunk.start]
            lines += entry.hunk.new
            cursor = entry.hunk.start + entry.hunk.old.count
        }
        lines += base[cursor..<end]
        return lines
    }
}
