import SwiftUI

enum ReviewFilter: String, CaseIterable {
    case all = "All files"
    case unviewed = "Unviewed"
    case notes = "With notes"
}

struct DiffDirectory: Identifiable {
    let id: Data
    var files: [J] = []

    static func groups(_ files: [J]) -> [DiffDirectory] {
        var groups = [DiffDirectory]()
        var positions = [Data: Int]()
        for item in files {
            let bytes = item["path"].text.utf8
            let directory = bytes.lastIndex(of: 47).map { Data(bytes[..<$0]) } ?? Data()
            if let index = positions[directory] {
                groups[index].files.append(item)
            } else {
                positions[directory] = groups.count
                groups.append(DiffDirectory(id: directory, files: [item]))
            }
        }
        return groups
    }
}

struct DiffNavigator<Filters: View>: View {
    @Environment(\.studio) private var studio
    let directories: [DiffDirectory]
    let selection: ComparisonSelection?
    let viewed: Set<Int64>
    let noteCounts: [Data: Int]
    let counts: [Int64: ReviewLineCounts]
    let select: (J) -> Void
    @ViewBuilder let filters: () -> Filters
    @State private var collapsed = Set<Data>()
    @FocusState private var focusedFile: Int64?

    var body: some View {
        let selectedGroup = directories.first { group in
            group.files.contains { $0.indexForDiff == selection?.index }
        }
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                    filters()
                    ForEach(directories) { directory in
                        heading(directory)
                        if !collapsed.contains(directory.id) {
                            ForEach(directory.files, id: \.indexForDiff) { item in
                                fileRow(item).id(item.indexForDiff)
                            }
                        }
                    }
                }
            }
            .task(id: selectedGroup == nil ? nil : selection) {
                guard let selection, let group = selectedGroup else { return }
                collapsed.remove(group.id)
                await Task.yield()
                if !Task.isCancelled { proxy.scrollTo(selection.index) }
            }
        }
    }

    private func heading(_ directory: DiffDirectory) -> some View {
        let closed = collapsed.contains(directory.id)
        let name = directory.id.isEmpty ? "Project root" : String(decoding: directory.id, as: UTF8.self)
        return Button {
            if closed { collapsed.remove(directory.id) } else { collapsed.insert(directory.id) }
        } label: {
            HStack(spacing: studio.rowGap) {
                Image(systemName: closed ? "chevron.right" : "chevron.down").accessibilityHidden(true)
                Text(verbatim: name).lineLimit(2).truncationMode(.middle)
                Spacer()
                Text("\(directory.files.count)").monospacedDigit()
            }
            .font(studio.secondary.bold()).frame(minHeight: studio.row).contentShape(Rectangle())
        }.buttonStyle(.plain).help(name)
            .accessibilityLabel(Text(verbatim: "\(name), \(directory.files.count) files"))
            .accessibilityValue(closed ? "Collapsed" : "Expanded")
    }

    private func fileRow(_ item: J) -> some View {
        let path = item["path"].text
        let index = item.indexForDiff
        let status = item["status"].text
        let selected = index == selection?.index
        let marked = viewed.contains(index)
        let noted = noteCounts[Data(path.utf8)] ?? 0
        let totals = counts[index]?.label ?? (item.previewIssue == nil ? "Lines not counted" : "No text preview")
        return Button { select(item) } label: {
            HStack(alignment: .top, spacing: studio.rowGap) {
                Image(systemName: status == "added" ? "plus.circle" : status == "deleted" ? "minus.circle" : "pencil.circle")
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 1) {
                    Text(verbatim: String(path.split(separator: "/").last ?? "")).font(studio.body.monospaced())
                        .lineLimit(2).truncationMode(.middle).accessibilityLabel(Text(verbatim: path))
                    Text(verbatim: status.capitalized + " · " + totals)
                        .foregroundColor(item.previewIssue == nil ? studio.muted : studio.colors.warning)
                    if item.unchangedSetup {
                        Text("Setup file already present")
                    } else if item["setup"] == "review" {
                        Text("Review setup file").bold()
                    }
                }
                Spacer(minLength: 0)
                if noted > 0 {
                    Label("\(noted)", systemImage: "text.bubble").accessibilityLabel("\(noted) draft comments")
                }
                if marked { Image(systemName: "checkmark.circle.fill").accessibilityLabel("Viewed") }
            }
            .font(studio.secondary.monospacedDigit()).padding(studio.rowGap)
            .frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading).contentShape(Rectangle())
            .background(selected ? studio.colors.soft : Color.clear, in: RoundedRectangle(cornerRadius: studio.radius))
        }
        .buttonStyle(.plain).help(path).accessibilityAddTraits(selected ? .isSelected : [])
        .focused($focusedFile, equals: index)
        .onMoveCommand { direction in
            guard focusedFile == index, direction == .up || direction == .down else { return }
            let rows = directories.filter { !collapsed.contains($0.id) }.flatMap(\.files)
            guard let current = rows.firstIndex(where: { $0.indexForDiff == index }) else { return }
            let next = current + (direction == .up ? -1 : 1)
            guard rows.indices.contains(next) else { return }
            select(rows[next])
            focusedFile = rows[next].indexForDiff
        }
    }
}
