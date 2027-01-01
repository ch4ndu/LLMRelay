import SwiftUI

// LF is a byte delimiter. Swift String equality would also treat differently
// encoded Unicode as equal, and Character splitting would miss CRLF.
struct DiffLine {
    let text: String
    let ending: String
    let key: Data

    static func parse(_ source: String, ignoreWhitespace: Bool) -> [Self]? {
        var lines: [Self] = []
        let bytes = source.utf8
        var start = bytes.startIndex
        while start < bytes.endIndex {
            let stop = bytes[start...].firstIndex(of: 10) ?? bytes.endIndex
            let hasLF = stop != bytes.endIndex
            let end = hasLF ? bytes.index(after: stop) : stop
            guard lines.count < 20_000, bytes.distance(from: start, to: end) <= 16_384 else { return nil }
            let crlf = hasLF && bytes[start..<stop].last == 13
            let content = bytes[start..<(crlf ? bytes.index(before: stop) : stop)]
            let raw = bytes[start..<end]
            let key = ignoreWhitespace ? Data(raw.filter { $0 != 9 && $0 != 32 && $0 != 13 }) : Data(raw)
            lines.append(Self(text: String(decoding: content, as: UTF8.self),
                              ending: hasLF ? (crlf ? "  CRLF" : "") : "  No final newline",
                              key: key))
            start = end
        }
        return lines
    }
}

struct FileDiff {
    struct Row {
        let before: Int?
        let after: Int?
        let changed: Bool
        var partner: Int?

        var anchor: ComparisonSelection.Anchor? {
            if let after { return .init(side: .after, line: after + 1) }
            if let before { return .init(side: .before, line: before + 1) }
            return nil
        }
    }

    let before: [DiffLine]
    let after: [DiffLine]
    var rows: [Row] = []
    var additions = 0
    var deletions = 0
    var grouped = false
    let split: Bool
    let ignoreWhitespace: Bool

    init?(before: String, after: String, split: Bool, ignoreWhitespace: Bool) {
        guard let old = DiffLine.parse(before, ignoreWhitespace: ignoreWhitespace),
              let new = DiffLine.parse(after, ignoreWhitespace: ignoreWhitespace) else { return nil }
        self.split = split
        self.ignoreWhitespace = ignoreWhitespace
        self.before = old
        self.after = new
        compare(old.indices, new.indices, split: split, depth: 0)
    }

    private mutating func equal(_ old: Int, _ new: Int) {
        rows.append(Row(before: old, after: new, changed: false))
    }

    private mutating func edit(_ old: Range<Int>, _ new: Range<Int>, split: Bool) {
        additions += new.count
        deletions += old.count
        guard !old.isEmpty || !new.isEmpty else { return }
        let pairs = aligned(old, new)
        if split {
            for (i, j) in pairs {
                rows.append(Row(before: i, after: j, changed: true))
            }
        } else {
            for (i, j) in pairs where i != nil {
                rows.append(Row(before: i, after: nil, changed: true, partner: j))
            }
            for (i, j) in pairs where j != nil {
                rows.append(Row(before: nil, after: j, changed: true, partner: i))
            }
        }
    }

    private func nearestPivot(for index: Int, in range: Range<Int>, expected: Int) -> Int? {
        let key = before[index].key
        if range.contains(expected), after[expected].key == key { return expected }
        let matches = range.lazy.filter { self.after[$0].key == key }
        return matches.min { abs($0 - expected) < abs($1 - expected) }
    }

    // A shorter edit script must match more copies of a key we both inserted
    // and deleted. It would skip strictly fewer lines on each side, which
    // bounds where each deleted line could match, even among repeated lines.
    private func hasAmbiguousPartition() -> Bool {
        var inserted = Set<Data>()
        var possibleMatches = [Data: Range<Int>]()
        for row in rows where row.changed {
            if let j = row.after { inserted.insert(after[j].key) }
            if let i = row.before {
                let key = before[i].key
                let lower = possibleMatches[key]?.lowerBound ?? (i - deletions + 1)
                possibleMatches[key] = lower..<(i + additions)
            }
        }
        if inserted.isDisjoint(with: possibleMatches.keys) { return false }
        return after.indices.contains { j in
            let key = after[j].key
            return inserted.contains(key) && possibleMatches[key]?.contains(j) == true
        }
    }

