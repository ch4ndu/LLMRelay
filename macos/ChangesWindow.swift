import AppKit
import SwiftUI

struct ReviewNote: Identifiable {
    let id = UUID()
    let path, side: String
    let start, end: Int
    let text: String

    var location: String {
        let lines = start == end ? "line \(start)" : "lines \(start)–\(end)"
        return "\(path), \(side.capitalized), \(lines)"
    }

    var formatted: String {
        let range = start == end ? "\(start)" : "\(start)–\(end)"
        return "\(String(reflecting: path)) · \(side) \(range)\n\(text)"
    }
}

@MainActor
struct ChangeTarget {
    let key: [String]
    let request: J
    let title: String
    let main: Bool
    let single: Bool
    let resultID: String

    init?(_ context: DecisionContext) {
        guard context.exactSnapshot, context.identity != nil, !context.attempt.id.isEmpty,
              !context.single || context.boundResult else { return nil }
        resultID = context.run["result"].id
        key = context.key + [context.snapshot.id, context.attempt["candidate_hash"].text, resultID]
        request = ["task_id": context.task["id"], "attempt_id": context.attempt["id"],
                   "snapshot_id": context.snapshot["id"], "candidate_hash": context.attempt["candidate_hash"]]
        main = context.main
        single = context.single
        title = context.task["title"].text
    }

    func isCurrent(_ model: DesktopModel) -> Bool {
        guard !model.readOnly, model.identity?.instanceKey == key[0], model.identity?.incarnation == key[1],
              let task = model.state["tasks"].items.first(where: { $0["id"] == request["task_id"] }),
              task["project_id"].text == key[2] else { return false }
        let attempt = task["active_attempt"], result = task["workflow"]["run"]["result"]
        guard attempt["id"] == request["attempt_id"], attempt["candidate_hash"] == request["candidate_hash"],
              task["snapshots"].items.contains(where: {
                  $0["id"] == request["snapshot_id"] && $0["attempt_id"] == request["attempt_id"] &&
                  $0["manifest_hash"] == request["candidate_hash"] && ($0["complete"].flag || $0["complete"] == 1)
              }) else { return false }
        if single {
            return result.id == resultID && result["snapshot_id"] == request["snapshot_id"] &&
                result["candidate_hash"] == request["candidate_hash"] &&
                task["workflow"]["run"]["attempt_id"] == request["attempt_id"]
        }
        return attempt["accepted_snapshot_id"].text.isEmpty || attempt["accepted_snapshot_id"] == request["snapshot_id"]
    }
}

// Both windows use the same verification outcome for the exact saved result.
@MainActor
final class SavedComparison: ObservableObject {
    let target: ChangeTarget
    @Published private(set) var listing: J = .null
    @Published private(set) var error = ""
    @Published private(set) var loading = false
    @Published private(set) var unverified = Set<Int64>()

    private init(target: ChangeTarget) { self.target = target }

    static func review(_ target: ChangeTarget) -> SavedComparison {
        ChangesWindow.existing(target) ?? SavedComparison(target: target)
    }

    var files: [J] { listing["files"].items }
    var setupCount: Int { files.filter(\.unchangedSetup).count }
    var verified: Bool { !loading && !listing.isNull && error.isEmpty && unverified.isEmpty }
    var firstEdit: String? {
        guard verified else { return nil }
        return files.first { !$0.unchangedSetup }?["path"].text
    }
    var summary: String {
        guard error.isEmpty else { return "Comparison unavailable" }
        guard !listing.isNull else { return "Comparing saved files…" }
        let count = files.count - setupCount
        if setupCount == 0 { return count == 1 ? "1 changed file" : "\(count) changed files" }
        let edits = count == 1 ? "1 task change" : "\(count) task changes"
        return edits + " · " + (setupCount == 1 ? "1 unchanged setup file" : "\(setupCount) unchanged setup files")
    }

