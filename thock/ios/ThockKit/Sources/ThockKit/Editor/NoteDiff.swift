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
        /// Changes to blank lines only, which are not worth a write.
        public var blankOnly = 0
    }

    /// `make` stamps a write document with the phone's identity, for a kind.
    public static func plan(base: String, current: String, make: (WriteKind) -> WriteDocument) -> Plan {
        var file = TextFile(base)
        let new = TextFile(current).lines.map(\.text)
        var plan = Plan(writes: [], text: base, refused: [])
        var offset = 0
        for hunk in hunks(base: file.lines.map(\.text), current: new) {
            if (hunk.old + hunk.new).allSatisfy({ $0.trimmingCharacters(in: .whitespaces).isEmpty }) {
                plan.blankOnly += 1
                continue
            }
            let at = hunk.start + offset
            var expected = file.lines.map(\.text)
            expected.replaceSubrange(at..<(at + hunk.old.count), with: hunk.new)
            if let (writes, result) = express(Hunk(start: at, old: hunk.old, new: hunk.new), in: file, expected: expected, make: make) {
                plan.writes += writes
                file = result
                offset += hunk.new.count - hunk.old.count
            } else {
                plan.refused.append(hunk)
            }
        }
        plan.text = file.text
        return plan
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

    static func run(_ steps: [Step], hunk: Hunk, scope: HeadingLine?, file: TextFile, expected: [String], make: (WriteKind) -> WriteDocument) -> ([WriteDocument], TextFile)? {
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
        guard text.lines.map(\.text) == expected else { return nil }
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