    private mutating func compare(_ old: Range<Int>, _ new: Range<Int>, split: Bool, depth: Int) {
        var i = old.lowerBound, j = new.lowerBound
        while i < old.upperBound && j < new.upperBound && before[i].key == after[j].key {
            equal(i, j)
            i += 1
            j += 1
        }
        var a = old.upperBound, b = new.upperBound
        while a > i && b > j && before[a - 1].key == after[b - 1].key {
            a -= 1
            b -= 1
        }
        defer { for k in a..<old.upperBound { equal(k, b + (k - a)) } }
        guard i < a && j < b else { return edit(i..<a, j..<b, split: split) }

        // Bound the quadratic worst case of difference(from:). Divide large
        // regions at a shared line, or show the whole replacement explicitly.
        if (a - i) + (b - j) > 1_536 {
            if depth < 8 {
                let mid = (i + a) / 2
                if let pivot = nearestPivot(for: mid, in: j..<b, expected: j + (mid - i)) {
                    compare(i..<mid, j..<pivot, split: split, depth: depth + 1)
                    equal(mid, pivot)
                    compare((mid + 1)..<a, (pivot + 1)..<b, split: split, depth: depth + 1)
                    if depth == 0, !grouped { grouped = hasAmbiguousPartition() }
                    return
                }
            }
            grouped = true
            return edit(i..<a, j..<b, split: split)
        }
        let changes = after[j..<b].map(\.key).difference(from: before[i..<a].map(\.key))
        var removed = Set<Int>(), inserted = Set<Int>()
        for change in changes {
            switch change {
            case .remove(let offset, _, _): removed.insert(i + offset)
            case .insert(let offset, _, _): inserted.insert(j + offset)
            }
        }
        while i < a || j < b {
            let start = i, target = j
            while removed.contains(i) { i += 1 }
            while inserted.contains(j) { j += 1 }
            edit(start..<i, target..<j, split: split)
            if i < a && j < b {
                equal(i, j)
                i += 1
                j += 1
            }
        }
    }
}

extension ReviewSummary {
    // Run on the generic executor. Keep only counts and a few lines from the first text edit.
    static func inspect(_ page: J, preview: Bool) async throws -> (ReviewLineCounts, ReviewExcerpt?) {
        try Task.checkCancellation()
        let content = page["content"]
        guard content["kind"] == "text", let index = page["file"]["index"].number,
              let diff = FileDiff(before: content["before"].text, after: content["after"].text,
                                  split: false, ignoreWhitespace: false) else { throw DesktopError.invalid }
        try Task.checkCancellation()
        let counts = ReviewLineCounts(additions: diff.additions, deletions: diff.deletions, grouped: diff.grouped)
        guard preview, let first = diff.rows.firstIndex(where: \.changed) else { return (counts, nil) }
        let lines = diff.rows.dropFirst(max(0, first - 1)).prefix(6).compactMap { row -> ReviewExcerpt.Line? in
            guard let line = row.after.map({ diff.after[$0] }) ?? row.before.map({ diff.before[$0] }) else { return nil }
            let text = String(line.text.prefix(200))
            return ReviewExcerpt.Line(before: row.before.map { $0 + 1 }, after: row.after.map { $0 + 1 },
                                      text: text, ending: text.utf8.count < line.text.utf8.count ? "…" : line.ending)
        }
        return (counts, ReviewExcerpt(index: index, lines: lines))
    }
}

private struct DiffAnchor: Identifiable {
    let side: String
    let line: Int
    let count: Int
    var id: String { side + String(line) }
}

private struct DiffNote: View {
    @Environment(\.studio) private var studio
    let path: String
    let anchor: DiffAnchor
    let usedBytes: Int
    let submit: (ReviewNote) -> Bool
    @Environment(\.dismiss) private var dismiss
    @State private var note = ""
    @State private var from = ""
    @State private var through = ""
    @State private var unavailable = false
    @State private var confirmDiscard = false