    func load(_ model: DesktopModel, retry: Bool = false) {
        guard !loading, target.isCurrent(model), retry || (listing.isNull && error.isEmpty) else { return }
        loading = true
        error = ""
        Task {
            defer { loading = false }
            do {
                let page = try await model.readChanges(target)
                guard listing.isNull || (listing["baseline"] == page["baseline"] && listing["files"] == page["files"])
                else { throw DesktopError.invalid }
                listing = page
                for item in files where unverified.contains(item.indexForDiff) {
                    _ = try await fetch(item, model: model)
                }
            } catch {
                self.error = Self.message(error)
            }
        }
    }

    func fetch(_ item: J, model: DesktopModel) async throws -> J {
        do {
            let result = try await model.readChanges(target, index: item.indexForDiff)
            try Task.checkCancellation()
            guard result["file"] == item, result["file"]["path"].text.utf8.elementsEqual(item["path"].text.utf8),
                  result["baseline"] == listing["baseline"] else { throw DesktopError.invalid }
            if unverified.contains(item.indexForDiff) { unverified.remove(item.indexForDiff) }
            return result
        } catch {
            if !Task.isCancelled { unverified.insert(item.indexForDiff) }
            throw error
        }
    }

    static func message(_ failure: Error) -> String {
        switch failure as? DesktopError {
        case .unsupported: return "Update the service to compare saved files, then reopen the ticket."
        case .refused, .invalid: return "The saved files could not be verified. Refresh the ticket and retry."
        default: return "Couldn’t verify the comparison. Check the service and retry."
        }
    }
}

extension DecisionContext {
    var lineNotes: [ReviewNote] {
        guard let target = ChangeTarget(self), target.isCurrent(model) else { return [] }
        return model.reviewNotes[target.key] ?? []
    }

    func feedbackWithNotes(_ feedback: String) -> String {
        ([feedback.trimmingCharacters(in: .whitespacesAndNewlines)] + lineNotes.map(\.formatted))
            .filter { !$0.isEmpty }.joined(separator: "\n\n")
    }
}

@MainActor
struct ViewChanges: View {
    let context: DecisionContext
    private let comparison: SavedComparison?

    init(context: DecisionContext) {
        self.context = context
        comparison = nil
    }

    init(context: DecisionContext, comparison: SavedComparison) {
        self.context = context
        self.comparison = comparison
    }

    var body: some View {
        if let target = ChangeTarget(context) {
            Button {
                guard context.current, context.targetMatches, target.isCurrent(context.model),
                      comparison == nil || comparison?.target.key == target.key else {
                    context.model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                ChangesWindow.show(model: context.model, comparison: comparison ?? .review(target))
            } label: {
                Label("View changes", systemImage: "macwindow.on.rectangle")
            }.desktopAction(.secondary).help("Open the saved comparison in a separate window.")
                .disabled(!target.isCurrent(context.model))
            if !target.isCurrent(context.model) { Text("Refresh to compare the current result.") }
        } else if !context.snapshot.isNull || context.reviewingResult {
            Text("Comparison unavailable. Refresh to check the saved result.").foregroundColor(.orange)
        }
    }
}

@MainActor
private final class ChangesWindow: NSObject, NSWindowDelegate {
    static private var open: [[String]: ChangesWindow] = [:]
    private let window: NSWindow
    private let key: [String]
    private let comparison: SavedComparison

    static func existing(_ target: ChangeTarget) -> SavedComparison? { open[target.key]?.comparison }

    static func show(model: DesktopModel, comparison: SavedComparison) {
        let target = comparison.target
        guard target.isCurrent(model) else { return }
        let controller = open[target.key] ?? ChangesWindow(model: model, comparison: comparison)
        open[target.key] = controller
        controller.window.makeKeyAndOrderFront(nil)
    }

    static func close(_ target: ChangeTarget) {
        open[target.key]?.window.close()
    }

    private init(model: DesktopModel, comparison: SavedComparison) {
        self.comparison = comparison
        let target = comparison.target
        key = target.key
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 790),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.title = "Changes — \(target.title)"
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.contentViewController = NSHostingController(rootView: ChangesView(model: model, comparison: comparison)
            .background(Color(nsColor: .windowBackgroundColor)))
        window.contentMinSize = NSSize(width: 860, height: 490)
        let screen = window.screen?.visibleFrame.size ?? NSSize(width: 1200, height: 800)
        window.setContentSize(NSSize(width: max(860, min(screen.width - 30, 1200)),
                                     height: max(490, min(screen.height - 70, 790))))
        window.center()
    }

