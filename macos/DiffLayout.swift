import Foundation

extension FileDiff {
    // Pair short replacements in source order. Reward common edges so that an
    // insertion before an edited line leaves a gap on the correct side.
    func aligned(_ old: Range<Int>, _ new: Range<Int>) -> [(Int?, Int?)] {
        guard !old.isEmpty, !new.isEmpty, old.count <= 32, new.count <= 32,
              old.allSatisfy({ before[$0].text.utf8.count <= 256 }),
              new.allSatisfy({ after[$0].text.utf8.count <= 256 }) else {
            return (0..<max(old.count, new.count)).map {
                ($0 < old.count ? old.lowerBound + $0 : nil, $0 < new.count ? new.lowerBound + $0 : nil)
            }
        }
        let left = old.map { Array(before[$0].text.trimmingCharacters(in: .whitespaces).utf8) }
        let right = new.map { Array(after[$0].text.trimmingCharacters(in: .whitespaces).utf8) }
        var scores = Array(repeating: Array(repeating: 0, count: right.count + 1), count: left.count + 1)
        for i in left.indices.reversed() {
            for j in right.indices.reversed() {
                let a = left[i], b = right[j]
                let start = zip(a, b).prefix { $0.0 == $0.1 }.count
                let end = zip(a.reversed(), b.reversed()).prefix { $0.0 == $0.1 }.count
                let common = min(start + end, a.count, b.count)
                let weight = 1 + 10 * common / max(a.count, b.count, 1)
                scores[i][j] = max(scores[i + 1][j], scores[i][j + 1], weight + scores[i + 1][j + 1])
            }
        }
        var pairs = [(Int?, Int?)]()
        var i = 0, j = 0
        while i < left.count || j < right.count {
            let score = scores[i][j]
            if i < left.count && score == scores[i + 1][j] {
                pairs.append((old.lowerBound + i, nil))
                i += 1
            } else if j < right.count && score == scores[i][j + 1] {
                pairs.append((nil, new.lowerBound + j))
                j += 1
            } else {
                pairs.append((old.lowerBound + i, new.lowerBound + j))
                i += 1
                j += 1
            }
        }
        return pairs
    }

    func sourceIndex(_ anchor: ComparisonSelection.Anchor) -> Int? {
        guard anchor.line > 0 else { return nil }
        return rows.firstIndex { (anchor.side == .before ? $0.before : $0.after) == anchor.line - 1 }
    }

    static func emphasis(_ text: String, comparedTo other: String) -> NSRange? {
        guard text.utf8.count <= 1024, other.utf8.count <= 1024 else { return nil }
        let a = Array(text), b = Array(other)
        func same(_ pair: (Character, Character)) -> Bool {
            String(pair.0).utf8.elementsEqual(String(pair.1).utf8)
        }
        let start = zip(a, b).prefix(while: same).count
        let end = zip(a.dropFirst(start).reversed(), b.dropFirst(start).reversed()).prefix(while: same).count
        guard start + end > 0, start + end < a.count else { return nil }
        let range = text.index(text.startIndex, offsetBy: start)..<text.index(text.endIndex, offsetBy: -end)
        return NSRange(range, in: text)
    }
}

// All navigation targets are source rows. Only page bounds and overview marks
// use positions in the folded list, which changes when a section is opened.
struct DiffLayout {
    static let pageSize = 240
    let diff: FileDiff
    let context: Int
    let query: String
    private(set) var visible: [Int] = []
    private(set) var matches: [Int] = []
    private(set) var changes: [Int] = []
    private(set) var sections: [Int: Range<Int>] = [:]
    private(set) var expanded = Set<Int>()
    private(set) var additions = IndexSet()
    private(set) var deletions = IndexSet()
    private(set) var hits = IndexSet()

    var targets: [Int] { query.isEmpty ? changes : matches }

    init(_ diff: FileDiff, context: Int, query: String, expanded: Set<Int> = []) {
        self.diff = diff
        self.context = context
        self.query = query
        let radius = min(20, max(0, context))
        var next = 0
        var lastChange: Int?
        for (index, row) in diff.rows.enumerated() {
            if row.changed {
                if lastChange.map({ index - $0 > min(6, 2 * radius) + 1 }) ?? true {
                    changes.append(index)
                }
                lastChange = index
            }
            let found = !query.isEmpty &&
                (row.before.map { diff.before[$0].text.localizedCaseInsensitiveContains(query) } == true ||
                 row.after.map { diff.after[$0].text.localizedCaseInsensitiveContains(query) } == true)
            if found { matches.append(index) }
            if context >= 0, row.changed || found {
                if next < index - radius { sections[next] = next..<(index - radius) }
                next = min(index + radius + 1, diff.rows.count)
            }
        }
        if context >= 0, next < diff.rows.count { sections[next] = next..<diff.rows.count }
        self.expanded = expanded.intersection(sections.keys)
        rebuild()
    }

    private mutating func rebuild() {
        visible = []
        hits = []
        additions = []
        deletions = []
        var index = 0, match = 0
        while index < diff.rows.count {
            let position = visible.count
            visible.append(index)
            let row = diff.rows[index]
            if row.changed {
                if row.after != nil { additions.insert(position) }
                if row.before != nil { deletions.insert(position) }
            }
            if match < matches.count, matches[match] == index {
                hits.insert(position)
                match += 1
            }
            if let section = sections[index], !expanded.contains(index) {
                index = section.upperBound
            } else {
                index += 1
            }
        }
    }

    mutating func toggle(_ start: Int) {
        guard sections[start] != nil else { return }
        if !expanded.insert(start).inserted { expanded.remove(start) }
        rebuild()
    }

    mutating func reveal(_ source: Int) {
        if let section = sections.values.first(where: { $0.contains(source) }),
           !expanded.contains(section.lowerBound) { toggle(section.lowerBound) }
    }

    func page(containing source: Int) -> Range<Int> {
        let position = visible.lastIndex { $0 <= source } ?? 0
        let start = position / Self.pageSize * Self.pageSize
        return start..<min(start + Self.pageSize, visible.count)
    }

    func hunkTitle(at index: Int) -> String? {
        guard let number = changes.firstIndex(of: index) else { return nil }
        let title = "Change \(number + 1)"
        for row in diff.rows[max(0, index - 12)...index].reversed() {
            guard let line = row.after.map({ diff.after[$0] }) ?? row.before.map({ diff.before[$0] }),
                  line.text.utf8.count <= 240 else { continue }
            let words = line.text.split(whereSeparator: \.isWhitespace).prefix(6).map(String.init)
                .drop(while: { ["private", "public", "static", "final", "mutating", "async", "pub"].contains($0) })
            guard let kind = words.first, ["func", "fn", "def", "function", "struct", "class", "enum", "protocol", "interface"].contains(kind),
                  let word = words.dropFirst().first else { continue }
            let name = word.prefix { $0.isLetter || $0.isNumber || $0 == "_" }
            if !name.isEmpty { return title + " · Near \(kind) \(name)" }
        }
        return title
    }
}
