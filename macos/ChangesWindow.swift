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
    @State private var showNotes = false
    @State private var filter = ""
    @State private var query = ""
    @State private var activeSearch = ""
    @State private var searching = false
    @State private var matches = Set<Int64>()
    @State private var skipped = 0

    private var notes: [ReviewNote] { model.reviewNotes[target.key] ?? [] }
    private var files: [J] { listing["files"].items }
    private var file: J { files.first { $0["index"].number == selected } ?? .null }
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
                    Text("\(files.count) changed files").font(.headline)
                    if !listing.isNull {
                        Text(verbatim: "\(target.main ? "Starting snapshot" : "Base commit") \(listing["baseline"].text.prefix(10))  →  Result \(target.request["candidate_hash"].text.prefix(10))")
                            .font(.callout.monospaced()).foregroundColor(.secondary).textSelection(.enabled)
                    }
                    Spacer()
                    if canComment || !notes.isEmpty {
                        Button("Comments (\(notes.count))") { showNotes.toggle() }.popover(isPresented: $showNotes) {
                            ReviewNotes(model: model, key: target.key)
                                .padding(16).frame(width: 420)
                        }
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
            .task(id: selected) { await loadFile() }
            .task(id: activeSearch) { await search() }
        } else {
            Text("This result is no longer current. Reopen View changes from the ticket to review the latest version.")
                .padding().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Filter paths", text: $filter)
            HStack {
                TextField("Find across files", text: $query)
                    .onSubmit { activeSearch = query }
                Button { activeSearch = query } label: { Image(systemName: "magnifyingglass") }
                    .accessibilityLabel("Search all changed files").disabled(query.isEmpty || listing.isNull)
            }
            if !activeSearch.isEmpty {
                HStack {
                    Text(searching ? "Searching…" : "\(matches.count) files matched · \(skipped) skipped")
                    Spacer()
                    Button("Clear") { activeSearch = ""; query = "" }
                }.font(.caption)
            }
            let visible = files.filter {
                (filter.isEmpty || $0["path"].text.localizedCaseInsensitiveContains(filter)) &&
                    (activeSearch.isEmpty || matches.contains($0["index"].number ?? -1))
            }
            List(visible, id: \.indexForDiff, selection: $selected) { item in
                HStack {
                    let status = item["status"].text
                    Text(status == "added" ? "A" : status == "deleted" ? "D" : "M")
                        .font(.callout.monospaced().bold()).foregroundColor(.secondary).help(status.capitalized)
                    Text(verbatim: item["path"].text).lineLimit(2).truncationMode(.middle)
                }.help(item["path"].text).tag(item.indexForDiff)
            }.listStyle(.sidebar)
        }.padding(10)
    }

    @ViewBuilder private var detail: some View {
        if !error.isEmpty {
            VStack {
                Text(verbatim: error)
                Button("Reload comparison") { selected = nil; activeSearch = ""; listing = .null; retry += 1 }
            }.padding()
        } else if listing.isNull {
            ProgressView("Comparing saved files…")
        } else if files.isEmpty {
            Text("No changes from the starting version.")
        } else if file.isNull {
            Text("Choose a changed file.")
        } else {
            VStack(alignment: .leading, spacing: 0) {
                HStack {
                    Text(verbatim: file["path"].text).font(.headline).textSelection(.enabled)
                    Spacer()
                    Text(verbatim: file["status"].text.capitalized)
                    Text(verbatim: "\(mode("before")) → \(mode("after"))").font(.caption.monospaced())
                }.padding(12)
                Divider()
                if content["index"].number == selected {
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
            let path = file["path"].text
            DiffViewer(path: path, before: before, after: after, onComment: { side, start, end, text in
                guard target.isCurrent(model), canComment else { return }
                model.reviewNotes[target.key, default: []].append(
                    ReviewNote(path: path, side: side, start: start, end: end, text: text))
                showNotes = true
            }, initialSearch: activeSearch, canComment: canComment)
            .id([String(file.indexForDiff), activeSearch])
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
            selected = files.first?.indexForDiff
        } catch { if !Task.isCancelled { self.error = message(error) } }
    }

    private func fetch(_ item: J) async throws -> J {
        let result = try await model.readChanges(target, index: item.indexForDiff)
        guard result["file"] == item, result["baseline"] == listing["baseline"] else { throw DesktopError.invalid }
        return result
    }

    private func loadFile() async {
        content = .null
        guard let selected, !file.isNull else { return }
        error = ""
        do {
            let result = try await fetch(file)
            try Task.checkCancellation()
            if self.selected == selected { content = result }
        } catch { if !Task.isCancelled { self.error = message(error) } }
    }

    private func search() async {
        matches.removeAll()
        skipped = 0
        let term = activeSearch
        searching = !term.isEmpty
        guard searching else { return }
        for item in files {
            do {
                let value = try await fetch(item)["content"]
                try Task.checkCancellation()
                guard value["kind"] == "text" else { skipped += 1; continue }
                if value["before"].text.localizedCaseInsensitiveContains(term) ||
                    value["after"].text.localizedCaseInsensitiveContains(term) {
                    matches.insert(item.indexForDiff)
                    if matches.count == 1 { selected = item.indexForDiff }
                }
            } catch {
                if Task.isCancelled { return }
                skipped += 1
            }
        }
        searching = false
    }
}

private extension J {
    var indexForDiff: Int64 { self["index"].number ?? -1 }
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
