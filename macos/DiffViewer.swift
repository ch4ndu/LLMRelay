import SwiftUI

// LF is a byte delimiter. Swift String equality would also treat differently
// encoded Unicode as equal, and Character splitting would miss CRLF.
private struct DiffLine {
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

private struct FileDiff {
    struct Row {
        let before: Int?
        let after: Int?
        let changed: Bool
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
        if split {
            for offset in 0..<max(old.count, new.count) {
                rows.append(Row(before: offset < old.count ? old.lowerBound + offset : nil,
                                after: offset < new.count ? new.lowerBound + offset : nil, changed: true))
            }
        } else {
            for i in old { rows.append(Row(before: i, after: nil, changed: true)) }
            for j in new { rows.append(Row(before: nil, after: j, changed: true)) }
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
                if let pivot = (j..<b).first(where: { before[mid].key == after[$0].key }) {
                    compare(i..<mid, j..<pivot, split: split, depth: depth + 1)
                    equal(mid, pivot)
                    compare((mid + 1)..<a, (pivot + 1)..<b, split: split, depth: depth + 1)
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

private struct DiffSelection {
    let visible: [Int]
    let matches: [Int]
    let changes: [Int]

    init(_ diff: FileDiff, context: Int, query: String) {
        var show = IndexSet()
        var matches = [Int](), changes = [Int]()
        for (index, row) in diff.rows.enumerated() {
            let found = !query.isEmpty && (row.before.map { diff.before[$0].text.localizedCaseInsensitiveContains(query) } == true ||
                                          row.after.map { diff.after[$0].text.localizedCaseInsensitiveContains(query) } == true)
            if found { matches.append(index) }
            if row.changed && (index == 0 || !diff.rows[index - 1].changed) { changes.append(index) }
            if context >= 0 && (row.changed || found) {
                show.insert(integersIn: max(0, index - context)..<min(diff.rows.count, index + context + 1))
            }
        }
        self.visible = context < 0 ? Array(diff.rows.indices) : Array(show)
        self.matches = matches
        self.changes = changes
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

struct DiffViewer: View {
    @Environment(\.studio) private var studio
    let path: String
    let before: String
    let after: String
    let usedBytes: Int
    let onComment: (ReviewNote) -> Bool
    var initialSearch: String = ""
    var canComment: Bool = true

    @AppStorage("diff.split") private var split = false
    @AppStorage("diff.ignoreWhitespace") private var ignoreWhitespace = false
    @AppStorage("diff.wrap") private var wrap = true
    @AppStorage("diff.context") private var context = 3
    @AppStorage("diff.fontSize") private var fontSize = 13
    @AppStorage("diff.accessibleColors") private var accessibleColors = false
    @AppStorage("diff.syntax") private var syntax = true
    @State private var search = ""
    @FocusState private var searching: Bool
    @State private var selected: Int?
    @State private var anchor: DiffAnchor?
    @State private var file: FileDiff?
    @State private var tooLarge = false
    @State private var selection: DiffSelection?

    private var removal: Color { accessibleColors ? studio.colors.warning : studio.colors.bad }
    private var addition: Color { accessibleColors ? .blue : studio.colors.good }

    var body: some View {
        ScrollViewReader { proxy in
            VStack(spacing: 0) {
                controls(proxy)
                Divider()
                if tooLarge {
                    Text("This file is too large for previews or line comments. Each version can have up to 20,000 lines and 16 KiB per line.")
                        .foregroundColor(studio.muted).padding()
                } else if let file, let selection, file.split == split, file.ignoreWhitespace == ignoreWhitespace {
                    results(file, selection)
                } else {
                    ProgressView("Comparing saved lines…").padding()
                }
            }
            .onAppear { search = initialSearch }
            .task(id: Query(context: context, search: search, split: split, ignore: ignoreWhitespace)) {
                let previous = file?.split == split && file?.ignoreWhitespace == ignoreWhitespace ? file : nil
                let (next, filter) = await Task.detached(priority: .userInitiated) { [before, after, split, ignoreWhitespace, context, search] in
                    let diff = previous ?? FileDiff(before: before, after: after, split: split, ignoreWhitespace: ignoreWhitespace)
                    return (diff, diff.map { DiffSelection($0, context: context, query: search) })
                }.value
                guard !Task.isCancelled else { return }
                tooLarge = next == nil
                file = next
                selection = filter
                selected = filter?.matches.first
                if let selected {
                    await Task.yield()
                    if !Task.isCancelled { proxy.scrollTo("line-\(selected)", anchor: .center) }
                }
            }
        }
        .sheet(item: $anchor) { DiffNote(path: path, anchor: $0, usedBytes: usedBytes, submit: onComment).desktopDialog() }
    }

    private struct Query: Equatable {
        let context: Int
        let search: String
        let split: Bool
        let ignore: Bool
    }

    private func controls(_ proxy: ScrollViewProxy) -> some View {
        let targets = search.isEmpty ? selection?.changes ?? [] : selection?.matches ?? []
        let position = selected.flatMap { targets.firstIndex(of: $0) }
        let unit = search.isEmpty ? (targets.count == 1 ? "change" : "changes") : (targets.count == 1 ? "match" : "matches")
        func move(_ delta: Int) {
            guard !targets.isEmpty else { return }
            let current = position ?? (delta > 0 ? -1 : 0)
            let target = targets[(current + delta + targets.count) % targets.count]
            selected = target
            proxy.scrollTo("line-\(target)", anchor: .center)
        }
        return HStack(spacing: 6) {
            Picker("Layout", selection: $split) {
                Text("Inline").tag(false)
                Text("Split").tag(true)
            }.pickerStyle(.segmented).labelsHidden().frame(width: 124)
            Button { searching = true } label: { Image(systemName: "magnifyingglass") }
                .buttonStyle(.plain).desktopIcon("Find in file", help: "Find in file (⌘F)")
            TextField("Find in file", text: $search).desktopFind($searching, priority: 2)
                .onSubmit { move(NSEvent.modifierFlags.contains(.shift) ? -1 : 1) }
            if !search.isEmpty {
                Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).desktopIcon("Clear search")
            }
            if tooLarge || selection == nil {
                Text(tooLarge ? "Unavailable" : "Comparing…").font(.caption).foregroundColor(studio.muted)
            } else {
                Text("\(position.map { String($0 + 1) + " / " } ?? "")\(targets.count) \(unit)")
                    .foregroundColor(studio.muted).font(.caption.monospacedDigit()).fixedSize()
            }
            Group {
                Button("Previous") { move(-1) }.desktopAction(.navigation)
                    .keyboardShortcut("g", modifiers: [.shift, .command])
                    .desktopIcon(search.isEmpty ? "Previous change" : "Previous match", help: "Previous (⇧⌘G)")
                Button("Next") { move(1) }.desktopAction(.navigation)
                    .keyboardShortcut("g")
                    .desktopIcon(search.isEmpty ? "Next change" : "Next match", help: "Next (⌘G)")
            }.disabled(targets.isEmpty)
            options
        }.padding(.horizontal, 10).padding(.vertical, studio.compact ? 1 : 3)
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
                Text("Entire file").tag(-1)
            }
            Picker("Font size", selection: $fontSize) {
                ForEach([10, 11, 12, 13, 14, 16, 18, 20, 24], id: \.self) { Text("\($0) pt").tag($0) }
            }
        } label: {
            Image(systemName: "slider.horizontal.3")
        }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Comparison settings")
    }

    @ViewBuilder private func results(_ diff: FileDiff, _ filter: DiffSelection) -> some View {
        HStack(spacing: 10) {
            Text("+\(diff.additions)").foregroundColor(addition)
            Text("−\(diff.deletions)").foregroundColor(removal)
            if ignoreWhitespace { Text("Whitespace changes hidden").foregroundColor(studio.colors.warning) }
            Spacer()
            if canComment {
                Text("Click a line number or").foregroundColor(studio.muted)
                Button("Add comment") {
                    let index = selected ?? filter.changes.first ?? 0
                    guard diff.rows.indices.contains(index) else { return }
                    let row = diff.rows[index]
                    if let line = row.after {
                        anchor = DiffAnchor(side: "after", line: line + 1, count: diff.after.count)
                    } else if let line = row.before {
                        anchor = DiffAnchor(side: "before", line: line + 1, count: diff.before.count)
                    }
                }.desktopAction(.navigation)
            }
        }.font(.callout.monospacedDigit()).frame(minHeight: studio.row).padding(.horizontal, 12)
        if diff.grouped {
            Text("Large edits are shown as whole replacements. Counts include all lines in those sections.")
                .font(.callout).foregroundColor(studio.colors.warning).padding(.horizontal, 12).padding(.bottom, 6)
        }
        if filter.changes.isEmpty {
            Text(diff.before.isEmpty && diff.after.isEmpty ? "No text in either version." :
                (ignoreWhitespace ? "No line changes with whitespace ignored." : "No text changes."))
                .foregroundColor(studio.muted).padding(10)
        }
        Divider()
        if split {
            HStack(spacing: 0) {
                Text("Before").frame(maxWidth: .infinity, alignment: .leading)
                Text("After").frame(maxWidth: .infinity, alignment: .leading)
            }.font(.callout.weight(.semibold)).padding(.horizontal, 12).padding(.vertical, 6)
                .background(studio.colors.canvas)
            Divider()
        }
        ScrollView(.vertical) {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(filter.visible.indices, id: \.self) { position in
                    let index = filter.visible[position]
                    let previous = position > 0 ? filter.visible[position - 1] : -1
                    if previous + 1 < index { folded(index - previous - 1) }
                    row(diff, index).id("line-\(index)")
                }
                if let last = filter.visible.last, last + 1 < diff.rows.count {
                    folded(diff.rows.count - last - 1)
                }
            }
        }.background(studio.colors.paper)
    }

    private func folded(_ count: Int) -> some View {
        Button { context = -1 } label: {
            Label(count == 1 ? "1 line hidden · Show entire file" : "\(count) lines hidden · Show entire file",
                  systemImage: "arrow.up.and.down")
                .padding(.leading, 14)
                .frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading)
                .background(studio.colors.soft)
        }.buttonStyle(.plain).foregroundColor(studio.colors.accent).font(.callout)
    }