    func windowWillClose(_ notification: Notification) {
        Self.open[key] = nil
    }
}

private struct ChangeFilter: Equatable {
    var path = ""
    var search = ""
    var includeSetup = false

    func candidates(_ files: [J]) -> [J] {
        let matches = files.filter { path.isEmpty || $0["path"].text.localizedCaseInsensitiveContains(path) }
        let edits = matches.filter { !$0.unchangedSetup }
        return includeSetup ? edits + matches.filter(\.unchangedSetup) : edits
    }

    func visible(_ files: [J], result: ChangeSearch?) -> [J] {
        if search.isEmpty { return candidates(files) }
        guard let result, result.filter == self else { return [] }
        return candidates(files).filter { result.indices.contains($0.indexForDiff) }
    }
}

private struct ChangeSearch {
    let filter: ChangeFilter
    var indices = Set<Int64>()
    var skipped: [Int64: String] = [:]
}

@MainActor
private struct ChangesView: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.colorSchemeContrast) private var contrast
    private var target: ChangeTarget { comparison.target }
    private var listing: J { comparison.listing }
    @State private var selected: Int64?
    @State private var content: J = .null
    @State private var fileError = ""
    @State private var showSkipped = false
    @State private var showFiles = true
    @State private var showDetails = false
    @State private var showNotes = false
    @State private var filter = ChangeFilter()
    @State private var query = ""
    @State private var result: ChangeSearch?

    private var notes: [ReviewNote] { model.reviewNotes[target.key] ?? [] }
    private var accent: Color {
        if contrast == .increased { return Color(nsColor: .controlAccentColor) }
        return colorScheme == .dark ? Color(red: 0.30, green: 0.80, blue: 0.55)
            : Color(red: 0.06, green: 0.42, blue: 0.27)
    }
    private var files: [J] { comparison.files }
    private var setupCount: Int { comparison.setupCount }
    private var searching: Bool { !filter.search.isEmpty && result?.filter != filter }
    private var visible: [J] { filter.visible(files, result: result) }
    private var file: J {
        let rows = visible
        return rows.first { $0["index"].number == selected } ?? rows.first ?? .null
    }
    private var commentBlock: String? {
        guard model.confirmation == nil, !model.busy, model.pending == nil else {
            return "Finish the current request before adding a draft."
        }
        guard let task = model.state["tasks"].items.first(where: { $0["id"] == target.request["task_id"] }),
              !task["archived"].flag && !["done", "cancelled"].contains(task["lifecycle"].text) else {
            return "This ticket is read-only."
        }
        let run = task["workflow"]["run"]
        let offered = target.single ? run["probe_admission_id"].isNull && run["available_actions"].items.contains("request_rework")
            : task["active_attempt"]["phase"] == "awaiting_human_review" && task["lifecycle"] == "awaiting_review"
        return offered ? nil : "Line drafts are available when you can request changes to this result."
    }

    var body: some View {
        if target.isCurrent(model) {
            VStack(spacing: 0) {
                HStack {
                    Button { showFiles.toggle() } label: { Image(systemName: "sidebar.left") }
                        .desktopIcon(showFiles ? "Hide changed files" : "Show changed files")
                    Text(comparison.summary).font(.headline)
                    Button { showDetails.toggle() } label: { Image(systemName: "questionmark.circle") }
                        .buttonStyle(.borderless).desktopIcon("About this comparison")
                        .popover(isPresented: $showDetails) { comparisonDetails }
                    Spacer()
                    if !notes.isEmpty {
                        Button("Draft comments (\(notes.count))") { showNotes.toggle() }.popover(isPresented: $showNotes) {
                            ReviewNotes(model: model, key: target.key)
                                .padding(16).frame(width: 420)
                        }
                    }
                }.padding(12)
                if let commentBlock {
                    Text(verbatim: commentBlock).font(.callout).foregroundColor(.secondary).padding(.bottom, 8)
                }
                if !comparison.unverified.isEmpty && comparison.error.isEmpty && fileError.isEmpty {
                    HStack {
                        Text("Some files couldn’t be verified. Retry before accepting this result.").foregroundColor(.orange)
                        Button("Retry verification") { comparison.load(model, retry: true) }.disabled(comparison.loading)
                    }.padding(.bottom, 8)
                }
                Divider()
                HSplitView {
                    if showFiles { sidebar.frame(minWidth: 196, idealWidth: 265, maxWidth: 420) }
                    detail.frame(minWidth: 550, maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .accentColor(accent)
            .onAppear { comparison.load(model) }
            .onChange(of: visible.map(\.indexForDiff)) { indices in
                if !indices.contains(where: { $0 == selected }) { selected = indices.first }
            }
            .onChange(of: comparison.loading) { loading in
                if !loading && comparison.error.isEmpty && !fileError.isEmpty {
                    Task { await loadFile() }
                }
            }
            .task(id: file["index"].number) { await loadFile() }
            .task(id: filter) { await search(filter) }
        } else {
            VStack(alignment: .leading, spacing: 12) {
                Text("Comparison unavailable").font(.headline)
                Text(model.readOnly ? "Reconnect to the service to check the saved files." :
                        "This result changed. Reopen View changes from the ticket to review the latest version.")
                if !notes.isEmpty && model.identity?.instanceKey == target.key[0] && model.identity?.incarnation == target.key[1] {
                    Text("These unsent drafts belong to the earlier result. Copy them before closing this window.")
                    ScrollView {
                        ForEach(notes) { note in
                            Text(verbatim: note.formatted).textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }.frame(maxHeight: 220)
                }
                Button("Close") { ChangesWindow.close(target) }.keyboardShortcut(.cancelAction)
            }.padding().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var comparisonDetails: some View {
        VStack(alignment: .leading, spacing: 8) {
            if listing.isNull {
                Text(comparison.error.isEmpty ? "Checking the saved result…" : "We couldn’t verify the saved comparison. The number of changes is unknown.")
            } else {
                Text("Search looks inside the files that match your filters.")
                if setupCount > 0 {
                    Text("Unchanged setup files already existed when work started. Include them to see the full Git comparison.")
                }
                Text(verbatim: "\(target.main ? "Starting snapshot" : "Base commit") \(listing["baseline"].text)\nResult \(target.request["candidate_hash"].text)")
                    .font(.caption.monospaced()).foregroundColor(.secondary).textSelection(.enabled)
            }
            Button("Close") { showDetails = false }.keyboardShortcut(.cancelAction)
        }.padding(14).frame(width: 320)
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 8) {
            if setupCount > 0 {
                Toggle("Include unchanged setup files", isOn: $filter.includeSetup)
                    .help("These files were present when work started. Include them to see the full Git comparison.")
            }
            TextField("Filter paths", text: $filter.path).disabled(listing.isNull)
            HStack {
                TextField("Find in listed files", text: $query)
                    .onSubmit { filter.search = query }
                    .onChange(of: query) { if $0 != filter.search { filter.search = "" } }
                Button { filter.search = query } label: { Image(systemName: "magnifyingglass") }
                    .desktopIcon("Search listed files", help: "Press Return to search both versions of the listed files.")
                    .disabled(query.isEmpty)
                DesktopHelp("Search", "Search checks both versions of files that match your filters. Binary files, large files and files that fail to load are skipped.")
            }.disabled(listing.isNull)
            if !filter.search.isEmpty {
                HStack {
                    Text(searching ? "Searching…" : (visible.count == 1 ? "1 matching file" : "\(visible.count) matching files"))
                    Spacer()
                    Button("Clear") { filter.search = ""; query = "" }.help("Clear file content search")
                }.font(.caption)
                if let result, result.filter == filter, !result.skipped.isEmpty {
                    Button("\(result.skipped.count) couldn’t be searched") { showSkipped = true }
                        .desktopAction(.navigation)
                        .popover(isPresented: $showSkipped) { skippedFiles(result) }
                }
            }
            List(visible, id: \.indexForDiff, selection: Binding(get: { file["index"].number }, set: { selected = $0 })) { item in
                HStack {
                    let status = item["status"].text
                    Text(status == "added" ? "A" : status == "deleted" ? "D" : "M")
                        .font(.callout.monospaced().bold()).foregroundColor(.secondary).help(status.capitalized)
                        .accessibilityLabel(status.capitalized)
                    VStack(alignment: .leading) {
                        Text(verbatim: item["path"].text).lineLimit(2).truncationMode(.middle)
                        if item.unchangedSetup {
                            Text("Unchanged setup file").font(.caption).foregroundColor(.secondary)
                        } else if item["setup"] == "review" {
                            Text("Review setup file").font(.caption).foregroundColor(.orange)
                        }
                    }
                }.help(item["path"].text).tag(item.indexForDiff)
            }.listStyle(.sidebar)
        }.padding(10)
    }

    private func skippedFiles(_ search: ChangeSearch) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Files skipped during search").font(.headline)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(files, id: \.indexForDiff) { item in
                        if let reason = search.skipped[item.indexForDiff] {
                            Text(verbatim: item["path"].text).textSelection(.enabled)
                            Text(verbatim: reason).foregroundColor(.secondary)
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 240)
            Button("Close") { showSkipped = false }.keyboardShortcut(.cancelAction)
        }.padding().frame(width: 360)
    }

    @ViewBuilder private var detail: some View {
        if !comparison.error.isEmpty || !fileError.isEmpty {
            VStack {
                Text("Comparison unavailable").font(.headline)
                Text(verbatim: comparison.error.isEmpty ? fileError : comparison.error)
                HStack {
                    Button(comparison.loading ? "Retrying…" : "Retry") {
                        comparison.load(model, retry: true)
                    }.desktopAction(.primary).disabled(comparison.loading)
                    Button("Back to saved files") {
                        let taskID = target.request["task_id"].text
                        if model.taskID != taskID || ![.inbox, .decisions].contains(model.page) {
                            let archived = model.state["tasks"].items.first { $0.id == taskID }?["archived"].flag == true
                            model.openOverview(archived ? .decisions : .inbox, revision: model.state["revision"].text,
                                               project: target.key[2], task: taskID)
                        }
                        if model.taskID == taskID && [.inbox, .decisions].contains(model.page) { ChangesWindow.close(target) }
                    }.disabled(model.busy || model.confirmation != nil)
                }
            }.padding()
        } else if listing.isNull {
            ProgressView("Comparing saved files…")
        } else if files.isEmpty {
            Text("No changes from the starting version.")
        } else if searching {
            ProgressView("Searching listed files…")
        } else if file.isNull {
            VStack {
                if setupCount == files.count && !filter.includeSetup {
                    Text("Only unchanged setup files differ from the base commit.")
                    Button("Show setup files") { filter.includeSetup = true }
                } else {
                    Text(result?.skipped.isEmpty == false && !filter.search.isEmpty
                         ? "No matches in the files we could search." : "No files match these filters.")
                    Button("Clear filters") { filter.path = ""; filter.search = ""; query = "" }
                }
            }
        } else {
            VStack(alignment: .leading, spacing: 0) {
                HStack {
                    Text(verbatim: file["path"].text).font(.headline).textSelection(.enabled)
                    Spacer()
                    Text(verbatim: file["status"].text.capitalized)
                    Text(verbatim: "\(mode("before")) → \(mode("after"))").font(.caption.monospaced())
                }.padding(12)
                Divider()
                if content["file"] == file {
                    bodyForFile(content["content"])
                } else {
                    ProgressView("Verifying file…").padding()
                }
                Spacer(minLength: 0)
            }
        }
    }

    private func mode(_ side: String) -> String {
        guard let mode = file[side + "_mode"].number else { return "—" }
        return (mode & 0o170000 == 0o120000 ? "Link " : "") + String(mode, radix: 8)
    }

    @ViewBuilder private func bodyForFile(_ value: J) -> some View {
        let before = value["before"].text, after = value["after"].text
        if value["kind"] == "binary" {
            Text("Binary or non-UTF-8 file. Text preview and line comments are unavailable.").padding()
        } else if value["kind"] == "too_large" {
            Text("This file exceeds the 512 KiB limit for text previews and line comments.").padding()
        } else if before.utf8.elementsEqual(after.utf8) {
            Text(before.isEmpty ? "Empty file. There are no lines to comment on." :
                    "File mode or type changed. The text is identical, so line comments are unavailable.").padding()
        } else {
            let item = file
            let path = file["path"].text
            DiffViewer(path: path, before: before, after: after, onComment: { side, start, end, text in
                guard target.isCurrent(model), commentBlock == nil, file == item, content["file"] == item,
                      comparison.error.isEmpty, fileError.isEmpty,
                      !comparison.unverified.contains(item.indexForDiff) else { return false }
                model.reviewNotes[target.key, default: []].append(
                    ReviewNote(path: path, side: side, start: start, end: end, text: text))
                showNotes = true
                return true
            }, initialSearch: filter.search, canComment: commentBlock == nil)
            .id([String(file.indexForDiff), filter.search])
        }
    }

    private func loadFile() async {
        content = .null
        fileError = ""
        let item = file
        guard !listing.isNull, !item.isNull else { return }
        do {
            let result = try await comparison.fetch(item, model: model)
            try Task.checkCancellation()
            if file == item { content = result }
        } catch { if !Task.isCancelled && file == item { fileError = SavedComparison.message(error) } }
    }

    private func search(_ scope: ChangeFilter) async {
        result = nil
        let term = scope.search
        guard !term.isEmpty else { return }
        var found = ChangeSearch(filter: scope)
        for item in scope.candidates(files) {
            do {
                try Task.checkCancellation()
                let value = try await comparison.fetch(item, model: model)["content"]
                try Task.checkCancellation()
                guard value["kind"] == "text" else {
                    found.skipped[item.indexForDiff] = value["kind"] == "too_large"
                        ? "Over the 512 KiB search limit." : "Binary or non-UTF-8 file."
                    continue
                }
                if value["before"].text.localizedCaseInsensitiveContains(term) ||
                    value["after"].text.localizedCaseInsensitiveContains(term) {
                    found.indices.insert(item.indexForDiff)
                }
            } catch {
                if Task.isCancelled { return }
                found.skipped[item.indexForDiff] = "Couldn’t verify the file. Check the service and retry."
            }
        }
        guard !Task.isCancelled, scope == filter else { return }
        result = found
    }
}

private extension J {
    var indexForDiff: Int64 { self["index"].number ?? -1 }
    var unchangedSetup: Bool {
        self["setup"] == "unchanged" && self["status"] == "added" &&
            self["before_mode"].isNull && self["after_mode"].number == 0o100644
    }
}

@MainActor
struct ReviewNotes: View {
    @ObservedObject var model: DesktopModel
    let key: [String]
    @State private var removing: ReviewNote?

    private var locked: Bool { model.readOnly || model.confirmation != nil || model.busy || model.pending != nil }

    var body: some View {
        let notes = model.reviewNotes[key] ?? []
        VStack(alignment: .leading, spacing: 6) {
            Text("Draft line comments").font(.headline)
            Text("Drafts go with your next request for changes to this result. Accepting the result won’t save them.")
                .font(.callout).foregroundColor(.secondary)
            if !notes.isEmpty {
                ScrollView {
                    ForEach(notes) { note in
                        HStack(alignment: .top) {
                            Text(verbatim: note.formatted).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                            Button { removing = note } label: {
                                Image(systemName: "trash")
                            }.disabled(locked)
                                .desktopIcon("Remove draft on " + note.location)
                        }.padding(.vertical, 4)
                    }
                }.frame(maxHeight: 180)
                if locked { Text("Finish the current request or reconnect before removing drafts.").font(.caption) }
            } else { Text("No draft comments remain.").foregroundColor(.secondary) }
        }
        .alert(item: $removing) { note in
            Alert(title: Text("Remove draft comment?"), message: Text(verbatim: note.location),
                  primaryButton: .cancel(Text("Keep draft")), secondaryButton: .destructive(Text("Remove")) {
                      guard !locked else { return }
                      model.reviewNotes[key]?.removeAll { $0.id == note.id }
                  })
        }
    }
}
