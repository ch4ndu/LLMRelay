import AppKit
import SwiftUI

struct ReviewNote: Identifiable {
    let id = UUID()
    let path, side: String
    let start, end: Int
    let text: String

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

    var body: some View {
        if let target = ChangeTarget(context) {
            Button {
                ChangesWindow.show(model: context.model, target: target)
            } label: {
                Label("View changes", systemImage: "macwindow.on.rectangle")
            }.disabled(!target.isCurrent(context.model))
        }
    }
}

@MainActor
private final class ChangesWindow: NSObject, NSWindowDelegate {
    static private var open: [[String]: ChangesWindow] = [:]
    private let window: NSWindow
    private let key: [String]

    static func show(model: DesktopModel, target: ChangeTarget) {
        guard target.isCurrent(model) else { return }
        let controller = open[target.key] ?? ChangesWindow(model: model, target: target)
        open[target.key] = controller
        controller.window.makeKeyAndOrderFront(nil)
    }

    static func close(_ target: ChangeTarget) {
        open[target.key]?.window.close()
    }

    private init(model: DesktopModel, target: ChangeTarget) {
        key = target.key
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 790),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.title = "Changes — \(target.title)"
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.contentViewController = NSHostingController(rootView: ChangesView(model: model, target: target)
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
        files.filter {
            (includeSetup || !$0.unchangedSetup) &&
                (path.isEmpty || $0["path"].text.localizedCaseInsensitiveContains(path))
        }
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
    var skipped = 0
}

@MainActor
private struct ChangesView: View {
    @ObservedObject var model: DesktopModel
    let target: ChangeTarget
    @State private var listing: J = .null
    @State private var selected: Int64?
    @State private var content: J = .null
    @State private var error = ""
    @State private var retry = 0
    @State private var showFiles = true
    @State private var showDetails = false
    @State private var showNotes = false
    @State private var filter = ChangeFilter()
    @State private var query = ""
    @State private var result: ChangeSearch?

    private var notes: [ReviewNote] { model.reviewNotes[target.key] ?? [] }
    private var files: [J] { listing["files"].items }
    private var setupCount: Int { files.filter(\.unchangedSetup).count }
    private var searching: Bool { !filter.search.isEmpty && result?.filter != filter }
    private var visible: [J] { filter.visible(files, result: result) }
    private var file: J {
        let rows = visible
        return rows.first { $0["index"].number == selected } ?? rows.first ?? .null
    }
    private var summary: String {
        guard !listing.isNull else { return error.isEmpty ? "Comparing files…" : "Comparison unavailable" }
        let count = files.count - setupCount
        if setupCount == 0 { return count == 1 ? "1 changed file" : "\(count) changed files" }
        let edits = count == 1 ? "1 task change" : "\(count) task changes"
        return edits + " · " + (setupCount == 1 ? "1 unchanged setup file" : "\(setupCount) unchanged setup files")
    }
    private var canComment: Bool {
        guard model.confirmation == nil, !model.busy, model.pending == nil,
              let task = model.state["tasks"].items.first(where: { $0["id"] == target.request["task_id"] }),
              !task["archived"].flag && !["done", "cancelled"].contains(task["lifecycle"].text) else { return false }
        let run = task["workflow"]["run"]
        return target.single ? run["probe_admission_id"].isNull && run["available_actions"].items.contains("request_rework")
            : task["active_attempt"]["phase"] == "awaiting_human_review"
    }