    private func row(_ diff: FileDiff, _ index: Int) -> some View {
        let row = diff.rows[index]
        return HStack(alignment: .top, spacing: 0) {
            if split {
                cell(diff, row.before, nil, row.changed)
                Divider()
                cell(diff, nil, row.after, row.changed)
            } else {
                cell(diff, row.before, row.after, row.changed)
            }
        }
        .font(.system(size: CGFloat(fontSize), design: .monospaced))
        .overlay(Rectangle().stroke(selected == index ? Color.accentColor : .clear, lineWidth: 1)
            .allowsHitTesting(false))
    }

    private func cell(_ diff: FileDiff, _ old: Int?, _ new: Int?, _ changed: Bool) -> some View {
        let line = new.map { diff.after[$0] } ?? old.map { diff.before[$0] }
        let color: Color = changed && line != nil ? (new == nil ? removal : addition) : .secondary
        return HStack(alignment: .top, spacing: 0) {
            if !split || old != nil { number(old, count: diff.before.count, side: "before") }
            if !split || new != nil { number(new, count: diff.after.count, side: "after") }
            if let line {
                Text(changed ? (new == nil ? "−" : "+") : " ").bold().foregroundColor(color)
                    .padding(.horizontal, 7)
                let code = (highlight(line.text) + Text(verbatim: line.ending).foregroundColor(studio.muted))
                    .textSelection(.enabled).fixedSize(horizontal: !wrap, vertical: true)
                if wrap {
                    code
                } else {
                    ScrollView(.horizontal, showsIndicators: false) { code }
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.trailing, 5).padding(.vertical, studio.compact ? 2 : 4)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(color.opacity(changed && line != nil ? 0.12 : 0))
    }

    private func number(_ index: Int?, count: Int, side: String) -> some View {
        let label = index.map { "\(side.capitalized) line \($0 + 1) in \(path)" + (canComment ? " · Add draft comment" : "") } ?? ""
        return Button {
            if let index { anchor = DiffAnchor(side: side, line: index + 1, count: count) }
        } label: {
            Text(verbatim: index.map { String($0 + 1) } ?? " ")
                .frame(width: CGFloat(fontSize) * 3.4, alignment: .trailing)
                .contentShape(Rectangle())
        }.buttonStyle(.plain).foregroundColor(studio.muted)
            .disabled(!canComment || index == nil).accessibilityHidden(index == nil)
            .accessibilityLabel(label).help(label)
    }

    private static let tokens = try? NSRegularExpression(pattern:
        #"(//.*|#.*)|("(?:\\.|[^"\\])*"|'[^']*')|\b(func|fn|var|let|const|if|else|return|class|struct|public|private|import|use|enum|case|switch|for|in|while|def|async|await|function|export|from|type|interface|new|throw|guard|try|self|true|false|null|nil|\d+)\b"#)

    private func highlight(_ line: String) -> Text {
        guard syntax, line.utf8.count <= 1024, let tokens = Self.tokens else { return Text(verbatim: line) }
        var result = AttributedString(line)
        for token in tokens.matches(in: line, range: NSRange(line.startIndex..., in: line)) {
            guard let range = Range(token.range, in: result) else { continue }
            result[range].foregroundColor = token.range(at: 1).location != NSNotFound ? studio.muted :
                (token.range(at: 2).location != NSNotFound ? studio.colors.good : studio.colors.accent)
        }
        return Text(result)
    }
}