    var body: some View {
        let first = from.isEmpty ? anchor.line : Int(from) ?? 0
        let last = through.isEmpty ? first : Int(through) ?? 0
        let valid = first > 0 && last >= first && last <= anchor.count
        let body = note.trimmingCharacters(in: .whitespacesAndNewlines)
        let draft = ReviewNote(path: path, side: anchor.side, start: first, end: last, text: body)
        let total = usedBytes + (usedBytes > 0 ? 2 : 0) + draft.formatted.utf8.count
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Comment on selected lines", systemImage: "text.bubble").font(.title2.bold())
            ScrollView {
                Text(verbatim: path).font(.callout.monospaced()).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 64)
            HStack {
                Text("\(anchor.side.capitalized) · Line")
                TextField(String(anchor.line), text: $from).frame(width: 70).accessibilityLabel("First line")
                Text("through")
                TextField(String(first), text: $through).frame(width: 70).accessibilityLabel("Last line")
            }
            if !valid { Text("Choose lines in order from 1 to \(anchor.count).").foregroundColor(studio.colors.warning) }
            TextEditor(text: $note).frame(height: 90).accessibilityLabel("Draft line comment")
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(studio.border).allowsHitTesting(false))
            Text("The agent sees this comment only when you send feedback.").font(.callout).foregroundColor(studio.muted)
            ReviewBudget(bytes: total)
            if unavailable {
                Text("Couldn’t add this comment. Copy your text and check that the file is still open for review.")
                    .foregroundColor(studio.colors.warning)
            }
            HStack {
                Spacer()
                Button("Cancel") {
                    if note.isEmpty { dismiss() } else { confirmDiscard = true }
                }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                Button("Save draft comment") {
                    if submit(draft) { dismiss() }
                    else { unavailable = true }
                }.desktopAction(.primary).disabled(!valid || body.isEmpty || total > ReviewNote.limit)
            }
        }.padding(studio.inset).frame(width: 420)
            .interactiveDismissDisabled(!note.isEmpty)
            .alert("Discard this comment?", isPresented: $confirmDiscard) {
                Button("Keep editing", role: .cancel) {}
                Button("Discard comment", role: .destructive) { dismiss() }
            }
    }
}

final class DiffReading {
    struct Position {
        let anchor: ComparisonSelection.Anchor
        let folded: Bool
    }
    var positions: [Int64: Position] = [:]
    var lastJump: UUID?
}

struct DiffViewer: View {
    @Environment(\.studio) private var studio
    let path: String
    let before: String
    let after: String
    let usedBytes: Int
    let onComment: (ReviewNote) -> Bool
    let canComment: Bool
    let navigation: ComparisonSelection
    let width: CGFloat
    let commentPresented: (Bool) -> Void
    let notes: [ReviewNote]
    let manage: (ReviewNote, Bool) -> Void
    let reading: DiffReading
    let moveRequest: DiffMove?
    @Binding var search: String

    @MacSetting("diff.split") private var explicitSplit: Bool?
    @MacSetting("diff.ignoreWhitespace") private var ignoreWhitespace = false
    @MacSetting("diff.wrap") private var wrap = true
    @MacSetting("diff.context") private var context = 3
    @MacSetting("diff.fontSize") private var fontSize: Int?
    @MacSetting("diff.accessibleColors") private var accessibleColors = false
    @MacSetting("diff.syntax") private var syntax = true
    @FocusState private var searching: Bool
    @State private var selected: Int?
    @State private var selectedLine: ComparisonSelection.Anchor?
    @State private var anchor: DiffAnchor?
    @State private var layout: DiffLayout?
    @State private var tooLarge = false
    @State private var missingLine = false
    @State private var page = 0..<0
    @State private var viewport = UUID()
    @State private var visible: ClosedRange<Int>?
    @State private var scroll: ScrollTarget?

    private struct ScrollTarget: Equatable {
        let id = UUID()
        let source: Int
        let center: Bool
    }

    private struct Query: Equatable {
        let context: Int
        let search: String
        let split: Bool
        let ignore: Bool
        let jump: UUID
    }