    var body: some View {
        if target.isCurrent(model) {
            VStack(spacing: 0) {
                HStack {
                    Button { showFiles.toggle() } label: { Image(systemName: "sidebar.left") }
                        .help("Show or hide changed files").accessibilityLabel("Toggle files")
                    Text(summary).font(.headline)
                    Button { showDetails.toggle() } label: { Image(systemName: "questionmark.circle") }
                        .buttonStyle(.plain).accessibilityLabel("About this comparison")
                        .popover(isPresented: $showDetails) { comparisonDetails }
                    Spacer()
                    if canComment || !notes.isEmpty {
                        Button("Comments (\(notes.count))") { showNotes.toggle() }.popover(isPresented: $showNotes) {
                            ReviewNotes(model: model, key: target.key)
                                .padding(16).frame(width: 420)
                        }.disabled(notes.isEmpty && (file.isNull || content["file"] != file))
                    } else {
                        Text("Read only").foregroundColor(.secondary)
                    }
                }.padding(12)
                Divider()
                HSplitView {
                    if showFiles { sidebar.frame(minWidth: 196, idealWidth: 265, maxWidth: 420) }
                    detail.frame(minWidth: 550, maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .task(id: retry) { await loadList() }
            .task(id: file["index"].number) { await loadFile() }
            .task(id: filter) { await search(filter) }
        } else {
            Text("This result is no longer current. Reopen View changes from the ticket to review the latest version.")
                .padding().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var comparisonDetails: some View {
        VStack(alignment: .leading, spacing: 8) {
            if listing.isNull {
                Text(error.isEmpty ? "Checking the saved result…" : "We couldn’t verify the saved comparison. The number of changes is unknown.")
            } else {
                Text("Search looks inside the files that match your filters.")
                if setupCount > 0 {
                    Text("Unchanged setup files already existed when work started. Include them to see the full Git comparison.")
                }
                Text(verbatim: "\(target.main ? "Starting snapshot" : "Base commit") \(listing["baseline"].text)\nResult \(target.request["candidate_hash"].text)")
                    .font(.caption.monospaced()).foregroundColor(.secondary).textSelection(.enabled)
            }
        }.padding(14).frame(width: 320)
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 8) {
            if setupCount > 0 {
                Toggle("Include unchanged setup files", isOn: $filter.includeSetup)
                    .help("These files were present when work started. Include them to see the full Git comparison.")
            }
            TextField("Filter paths", text: $filter.path)
            HStack {
                TextField("Find in listed files", text: $query)
                    .onSubmit { filter.search = query }
                    .onChange(of: query) { if $0 != filter.search { filter.search = "" } }
                Button { filter.search = query } label: { Image(systemName: "magnifyingglass") }
                    .accessibilityLabel("Search listed files").disabled(query.isEmpty)
            }.disabled(listing.isNull)
            if !filter.search.isEmpty {
                HStack {
                    Text(searching ? "Searching…" : "\(visible.count) matched · \(result?.skipped ?? 0) skipped")
                    Spacer()
                    Button("Clear") { filter.search = ""; query = "" }
                }.font(.caption)
            }
            List(visible, id: \.indexForDiff, selection: Binding(get: { file["index"].number }, set: { selected = $0 })) { item in
                HStack {
                    let status = item["status"].text
                    Text(status == "added" ? "A" : status == "deleted" ? "D" : "M")
                        .font(.callout.monospaced().bold()).foregroundColor(.secondary).help(status.capitalized)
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

    @ViewBuilder private var detail: some View {
        if !error.isEmpty {
            VStack {
                Text(verbatim: error)
                HStack {
                    Button("Reload comparison") {
                        selected = nil
                        result = nil
                        filter = ChangeFilter()
                        query = ""
                        listing = .null
                        retry += 1
                    }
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
                    Text((result?.skipped ?? 0) > 0 && !filter.search.isEmpty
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
            Text("Binary or non-UTF-8 content. A text comparison is unavailable.").padding()
        } else if value["kind"] == "too_large" {
            Text("This file exceeds the 512 KiB text preview limit.").padding()
        } else if before.utf8.elementsEqual(after.utf8) {
            Text(before.isEmpty ? "Empty file. See the status and mode above." : "File mode or type changed. Text is identical.").padding()
        } else {
            let item = file
            let path = file["path"].text
            DiffViewer(path: path, before: before, after: after, onComment: { side, start, end, text in
                guard target.isCurrent(model), canComment, file == item, content["file"] == item else { return false }
                model.reviewNotes[target.key, default: []].append(
                    ReviewNote(path: path, side: side, start: start, end: end, text: text))
                showNotes = true
                return true
            }, initialSearch: filter.search, canComment: canComment)
            .id([String(file.indexForDiff), filter.search])
        }
    }

    private func message(_ failure: Error) -> String {
        switch failure as? DesktopError {
        case .unsupported: return "This service cannot show saved changes. Update the service and reopen the ticket."
        case .refused: return "The saved comparison could not be verified. Refresh the ticket and check the saved files."
        default: return failure.localizedDescription
        }
    }

    private func loadList() async {
        error = ""
        do {
            let result = try await model.readChanges(target)
            try Task.checkCancellation()
            listing = result
            selected = visible.first?.indexForDiff
        } catch { if !Task.isCancelled { self.error = message(error) } }
    }

    private func fetch(_ item: J) async throws -> J {
        let result = try await model.readChanges(target, index: item.indexForDiff)
        guard result["file"] == item, result["baseline"] == listing["baseline"] else { throw DesktopError.invalid }
        return result
    }

    private func loadFile() async {
        content = .null
        let item = file
        guard !listing.isNull else { return }
        error = ""
        guard !item.isNull else { return }
        do {
            let result = try await fetch(item)
            try Task.checkCancellation()
            if file == item { content = result }
        } catch { if !Task.isCancelled && file == item { self.error = message(error) } }
    }

    private func search(_ scope: ChangeFilter) async {
        result = nil
        let term = scope.search
        guard !term.isEmpty else { return }
        var found = ChangeSearch(filter: scope)
        for item in scope.candidates(files) {
            do {
                try Task.checkCancellation()
                let value = try await fetch(item)["content"]
                try Task.checkCancellation()
                guard value["kind"] == "text" else { found.skipped += 1; continue }
                if value["before"].text.localizedCaseInsensitiveContains(term) ||
                    value["after"].text.localizedCaseInsensitiveContains(term) {
                    found.indices.insert(item.indexForDiff)
                }
            } catch {
                if Task.isCancelled { return }
                found.skipped += 1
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

struct ReviewNotes: View {
    @ObservedObject var model: DesktopModel
    let key: [String]

    var body: some View {
        let notes = model.reviewNotes[key] ?? []
        VStack(alignment: .leading, spacing: 6) {
            Text("Line comments").font(.headline)
            Text("These drafts accompany your next request for changes on this result. Review them in the ticket before sending.")
                .font(.callout).foregroundColor(.secondary)
            if !notes.isEmpty {
                ScrollView {
                    ForEach(notes) { note in
                        HStack(alignment: .top) {
                            Text(verbatim: note.formatted).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                            Button { model.reviewNotes[key]?.removeAll { $0.id == note.id } } label: {
                                Image(systemName: "trash")
                            }.disabled(model.confirmation != nil || model.busy || model.pending != nil)
                                .accessibilityLabel("Remove comment")
                        }.padding(.vertical, 4)
                    }
                }.frame(maxHeight: 180)
            }
        }
    }
}
