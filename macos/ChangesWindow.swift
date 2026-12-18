import AppKit
import Darwin
import SwiftUI
import UniformTypeIdentifiers

struct ReviewNote: Identifiable, Equatable {
    let id = UUID()
    let path, side: String
    let start, end: Int
    var text: String

    static let limit = 16_384

    static func payload(_ feedback: String, notes: [ReviewNote]) -> String {
        ([feedback.trimmingCharacters(in: .whitespacesAndNewlines)] + notes.map(\.formatted))
            .filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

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
    @Published var feedback = ""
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

    var unavailable: [J] { files.filter { !$0.unchangedSetup && $0["preview_kind"] != "text" } }

    var previewSummary: String {
        let total = files.count - setupCount
        let skipped = unavailable.count
        guard skipped > 0 else { return total == 0 ? "" : "\(total) available to preview" }
        let unknown = unavailable.filter { $0.previewIssue == nil }.count
        let counts = "\(total - skipped) previewable · \(skipped - unknown) unavailable"
        return unknown == 0 ? counts : counts + " · \(unknown) unknown"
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
}

@MainActor
struct PreviewStatus: View {
    @ObservedObject var comparison: SavedComparison
    @State private var showing = false

    var body: some View {
        if comparison.verified && !comparison.unavailable.isEmpty {
            HStack {
                Text(verbatim: comparison.previewSummary).foregroundColor(.orange)
                Button("Show files") { showing = true }.desktopAction(.navigation)
                    .popover(isPresented: $showing) {
                        VStack(alignment: .leading, spacing: 10) {
                            Text("Files without a confirmed preview").font(.headline)
                            Text("The saved files match the result. Accepting includes every change, even when a preview is unavailable.")
                            ScrollView {
                                LazyVStack(alignment: .leading, spacing: 10) {
                                    ForEach(comparison.unavailable, id: \.indexForDiff) { item in
                                        VStack(alignment: .leading) {
                                            Text(verbatim: item["path"].text).textSelection(.enabled)
                                            Text(verbatim: item.previewIssue ?? "Update the service to check preview availability.")
                                                .font(.callout).foregroundColor(.secondary)
                                        }
                                    }
                                }.frame(maxWidth: .infinity, alignment: .leading)
                            }.frame(maxHeight: 210)
                            Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
                        }.padding().frame(width: 395)
                    }
            }
        }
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
                Label(context.acceptedResult ? "View accepted changes" : "View changes", systemImage: "macwindow.on.rectangle")
            }.desktopAction(.secondary).help("Open the saved comparison in a separate window.")
                .disabled(!target.isCurrent(context.model))
            if !target.isCurrent(context.model) { Text("Refresh to compare the current result.") }
        } else if !context.snapshot.isNull || context.reviewingResult {
            Text("Comparison unavailable. Refresh to check the saved result.").foregroundColor(.orange)
        }
    }
}

enum AcceptedPatchFile: LocalizedError {
    case destination, write

    var errorDescription: String? {
        switch self {
        case .destination: return "Choose a new .patch file outside your projects and LLMRelay’s data folder."
        case .write: return "Couldn’t save the patch. Choose a writable folder and a new file name."
        }
    }
    static func saveOffMain(_ data: Data, to destination: URL, projectPaths: [String], dataDirectory: String) async throws {
        try save(data, to: destination, projectPaths: projectPaths, dataDirectory: dataDirectory)
    }

    static func save(_ data: Data, to destination: URL, projectPaths: [String], dataDirectory: String) throws {
        let name = destination.lastPathComponent
        guard destination.isFileURL, destination.pathExtension.lowercased() == "patch",
              !name.contains("/"), !name.contains("\0"), !data.isEmpty,
              !projectPaths.isEmpty, dataDirectory.hasPrefix("/") else { throw Self.destination }

        // Pin the chosen folder for validation, staging and exclusive publication.
        let parent = destination.deletingLastPathComponent()
        let folder = Darwin.open(parent.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard folder >= 0 else { throw Self.destination }
        defer { Darwin.close(folder) }
        var path = [CChar](repeating: 0, count: Int(MAXPATHLEN))
        guard fcntl(folder, F_GETPATH, &path) == 0 else { throw Self.destination }
        let actual = URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath()
        for root in projectPaths + [dataDirectory] {
            guard root.hasPrefix("/") else { throw Self.destination }
            let components = URL(fileURLWithPath: root).resolvingSymlinksInPath().pathComponents
            guard !actual.pathComponents.starts(with: components, by: {
                $0.caseInsensitiveCompare($1) == .orderedSame
            }) else { throw Self.destination }
        }

        try Task.checkCancellation()
        let temporary = ".llmrelay-" + UUID().uuidString
        let fd = openat(folder, temporary, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Self.write }
        defer {
            Darwin.close(fd)
            unlinkat(folder, temporary, 0)
        }
        try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: data)
        guard fsync(fd) == 0 else { throw Self.write }
        try Task.checkCancellation()
        guard renameatx_np(folder, temporary, folder, name, UInt32(RENAME_EXCL)) == 0 else {
            throw errno == EEXIST ? Self.destination : Self.write
        }
    }
}