    private var size: CGFloat { fontSize.map { CGFloat($0) } ?? studio.codeSize }
    private var split: Bool { explicitSplit ?? (width >= 64 * size) }
    private var removal: Color { accessibleColors ? studio.colors.warning : studio.colors.bad }
    private var addition: Color { accessibleColors ? .blue : studio.colors.good }
    private var query: Query {
        Query(context: context, search: search, split: split, ignore: ignoreWhitespace, jump: navigation.id)
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView(.horizontal) {
                controls.frame(minWidth: max(width, 480 * studio.textScale))
            }.fixedSize(horizontal: false, vertical: true)
            Divider()
            if tooLarge {
                Text("This file is too large for previews or line comments. Each version can have up to 20,000 lines and 16 KiB per line.")
                    .foregroundColor(studio.muted).padding()
            } else if let layout, layout.diff.split == split, layout.diff.ignoreWhitespace == ignoreWhitespace {
                results(layout)
            } else {
                ProgressView("Comparing saved lines…").padding()
            }
            footer
        }
        .task(id: query) { await refresh(query) }
        .onChange(of: moveRequest) { if let request = $0 { move(request.delta) } }
        .onChange(of: width) { _ in restorePosition() }
        .onChange(of: wrap) { _ in restorePosition() }
        .onChange(of: size) { _ in restorePosition() }
        .sheet(item: $anchor) {
            DiffNote(path: path, anchor: $0, usedBytes: usedBytes, submit: onComment).desktopDialog()
                .onAppear { commentPresented(true) }
                .onDisappear { commentPresented(false) }
        }
    }

    private nonisolated static func prepare(_ query: Query, before: String, after: String, prior: DiffLayout?) async -> DiffLayout? {
        let reuse = prior?.diff.split == query.split && prior?.diff.ignoreWhitespace == query.ignore
        let existing = reuse ? prior?.diff : nil
        guard !Task.isCancelled, let diff = existing ?? FileDiff(before: before, after: after, split: query.split,
                                                                 ignoreWhitespace: query.ignore),
              !Task.isCancelled else { return nil }
        let expanded = reuse && prior?.context == query.context ? prior?.expanded ?? [] : []
        return DiffLayout(diff, context: query.context, query: query.search, expanded: expanded)
    }

    private func refresh(_ request: Query) async {
        let previous = layout
        let next = await Self.prepare(request, before: before, after: after, prior: previous)
        guard !Task.isCancelled, request == query else { return }
        tooLarge = next == nil
        guard var next else { layout = nil; return }
        let jump = reading.lastJump != navigation.id ? navigation.anchor : nil
        let destination = jump.flatMap(next.diff.sourceIndex)
        missingLine = jump != nil && destination == nil
        reading.lastJump = navigation.id
        let match = previous?.query != search ? next.matches.first : nil
        let prior = reading.positions[navigation.index]
        let position = prior.flatMap { next.diff.sourceIndex($0.anchor) }
        let source = destination ?? match ?? position ?? next.visible.first ?? 0
        let restoring = previous == nil || (previous?.context == context && previous?.query == search)
        if destination != nil || (restoring && prior?.folded == false && position == source) {
            next.reveal(source)
        }
        if let jump {
            selectedLine = destination == nil ? nil : jump
        } else if let match {
            selectedLine = next.diff.rows[match].anchor
        }
        selected = selectedLine.flatMap(next.diff.sourceIndex)
        layout = next
        show(source, in: next, center: destination != nil || match != nil)
    }

    private func restorePosition() {
        guard let layout, layout.diff.split == split, let visible, layout.visible.indices.contains(visible.lowerBound) else { return }
        show(layout.visible[visible.lowerBound], in: layout, center: false)
    }

    private func show(_ source: Int, in layout: DiffLayout, center: Bool) {
        let target = layout.page(containing: source)
        if page != target { visible = nil }
        page = target
        guard let index = layout.visible[target].last(where: { $0 <= source }) else { return }
        scroll = ScrollTarget(source: index, center: center)
    }

    private func jump(_ source: Int) {
        guard let layout, layout.diff.rows.indices.contains(source) else { return }
        selected = source
        selectedLine = layout.diff.rows[source].anchor
        show(source, in: layout, center: true)
    }

    private func move(_ delta: Int) {
        guard let layout, layout.query == search, !layout.targets.isEmpty else { return }
        let targets = layout.targets
        let first = visible?.lowerBound ?? page.lowerBound
        guard layout.visible.indices.contains(first) else { return }
        var start = layout.visible[first] - (delta > 0 ? 1 : 0)
        if let selected, let visible, layout.visible.indices.contains(visible.upperBound),
           selected >= layout.visible[first], selected <= layout.visible[visible.upperBound] {
            start = selected
        }
        if delta > 0 {
            if let target = targets.first(where: { $0 > start }) ?? targets.first { jump(target) }
        } else if let target = targets.last(where: { $0 < start }) ?? targets.last { jump(target) }
    }

    private var controls: some View {
        let targets = layout?.targets ?? []
        let position = selected.flatMap { targets.firstIndex(of: $0) }
        let unit = search.isEmpty ? (targets.count == 1 ? "change" : "changes") : (targets.count == 1 ? "match" : "matches")
        return HStack(spacing: studio.rowGap) {
            Picker("Layout", selection: $explicitSplit) {
                Text(split ? "Auto · Split" : "Auto · Inline").tag(nil as Bool?)
                Text("Inline").tag(false as Bool?)
                Text("Split").tag(true as Bool?)
            }.labelsHidden().fixedSize().accessibilityLabel("Comparison layout")
            Button { searching = true } label: { Image(systemName: "magnifyingglass") }
                .buttonStyle(.plain).desktopIcon("Find in file", help: "Find in file (⌘F)")
            TextField("Find in file", text: $search).frame(minWidth: 100).desktopFind($searching, priority: 2)
                .onSubmit { move(NSEvent.modifierFlags.contains(.shift) ? -1 : 1) }
                .onExitCommand { search = ""; searching = false }
            if !search.isEmpty {
                Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).desktopIcon("Clear search")
            }
            if tooLarge || layout == nil {
                Text(tooLarge ? "Unavailable" : "Comparing…").foregroundColor(studio.muted)
            } else {
                Text("\(position.map { String($0 + 1) + " / " } ?? "")\(targets.count) \(unit)")
                    .foregroundColor(studio.muted).monospacedDigit().fixedSize()
            }
            Group {
                Button { move(-1) } label: { Image(systemName: "chevron.up") }
                    .desktopIcon(search.isEmpty ? "Previous change" : "Previous match", help: "Previous (P or ⇧⌘G)")
                Button { move(1) } label: { Image(systemName: "chevron.down") }
                    .desktopIcon(search.isEmpty ? "Next change" : "Next match", help: "Next (N or ⌘G)")
            }.disabled(targets.isEmpty)
        }.font(studio.secondary).padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
            .background(studio.colors.canvas)
    }

    private var footer: some View {
        HStack(spacing: studio.gap) {
            if let layout, layout.visible.count > DiffLayout.pageSize {
                let count = (layout.visible.count - 1) / DiffLayout.pageSize + 1
                Button { show(layout.visible[page.lowerBound - DiffLayout.pageSize], in: layout, center: false) } label: {
                    Image(systemName: "chevron.left")
                }.disabled(page.lowerBound == 0).desktopIcon("Previous page")
                Text("Page \(page.lowerBound / DiffLayout.pageSize + 1) of \(count)").monospacedDigit().fixedSize()
                Button { show(layout.visible[page.upperBound], in: layout, center: false) } label: {
                    Image(systemName: "chevron.right")
                }.disabled(page.upperBound >= layout.visible.count).desktopIcon("Next page")
            }
            ScrollView(.horizontal) {
                Text("J/K files · N/P changes or matches · ⌘F find · ⌘G next · ⇧⌘G previous · Esc back")
                    .foregroundColor(studio.muted).fixedSize()
            }.fixedSize(horizontal: false, vertical: true)
            options
        }.font(studio.secondary).frame(minHeight: studio.row).padding(.horizontal, studio.gap)
            .background(studio.colors.canvas)
    }

    private var options: some View {
        Menu {
            Toggle("Wrap lines", isOn: $wrap)
            Toggle("Ignore whitespace", isOn: $ignoreWhitespace)
            Toggle("Colorblind-friendly colors", isOn: $accessibleColors)
            Toggle("Syntax highlighting", isOn: $syntax)
            Picker("Lines around each change", selection: $context) {
                ForEach([0, 3, 5, 10, 20], id: \.self) { Text("\($0) lines").tag($0) }
                Text("Show entire file").tag(-1)
            }
            Picker("Font size", selection: $fontSize) {
                Text("Use density default").tag(nil as Int?)
                ForEach([10, 11, 12, 13, 14, 16, 18, 20, 24], id: \.self) { Text("\($0) pt").tag($0 as Int?) }
            }
        } label: {
            Image(systemName: "slider.horizontal.3")
        }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Comparison settings")
    }

    @ViewBuilder private func results(_ layout: DiffLayout) -> some View {
        let diff = layout.diff
        HStack(spacing: studio.gap) {
            Text("+\(diff.additions)").foregroundColor(addition).accessibilityLabel("\(diff.additions) additions")
            Text("−\(diff.deletions)").foregroundColor(removal).accessibilityLabel("\(diff.deletions) deletions")
            if ignoreWhitespace { Text("Whitespace changes hidden").foregroundColor(studio.colors.warning) }
            Spacer()
            if canComment {
                Button("Add comment") {
                    let index = selected ?? layout.changes.first ?? 0
                    guard diff.rows.indices.contains(index) else { return }
                    let row = diff.rows[index]
                    if selectedLine?.side == .before, let line = row.before {
                        anchor = DiffAnchor(side: "before", line: line + 1, count: diff.before.count)
                    } else if let line = row.after {
                        anchor = DiffAnchor(side: "after", line: line + 1, count: diff.after.count)
                    } else if let line = row.before {
                        anchor = DiffAnchor(side: "before", line: line + 1, count: diff.before.count)
                    }
                }.desktopAction(.navigation).help("Choose a line number to comment on that side or a range.")
            }
        }.font(studio.secondary.monospacedDigit()).frame(minHeight: studio.row).padding(.horizontal, studio.gap)
        if diff.grouped {
            Text("Large or ambiguous edits are grouped. Counts include all lines shown as changed and may overstate the edits.")
                .font(studio.secondary).foregroundColor(studio.colors.warning).padding(.horizontal, studio.gap)
        }
        if missingLine {
            Text("That line is unavailable. Check the saved file and the comment range.")
                .font(studio.secondary).foregroundColor(studio.colors.warning)
        }
        if layout.changes.isEmpty {
            Text(diff.before.isEmpty && diff.after.isEmpty ? "No text in either version." :
                (ignoreWhitespace ? "No line changes with whitespace ignored." : "No text changes."))
                .foregroundColor(studio.muted).padding(studio.gap)
        }
        if split {
            HStack(spacing: 0) {
                Text("Before").frame(maxWidth: .infinity, alignment: .leading)
                Text("After").frame(maxWidth: .infinity, alignment: .leading)
            }.font(studio.secondary.weight(.semibold)).padding(.leading, studio.gap)
                .padding(.trailing, max(20, studio.row * 0.8)).padding(.vertical, studio.rowGap)
                .background(studio.colors.canvas)
        }
        HStack(spacing: 0) {
            codePage(layout)
            DiffOverview(layout: layout, visible: visible, addition: addition, removal: removal, move: move, jump: jump)
        }.background(studio.colors.paper)
    }

    private func codePage(_ layout: DiffLayout) -> some View {
        let currentPage = page
        return GeometryReader { geometry in
            ScrollViewReader { proxy in
                ScrollView(.vertical) {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(layout.visible[currentPage].enumerated()), id: \.element) { offset, index in
                            let position = currentPage.lowerBound + offset
                            sourceRow(layout, index, match: layout.hits.contains(position))
                                .id(index)
                                .background(GeometryReader { row in
                                    let rect = row.frame(in: .named(viewport))
                                    Color.clear.preference(key: DiffVisibleRows.self, value:
                                        DiffVisibleRows.intersection(rect, viewport: geometry.size, position: position))
                                })
                        }
                    }
                }
                .coordinateSpace(name: viewport)
                .onPreferenceChange(DiffVisibleRows.self) { range in
                    guard let range, page == currentPage, page.contains(range.lowerBound), page.contains(range.upperBound),
                          range != visible else { return }
                    visible = range
                    let first = layout.visible[range.lowerBound]
                    if let line = layout.diff.rows[first].anchor {
                        let folded = layout.sections[first] != nil && !layout.expanded.contains(first)
                        reading.positions[navigation.index] = .init(anchor: line, folded: folded)
                    }
                }
                .task(id: scroll) {
                    guard let target = scroll else { return }
                    await Task.yield()
                    guard !Task.isCancelled, target == scroll else { return }
                    proxy.scrollTo(target.source, anchor: target.center ? .center : .top)
                }
            }
        }
    }

    private func sourceRow(_ layout: DiffLayout, _ index: Int, match: Bool) -> some View {
        let section = layout.sections[index]
        let open = layout.expanded.contains(index)
        return VStack(alignment: .leading, spacing: 0) {
            if let section {
                HStack {
                    Button {
                        var revised = layout
                        revised.toggle(index)
                        self.layout = revised
                        show(index, in: revised, center: false)
                    } label: {
                        Label((open ? "Refold" : "Show") + " \(section.count) unchanged lines",
                              systemImage: open ? "chevron.up" : "arrow.up.and.down")
                    }.desktopAction(.navigation)
                    if !open {
                        Button("Show entire file") { context = -1 }.desktopAction(.navigation)
                    }
                }.font(studio.secondary).padding(.leading, studio.gap)
                    .frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading)
                    .background(studio.colors.soft)
            }
            if section == nil || open {
                if let title = layout.hunkTitle(at: index) {
                    Text(verbatim: title).font(studio.secondary.weight(.medium)).foregroundColor(studio.muted)
                        .padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(studio.colors.canvas).accessibilityAddTraits(.isHeader)
                }
                row(layout.diff, index, match: match)
                inlineNotes(layout.diff.rows[index])
            }
        }
    }

    @ViewBuilder private func inlineNotes(_ row: FileDiff.Row) -> some View {
        let attached = notes.filter { ($0.side == "before" ? row.before : row.after) == $0.start - 1 }
        ForEach(attached) { note in
            HStack(alignment: .top, spacing: studio.gap) {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    let range = note.start == note.end ? "line \(note.start)" : "lines \(note.start)–\(note.end)"
                    Label("Draft · \(note.side.capitalized) \(range)", systemImage: "text.bubble").font(studio.secondary.bold())
                    Text(verbatim: note.text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
                Button("Edit") { manage(note, false) }.desktopAction(.navigation)
                    .accessibilityLabel("Edit draft on " + note.location).disabled(!canComment)
                Button { manage(note, true) } label: { Image(systemName: "trash") }
                    .desktopAction(.destructive).disabled(!canComment).desktopIcon("Remove draft on " + note.location)
            }.padding(studio.gap).background(studio.colors.soft)
        }
    }

    private func row(_ diff: FileDiff, _ index: Int, match: Bool) -> some View {
        let row = diff.rows[index]
        return HStack(alignment: .top, spacing: 0) {
            if diff.split {
                cell(diff, row.before, nil, row.changed, partner: row.after, side: "before")
                Divider()
                cell(diff, nil, row.after, row.changed, partner: row.before, side: "after")
            } else {
                cell(diff, row.before, row.after, row.changed, partner: row.partner, side: nil)
            }
        }
        .font(.system(size: size, design: .monospaced))
        .fixedSize(horizontal: false, vertical: true)
        .background(match ? studio.colors.accent.opacity(0.15) : Color.clear)
        .overlay(Rectangle().stroke(selected == index ? studio.colors.selection : .clear, lineWidth: 2)
            .allowsHitTesting(false))
    }

    private func cell(_ diff: FileDiff, _ old: Int?, _ new: Int?, _ changed: Bool, partner: Int?, side: String?) -> some View {
        let line = new.map { diff.after[$0] } ?? old.map { diff.before[$0] }
        let color: Color = changed && line != nil ? (new == nil ? removal : addition) : studio.muted
        return HStack(alignment: .top, spacing: 0) {
            if side != "after" { number(old, count: diff.before.count, side: "before") }
            if side != "before" { number(new, count: diff.after.count, side: "after") }
            if let line {
                Text(changed ? (new == nil ? "−" : "+") : " ").bold().foregroundColor(color)
                    .padding(.horizontal, studio.rowGap)
                let other = changed ? partner.map { new == nil ? diff.after[$0].text : diff.before[$0].text } : nil
                let emphasis = other.flatMap { FileDiff.emphasis(line.text, comparedTo: $0) }
                let text = Self.highlight(line.text, syntax: syntax, studio: studio, emphasis: emphasis, color: color)
                let code = (text + Text(verbatim: line.ending).foregroundColor(studio.muted))
                    .textSelection(.enabled).fixedSize(horizontal: !wrap, vertical: true)
                if wrap {
                    code
                } else {
                    ScrollView(.horizontal, showsIndicators: false) { code }
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.trailing, studio.rowGap).padding(.vertical, studio.rowGap / 2)
        .frame(minWidth: 0, maxWidth: .infinity, minHeight: fontSize == nil ? studio.codeLineHeight : size + 4,
               maxHeight: .infinity, alignment: .topLeading)
        .background(line == nil ? studio.colors.soft : color.opacity(changed ? 0.12 : 0))
    }

    private func number(_ index: Int?, count: Int, side: String) -> some View {
        let label = index.map { "\(side.capitalized) line \($0 + 1) in \(path)" + (canComment ? " · Add draft comment" : "") } ?? ""
        let active = index.map { selectedLine?.line == $0 + 1 &&
            selectedLine?.side == (side == "before" ? .before : .after) } == true
        return Button {
            if let index { anchor = DiffAnchor(side: side, line: index + 1, count: count) }
        } label: {
            Text(verbatim: index.map { String($0 + 1) } ?? " ")
                .frame(width: size * CGFloat(max(2, String(count).count)) * 0.68 + 4, alignment: .trailing)
                .contentShape(Rectangle())
        }.buttonStyle(.plain).foregroundColor(active ? studio.colors.ink : studio.muted)
            .background(active ? studio.colors.selection : Color.clear)
            .accessibilityAddTraits(active ? .isSelected : [])
            .disabled(!canComment || index == nil).accessibilityHidden(index == nil)
            .accessibilityLabel(label).help(label)
    }

    private static let tokens = try? NSRegularExpression(pattern:
        #"(//.*|#.*)|("(?:\\.|[^"\\])*"|'[^']*')|\b(func|fn|var|let|const|if|else|return|class|struct|public|private|import|use|enum|case|switch|for|in|while|def|async|await|function|export|from|type|interface|new|throw|guard|try|self|true|false|null|nil|\d+)\b"#)

    static func highlight(_ line: String, syntax: Bool, studio: StudioStyle, emphasis: NSRange? = nil,
                          color: Color = .accentColor) -> Text {
        guard line.utf8.count <= 1024, syntax || emphasis != nil else { return Text(verbatim: line) }
        var result = AttributedString(line)
        let matches = syntax ? Self.tokens?.matches(in: line, range: NSRange(line.startIndex..., in: line)) : nil
        for token in matches ?? [] {
            guard let range = Range(token.range, in: result) else { continue }
            result[range].foregroundColor = token.range(at: 1).location != NSNotFound ? studio.muted :
                (token.range(at: 2).location != NSNotFound ? studio.colors.good : studio.colors.accent)
        }
        if let emphasis, let range = Range(emphasis, in: result) {
            result[range].backgroundColor = color.opacity(0.24)
            result[range].underlineStyle = Text.LineStyle(pattern: .solid, color: color)
        }
        return Text(result)
    }
}