@MainActor
struct AcceptedChanges: View {
    let context: DecisionContext

    var body: some View {
        if context.acceptedResult, let target = ChangeTarget(context) {
            AcceptedReceipt(context: context, target: target).id(target.key)
        }
    }
}

@MainActor
private struct AcceptedReceipt: View {
    let context: DecisionContext
    @StateObject private var comparison: SavedComparison
    @State private var destination: URL?
    @State private var status = ""
    @State private var unsupported: [J] = []
    @State private var saved: URL?

    init(context: DecisionContext, target: ChangeTarget) {
        self.context = context
        _comparison = StateObject(wrappedValue: SavedComparison.review(target))
    }

    private var model: DesktopModel { context.model }

    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                Text("Ticket complete · Accepted changes").font(.headline)
                Text(context.main ? "Work was done in your original folder. Acceptance didn’t publish it." :
                     "LLMRelay saved a separate copy. Accepting didn’t change your original folder.")
                Text(verbatim: comparison.summary).font(.callout).foregroundColor(.secondary)
                PreviewStatus(comparison: comparison)
                if !context.main && comparison.setupCount > 0 {
                    Text("The patch includes setup files added before the agent started. Choose Include unchanged setup files in the changes window to review them.")
                }
                HStack {
                    ViewChanges(context: context, comparison: comparison)
                    if !context.main {
                        Button(destination == nil ? "Save patch…" : "Saving…") { chooseDestination() }
                            .disabled(!comparison.verified || destination != nil || model.busy || model.readOnly || model.managedDataDirectory == nil)
                        DesktopHelp("Save patch", "Save the complete text change, including any setup files added since the starting commit. This does not apply or publish them. Apply the patch to a clean copy of the starting commit in your Git app. If another ticket depends on this work, open its Dependencies in Tickets and choose Record integration after merging.\n\nStarting commit \(context.attempt["base_revision"].text)")
                    }
                }
                if !context.main && model.managedDataDirectory == nil {
                    Text("Reconnect to the service to verify its storage folder before saving.").foregroundColor(.secondary)
                }
                if let saved {
                    Text(verbatim: "Patch saved to " + saved.path).textSelection(.enabled)
                    Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([saved]) }
                } else if !status.isEmpty {
                    Text(verbatim: status).foregroundColor(.orange)
                }
                if !unsupported.isEmpty {
                    DisclosureGroup("Files that can’t be saved (\(unsupported.count))") {
                        ForEach(Array(unsupported.enumerated()), id: \.offset) { _, file in
                            Text(verbatim: file["path"].text + " · " + issue(file["reason"].text))
                                .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                        }
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading).padding(6)
        }
        .onAppear { comparison.load(model) }
        .task(id: destination) {
            if let destination { await save(to: destination) }
        }
    }

    private func chooseDestination() {
        let panel = NSSavePanel()
        panel.title = "Save accepted changes"
        panel.message = "Choose a new .patch file outside your projects. Existing files won’t be replaced."
        panel.canCreateDirectories = false
        panel.nameFieldStringValue = "LLMRelay-" + String(context.attempt["candidate_hash"].text.prefix(8)) + ".patch"
        if let type = UTType(filenameExtension: "patch") { panel.allowedContentTypes = [type] }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        saved = nil
        status = ""
        unsupported = []
        destination = url
    }

    private func currentTarget() throws -> ChangeTarget {
        let fresh = DecisionContext(model, page: context.page)
        guard fresh.current, fresh.targetMatches, fresh.acceptedResult, !fresh.main, !model.busy,
              let target = ChangeTarget(fresh), target.key == comparison.target.key, target.isCurrent(model)
        else { throw DesktopError.stale }
        return target
    }

    private func save(to url: URL) async {
        defer { destination = nil }
        do {
            let target = try currentTarget()
            let response = try await model.acceptedPatch(target)
            try Task.checkCancellation()
            _ = try currentTarget()
            guard !context.attempt["base_revision"].text.isEmpty,
                  response["baseline"] == context.attempt["base_revision"] else { throw DesktopError.stale }
            if response["kind"] == "blocked" {
                unsupported = response["files"].items
                switch response["reason"].text {
                case "no_changes": status = "There are no changes to save."
                case "too_large": status = "This result is too large for a patch. Nothing was saved."
                default: status = "Some changes can’t be saved in a text patch. Nothing was saved."
                }
                return
            }
            guard response["kind"] == "patch", let bytes = Data(base64Encoded: response["patch_base64"].text),
                  let directory = model.managedDataDirectory else { throw DesktopError.invalid }
            guard response["file_count"].number == Int64(comparison.files.count) else { throw DesktopError.invalid }
            let projects = try model.state["projects"].items.flatMap { project -> [String] in
                let identity = project["repository_identity"].text
                guard identity.hasPrefix("git:/") else { throw DesktopError.invalid }
                let common = URL(fileURLWithPath: String(identity.dropFirst(4)))
                let root = common.lastPathComponent == ".git" ? common.deletingLastPathComponent() : common
                return [project["repository_path"].text, root.path, common.path]
            }
            try await AcceptedPatchFile.saveOffMain(bytes, to: url, projectPaths: projects, dataDirectory: directory)
            saved = url
        } catch is CancellationError where Task.isCancelled {
            return
        } catch DesktopError.unsupported {
            status = "Update the service to save an accepted patch. You can still view the changes."
        } catch is DesktopError, is CancellationError {
            status = "Couldn’t verify the accepted changes. Refresh the ticket and try again. Nothing was saved."
        } catch {
            status = (error as? AcceptedPatchFile ?? .write).localizedDescription
        }
    }

    private func issue(_ reason: String) -> String {
        switch reason {
        case "binary": return "Can’t be saved as text"
        case "link": return "Symbolic link"
        case "permissions": return "File permissions changed"
        case "too_large": return "File too large"
        case "unsafe_path": return "Unsupported file name"
        default: return "Unsupported change"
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
        if run["rework_unavailable_reason"] == "admission_inactive" {
            return "This writer is no longer active. Verify a writer in Providers for a follow-up ticket."
        }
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
                    UnsentReviewDrafts(model: model, excluding: target.key)
                    if !notes.isEmpty {
                        Button("Draft comments (\(notes.count))") { showNotes.toggle() }.popover(isPresented: $showNotes) {
                            ReviewNotes(model: model, comparison: comparison)
                                .padding(16).frame(width: 420)
                        }
                    }
                }.padding(12)
                PreviewStatus(comparison: comparison)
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
                    Text("Your comments stay with this result. Find them in Decisions until you quit.")
                    UnsentReviewDrafts(model: model)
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
                    if let change = permissionChange {
                        Text(verbatim: change).font(.callout)
                    }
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

    private var permissionChange: String? {
        let before = file["before_mode"].number, after = file["after_mode"].number
        guard before != after else { return nil }
        let wasLink = ((before ?? 0) & 0o170000) == 0o120000
        let isLink = ((after ?? 0) & 0o170000) == 0o120000
        if isLink != wasLink {
            if before == nil || after == nil { return "Symbolic link" }
            return isLink ? "Changed to a symbolic link" : "Changed to a regular file"
        }
        let wasExecutable = ((before ?? 0) & 0o111) != 0
        let isExecutable = ((after ?? 0) & 0o111) != 0
        if isExecutable != wasExecutable {
            if before == nil || after == nil { return "Executable" }
            return isExecutable ? "Made executable" : "No longer executable"
        }
        return before != nil && after != nil ? "File permissions changed" : nil
    }

    @ViewBuilder private func bodyForFile(_ value: J) -> some View {
        let before = value["before"].text, after = value["after"].text
        if value["kind"] == "binary" {
            Text("This file can’t be shown as text. Line comments are unavailable.").padding()
        } else if value["kind"] == "too_large" {
            Text("This file exceeds the 512 KiB limit for text previews and line comments.").padding()
        } else if before.utf8.elementsEqual(after.utf8) {
            Text(before.isEmpty ? "Empty file. There are no lines to comment on." :
                    "File mode or type changed. The text is identical, so line comments are unavailable.").padding()
        } else {
            let item = file
            let path = file["path"].text
            DiffViewer(path: path, before: before, after: after,
                       usedBytes: ReviewNote.payload(comparison.feedback, notes: notes).utf8.count, onComment: { note in
                guard target.isCurrent(model), commentBlock == nil, file == item, content["file"] == item,
                      comparison.error.isEmpty, fileError.isEmpty,
                      !comparison.unverified.contains(item.indexForDiff),
                      ReviewNote.payload(comparison.feedback, notes: notes + [note]).utf8.count <= ReviewNote.limit else { return false }
                model.reviewNotes[target.key, default: []].append(note)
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
    var previewIssue: String? {
        switch self["preview_kind"].text {
        case "binary": return "This file can’t be shown as text."
        case "too_large": return "This file exceeds the 512 KiB preview limit."
        case "line_limit": return "More than 20,000 lines or a line longer than 16 KiB."
        default: return nil
        }
    }
}

struct ReviewBudget: View {
    let bytes: Int

    var body: some View {
        if bytes > ReviewNote.limit {
            Text("Shorten your feedback or comments by \(bytes - ReviewNote.limit) bytes.")
                .font(.callout).foregroundColor(.orange).fixedSize(horizontal: false, vertical: true)
        } else if bytes > ReviewNote.limit * 3 / 4 {
            Text("\(ReviewNote.limit - bytes) bytes left for feedback and comments.")
                .font(.caption.monospacedDigit()).foregroundColor(.secondary)
        }
    }
}

struct CopyReviewText: View {
    let title, text: String
    @State private var copied = false

    var body: some View {
        Button(copied ? "Copied" : title) {
            NSPasteboard.general.clearContents()
            copied = NSPasteboard.general.setString(text, forType: .string)
        }.onChange(of: text) { _ in copied = false }
    }
}

@MainActor
struct UnsentReviewDrafts: View {
    @ObservedObject var model: DesktopModel
    var excluding: [String]? = nil
    @State private var showing = false
    @State private var discarding: DraftGroup?

    private struct DraftGroup: Identifiable {
        let id: [String]
        let notes: [ReviewNote]
    }

    private var groups: [DraftGroup] {
        guard let identity = model.identity else { return [] }
        return model.reviewNotes.compactMap { key, notes -> DraftGroup? in
            guard !notes.isEmpty, key != excluding, key.count == 8,
                  key[0] == identity.instanceKey, key[1] == identity.incarnation else { return nil }
            return DraftGroup(id: key, notes: notes)
        }.sorted { $0.id.lexicographicallyPrecedes($1.id) }
    }

    private var locked: Bool { model.confirmation != nil || model.busy || model.pending != nil }

    var body: some View {
        let drafts = groups
        if !drafts.isEmpty {
            Button("Unsent comments (\(drafts.reduce(0) { $0 + $1.notes.count }))") { showing = true }
                .popover(isPresented: $showing) {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Unsent line comments").font(.headline)
                        Text("Comments stay with their original result until you send or discard them. Quitting also discards them.")
                            .font(.callout).foregroundColor(.secondary)
                        ScrollView {
                            VStack(alignment: .leading, spacing: 10) {
                                ForEach(drafts) { draft in group(draft) }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }.frame(maxHeight: 300)
                        if locked { Text("Finish the current request before discarding comments.").font(.callout) }
                        Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
                    }.padding().frame(width: 440)
                    .alert(item: $discarding) { draft in
                        Alert(title: Text("Discard these unsent comments?"),
                              message: Text("You can’t undo this. Copy the comments first if you want to keep them."),
                              primaryButton: .cancel(Text("Keep comments")),
                              secondaryButton: .destructive(Text("Discard")) {
                                  guard !locked, groups.contains(where: { $0.id == draft.id && $0.notes == draft.notes }) else { return }
                                  model.reviewNotes[draft.id] = nil
                              })
                    }
                }
        }
    }

    @ViewBuilder private func group(_ draft: DraftGroup) -> some View {
        let key = draft.id
        let task = model.state["tasks"].items.first { $0.id == key[3] && $0["project_id"].text == key[2] }
        let project = model.state["projects"].items.first { $0.id == key[2] }
        let title = task?["title"].text ?? key[3]
        let result = key[7].isEmpty ? key[5] : key[7]
        let text = ReviewNote.payload("", notes: draft.notes)
        Divider()
        Text(verbatim: (project?["display_name"].text ?? key[2]) + " · " + title).font(.headline)
        if task?["active_attempt"].id != key[4] || task?["active_attempt"]["candidate_hash"].text != key[6] ||
            task?["workflow"]["run"]["result"].id != key[7] {
            Text("These comments belong to an earlier result. They won’t be sent with new work.")
                .font(.callout).foregroundColor(.secondary)
        }
        Text(verbatim: "Result " + result).font(.caption).textSelection(.enabled)
        Text(verbatim: text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        HStack {
            CopyReviewText(title: "Copy all", text: text)
            Button("Discard comments…") { discarding = draft }.disabled(locked)
        }
    }
}

@MainActor
struct ReviewNotes: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    @State private var removing: ReviewNote?
    @State private var editing: ReviewNote?
    @State private var edit = ""
    private var key: [String] { comparison.target.key }

    private var locked: Bool { model.readOnly || model.confirmation != nil || model.busy || model.pending != nil }

    var body: some View {
        let notes = model.reviewNotes[key] ?? []
        VStack(alignment: .leading, spacing: 6) {
            Text("Draft line comments").font(.headline)
            Text("Send feedback to share these comments with the agent. Accepting the result discards them.")
                .font(.callout).foregroundColor(.secondary)
            if let editing {
                editor(editing, notes: notes)
            } else if !notes.isEmpty {
                CopyReviewText(title: "Copy all", text: ReviewNote.payload("", notes: notes))
                ScrollView {
                    ForEach(notes) { note in
                        HStack(alignment: .top) {
                            Text(verbatim: note.formatted).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                            Button("Edit") { edit = note.text; editing = note }.disabled(locked)
                            Button { removing = note } label: {
                                Image(systemName: "trash")
                            }.disabled(locked)
                                .desktopIcon("Remove draft on " + note.location)
                        }.padding(.vertical, 4)
                    }
                }.frame(maxHeight: 180)
                if locked { Text("Finish the current request or reconnect before editing drafts.").font(.caption) }
            } else { Text("No draft comments remain.").foregroundColor(.secondary) }
        }
        .alert(item: $removing) { note in
            Alert(title: Text("Remove draft comment?"), message: Text(verbatim: note.location),
                  primaryButton: .cancel(Text("Keep draft")), secondaryButton: .destructive(Text("Remove")) {
                      guard !locked else { return }
                      model.reviewNotes[key]?.removeAll { $0 == note }
                  })
        }
    }

    @ViewBuilder private func editor(_ note: ReviewNote, notes: [ReviewNote]) -> some View {
        let text = edit.trimmingCharacters(in: .whitespacesAndNewlines)
        let revised = notes.map { item -> ReviewNote in
            var changed = item
            if item == note { changed.text = text }
            return changed
        }
        let bytes = ReviewNote.payload(comparison.feedback, notes: revised).utf8.count
        let stale = !notes.contains(note) || !comparison.target.isCurrent(model)
        Text(verbatim: note.location).font(.callout)
        TextEditor(text: $edit).frame(height: 90).accessibilityLabel("Edit draft comment")
        ReviewBudget(bytes: bytes)
        if stale { Text("This draft changed. Copy your edit before closing.").foregroundColor(.orange) }
        HStack {
            Button("Cancel") { editing = nil }.keyboardShortcut(.cancelAction)
            Button("Save edit") {
                guard !locked, comparison.target.isCurrent(model), model.reviewNotes[key] == notes,
                      notes.contains(note), !text.isEmpty, bytes <= ReviewNote.limit else { return }
                model.reviewNotes[key] = revised
                editing = nil
            }.desktopAction(.primary).disabled(locked || stale || text.isEmpty || bytes > ReviewNote.limit)
        }
    }
}
