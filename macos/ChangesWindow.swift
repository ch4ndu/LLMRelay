import AppKit
import SwiftUI
import UniformTypeIdentifiers

struct ReviewNote: Identifiable, Equatable {
    var id = UUID()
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
    let reviewScope: DesktopForm.Scope?

    init?(_ context: DecisionContext) {
        guard context.exactSnapshot, let identity = context.identity, !context.attempt.id.isEmpty,
              !context.single || context.boundResult else { return nil }
        resultID = context.run["result"].id
        reviewScope = DesktopForm.Scope.review(identity: identity, project: context.project, task: context.task)
        let publication = context.attempt["candidate_publication"]
        key = context.key + [context.snapshot.id, context.attempt["candidate_hash"].text, resultID,
                             publication.id, publication["completed_at"].text, publication["snapshot_id"].text,
                             context.project["repository_identity"].text, context.project["repository_path"].text,
                             context.project["base_revision"].text, reviewScope == nil ? "view" : "review"]
        request = ["task_id": context.task["id"], "attempt_id": context.attempt["id"],
                   "snapshot_id": context.snapshot["id"], "candidate_hash": context.attempt["candidate_hash"]]
        main = context.main
        single = context.single
        title = context.task["title"].text
    }

    func isCurrent(_ model: DesktopModel) -> Bool {
        guard !model.readOnly, let identity = model.identity, identity.instanceKey == key[0], identity.incarnation == key[1],
              let task = model.state["tasks"].items.first(where: { $0["id"] == request["task_id"] }),
              task["project_id"].text == key[2] else { return false }
        let attempt = task["active_attempt"], result = task["workflow"]["run"]["result"]
        if let reviewScope,
           reviewScope != DesktopForm.Scope.review(identity: identity, project: model.state.row("projects", key[2]), task: task) {
            return false
        }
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
    fileprivate let previous: String?
    @Published var editingFeedback = false
    @Published fileprivate(set) var commentSheetOpen = false
    @Published fileprivate var selectedFile: Int64?
    @Published private(set) var listing: J = .null
    @Published private(set) var error = ""
    @Published private(set) var loading = false
    @Published private(set) var unverified = Set<Int64>()

    fileprivate init(target: ChangeTarget, previous: String? = nil) {
        self.target = target
        self.previous = previous
    }

    // Task, review controls and the diff window must observe the same verified
    // listing and the same preview failures. Release it with the final view.
    private struct Reference { weak var value: SavedComparison? }
    private static var active: [[String]: Reference] = [:]

    static func review(_ target: ChangeTarget) -> SavedComparison {
        if let current = active[target.key]?.value { return current }
        active = active.filter { $0.value.value != nil }
        let comparison = SavedComparison(target: target)
        active[target.key] = Reference(value: comparison)
        return comparison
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
                let page = try await model.readChanges(target, previous: previous)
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
            let result = try await model.readChanges(target, index: item.indexForDiff, previous: previous)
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
        case .unsupported: return "Update the service to compare saved files, then reopen the task."
        case .refused, .invalid: return "Couldn’t match this result to the saved files. Check that the correct project folder is open, then try again."
        default: return "Couldn’t verify the comparison. Check the service and retry."
        }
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
                        }.padding().frame(width: 395).desktopDialog()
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

@MainActor
struct TaskChanges: View {
    let context: DecisionContext
    let compact: Bool
    @StateObject private var comparison: SavedComparison

    init(context: DecisionContext, target: ChangeTarget, compact: Bool) {
        self.context = context
        self.compact = compact
        _comparison = StateObject(wrappedValue: SavedComparison.review(target))
    }

    var body: some View {
        let files = comparison.files.filter { !$0.unchangedSetup }
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(comparison.summary).font(.headline)
                Spacer()
                ViewChanges(context: context, comparison: comparison)
            }
            if !comparison.error.isEmpty {
                Text(verbatim: comparison.error).foregroundColor(.orange)
                if !context.showsResultDecision {
                    Button("Check again") { comparison.load(context.model, retry: true) }.disabled(comparison.loading)
                }
            } else if !files.isEmpty {
                let added = files.filter { $0["status"] == "added" }.count
                let deleted = files.filter { $0["status"] == "deleted" }.count
                Text("\(added) added · \(files.count - added - deleted) modified · \(deleted) deleted")
                    .font(.callout).foregroundColor(.secondary)
                LazyVStack(spacing: 8) {
                    ForEach(files.prefix(compact ? 4 : files.count), id: \.indexForDiff) { item in
                        Divider()
                        Button {
                            guard context.current, context.targetMatches, comparison.target.isCurrent(context.model) else {
                                context.model.showError(DesktopError.stale.localizedDescription)
                                return
                            }
                            comparison.selectedFile = item.indexForDiff
                            ChangesWindow.show(model: context.model, comparison: comparison)
                        } label: {
                            HStack {
                                Text(verbatim: item["path"].text).font(.callout.monospaced()).lineLimit(1).truncationMode(.middle)
                                Spacer()
                                Text(verbatim: item["status"].text.capitalized).font(.caption).foregroundColor(.secondary)
                                Image(systemName: "chevron.right").font(.caption)
                            }.contentShape(Rectangle())
                        }.buttonStyle(.plain).help("Open saved comparison for " + item["path"].text)
                    }
                }
                if compact && files.count > 4 {
                    Button("All changed files") { context.model.ticketFilters.taskTab = .changes }.desktopAction(.navigation)
                }
            }
            if !compact {
                Text(context.main ? "Compared with the starting snapshot of your original folder." :
                    "Compared with the starting commit. Unchanged setup files are hidden.")
                    .font(.caption).foregroundColor(.secondary)
            }
        }.onAppear { comparison.load(context.model) }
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
    @State private var copying = false
    @State private var progress = ""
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
                Text(context.main ? "Accepted · Original folder" : "Accepted · Separate workspace").font(.headline)
                Text(context.main ? "Work was done in your original folder. Acceptance didn’t publish it." :
                     "AgentPane saved a separate copy. Accepting didn’t change your original folder.")
                Text(verbatim: comparison.summary).font(.callout).foregroundColor(.secondary)
                PreviewStatus(comparison: comparison)
                if !context.main && comparison.setupCount > 0 {
                    Text("The saved copy and patch include setup files. Turn on Include unchanged setup files to review them.")
                }
                HStack {
                    ViewChanges(context: context, comparison: comparison)
                    if !context.main {
                        let unavailable = destination != nil || model.busy || model.readOnly || model.managedDataDirectory == nil
                        Button("Save copy…") { chooseFolder() }.disabled(unavailable)
                        Button("Save patch…") { chooseDestination() }.disabled(unavailable || !comparison.verified)
                        DesktopHelp("Save accepted work", "Save copy creates a new folder with the entire accepted project in Files. Changes.json lists confirmed removals. If the comparison is unavailable, it marks missing files as unverified. Keep the copy private.\n\nSave patch works for text changes. Apply it to a clean copy of the starting commit in your Git app. Neither action changes your project. After merging, choose Record integration in a dependent task’s Dependencies.\n\nStarting commit \(context.attempt["base_revision"].text)")
                    }
                }
                if !context.main {
                    CheckoutDelivery(model: model, comparison: comparison)
                        .disabled(destination != nil || model.busy || model.readOnly)
                }
                if !context.main && model.managedDataDirectory == nil {
                    Text("Reconnect to the service to verify its storage folder before saving.").foregroundColor(.secondary)
                }
                if destination != nil {
                    HStack {
                        ProgressView().controlSize(.small)
                        Text(verbatim: progress)
                    }
                } else if let saved {
                    Text(verbatim: (copying ? "Project copy saved to " : "Patch saved to ") + saved.path).textSelection(.enabled)
                    Button("Show in Finder") {
                        NSWorkspace.shared.activateFileViewerSelecting([copying ? saved.appendingPathComponent("Files") : saved])
                    }
                } else if !status.isEmpty {
                    Text(verbatim: status).foregroundColor(.orange)
                }
                if !unsupported.isEmpty {
                    DisclosureGroup("Files that need Save copy (\(unsupported.count))") {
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

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.title = "Save a separate project copy"
        panel.message = "Choose a location outside your projects. The new folder includes all saved files, even unchanged ones. Keep it private."
        panel.prompt = "Save copy"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = false
        guard panel.runModal() == .OK, let folder = panel.url else { return }
        let hash = context.attempt["candidate_hash"].text.prefix(8)
        guard hash.count == 8, hash.allSatisfy(\.isHexDigit) else {
            status = "Refresh this task to confirm which result to save."
            return
        }
        beginSave(folder.appendingPathComponent("AgentPane-\(hash)", isDirectory: true), copy: true)
    }

    private func chooseDestination() {
        let panel = NSSavePanel()
        panel.title = "Save accepted changes"
        panel.message = "Choose a new .patch file outside your projects. Existing files won’t be replaced."
        panel.canCreateDirectories = false
        panel.nameFieldStringValue = "AgentPane-" + String(context.attempt["candidate_hash"].text.prefix(8)) + ".patch"
        if let type = UTType(filenameExtension: "patch") { panel.allowedContentTypes = [type] }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        beginSave(url, copy: false)
    }

    private func beginSave(_ url: URL, copy: Bool) {
        saved = nil
        status = ""
        unsupported = []
        copying = copy
        progress = copy ? "Checking the saved files…" : "Saving patch…"
        destination = url
    }

    private func currentTarget() throws -> ChangeTarget {
        let fresh = DecisionContext(model, page: context.page)
        guard fresh.current, fresh.targetMatches, fresh.acceptedResult, !fresh.main, !model.busy,
              let target = ChangeTarget(fresh), target.key == comparison.target.key, target.isCurrent(model)
        else { throw DesktopError.stale }
        return target
    }

    private func export(to url: URL) throws -> AcceptedExport {
        let projects = model.state["projects"].items
        guard let directory = model.managedDataDirectory, !projects.isEmpty else {
            throw DesktopError.invalid
        }
        let protected = try projects.flatMap { project -> [String] in
            let identity = project["repository_identity"].text
            guard identity.hasPrefix("git:/") else { throw DesktopError.invalid }
            let common = URL(fileURLWithPath: String(identity.dropFirst(4)))
            return common.lastPathComponent == ".git" ? [common.deletingLastPathComponent().path, common.path] : [common.path]
        }
        return AcceptedExport(url: url, protectedPaths: protected + [directory],
                              checkoutPaths: projects.map { $0["repository_path"].text })
    }

    private func save(to url: URL) async {
        defer { destination = nil }
        do {
            let target = try currentTarget()
            let baseline = context.attempt["base_revision"].text
            guard !baseline.isEmpty else { throw DesktopError.invalid }
            if copying {
                let output = try export(to: url)
                try await output.saveCopy(baseline: baseline, hash: target.request["candidate_hash"].text,
                                          changes: comparison.verified ? comparison.files : nil) { index in
                    _ = try currentTarget()
                    let page = try await model.acceptedFiles(target, index: index)
                    _ = try currentTarget()
                    progress = "Saving copy · \(index + Int64(page["entries"].items.count)) of \(page["entry_count"].number ?? 0)"
                    return page
                } verify: {
                    _ = try currentTarget()
                    guard try export(to: url) == output else { throw DesktopError.stale }
                }
                saved = url
                return
            }
            let response = try await model.acceptedPatch(target)
            try Task.checkCancellation()
            _ = try currentTarget()
            guard response["baseline"].text == baseline else { throw DesktopError.stale }
            if response["kind"] == "blocked" {
                unsupported = response["files"].items
                switch response["reason"].text {
                case "no_changes": status = "There are no changes to save."
                case "too_large": status = "This result is too large for a patch. Choose Save copy to get all the files."
                default: status = "This result needs more than a text patch. Choose Save copy to get all the files."
                }
                return
            }
            guard response["kind"] == "patch", let bytes = Data(base64Encoded: response["patch_base64"].text),
                  response["file_count"].number == Int64(comparison.files.count) else { throw DesktopError.invalid }
            let output = try export(to: url)
            try await output.savePatch(bytes)
            saved = url
        } catch is CancellationError where Task.isCancelled {
            return
        } catch DesktopError.unsupported {
            status = "Update the service to save these files. You can still view the changes."
        } catch is DesktopError, is CancellationError {
            status = "Couldn’t verify the accepted changes. Refresh the task and try again. Nothing was saved."
        } catch {
            status = (error as? AcceptedExport.Failure ?? .write).localizedDescription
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
final class ChangesWindow: NSObject, NSWindowDelegate {
    static private var open: [[String]: ChangesWindow] = [:]
    private let window: NSWindow
    private let key: [String]
    private let comparison: SavedComparison

    static var editing: NSWindow? {
        open.values.first(where: { $0.window.attachedSheet != nil })?.window
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { sender.attachedSheet == nil }
    func windowWillBeginSheet(_ notification: Notification) { comparison.commentSheetOpen = true }
    func windowDidEndSheet(_ notification: Notification) { comparison.commentSheetOpen = false }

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
        window.contentViewController = NSHostingController(rootView: ComparisonRange(model: model, original: comparison)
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

// Only the original comparison participates in review, acceptance and delivery.
@MainActor
private struct ComparisonRange: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var original: SavedComparison
    @State private var history: SavedComparison?

    var body: some View {
        let previous = original.listing["review_snapshot_id"].text
        let selected = history?.previous == previous ? history ?? original : original
        VStack(spacing: 0) {
            if !previous.isEmpty && original.target.isCurrent(model) {
                Picker("Compare changes", selection: Binding(
                    get: { selected.previous != nil },
                    set: { history = $0 ? SavedComparison(target: original.target, previous: previous) : nil }
                )) {
                    Text("All changes").tag(false)
                    Text("Since last review").tag(true)
                }.labelsHidden().pickerStyle(.segmented).frame(width: 300).padding(.top, 12)
                    .help("Compare the latest result with the version you last sent back for changes.")
            }
            ChangesView(model: model, comparison: selected).id(ObjectIdentifier(selected))
        }
        .onChange(of: original.selectedFile) { if $0 != nil { history = nil } }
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

    private var review: ReviewDraft { model.review(for: target) }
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
        if comparison.previous != nil {
            return "Compared with the result you sent back. Choose All changes to review feedback and add comments."
        }
        guard model.confirmation == nil, !model.busy, model.pending == nil else {
            return "Finish the current request before adding a draft."
        }
        guard let task = model.state["tasks"].items.first(where: { $0["id"] == target.request["task_id"] }),
              !task["archived"].flag && !["done", "cancelled"].contains(task["lifecycle"].text) else {
            return "This task is read-only."
        }
        let run = task["workflow"]["run"]
        let offered = target.single ? run["probe_admission_id"].isNull &&
            (run["available_actions"].items.contains("request_rework") || run["rework_unavailable_reason"] == "admission_inactive")
            : task["active_attempt"]["phase"] == "awaiting_human_review" && task["lifecycle"] == "awaiting_review"
        return offered ? model.reviewIssue(target) : "Line drafts are available when you can request changes to this result."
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
                        .popover(isPresented: $showDetails) { comparisonDetails.desktopDialog() }
                    Spacer()
                    UnsentReviewDrafts(model: model, excluding: target.reviewScope)
                    if comparison.previous == nil && !review.text.isEmpty {
                        Button(review.title) { showNotes.toggle() }
                            .disabled(model.confirmation != nil || model.busy)
                            .sheet(isPresented: $showNotes) {
                                ReviewNotes(model: model, comparison: comparison, returnToTask: reviewFeedback)
                                    .padding(16).frame(width: 420)
                            }
                    }
                }.padding(12)
                PreviewStatus(comparison: comparison)
                if comparison.previous == nil {
                    ReviewSaveStatus(model: model, target: target).font(.callout)
                }
                if let commentBlock {
                    Text(verbatim: commentBlock).font(.callout).foregroundColor(.secondary).padding(.bottom, 8)
                }
                if !comparison.unverified.isEmpty && comparison.error.isEmpty && fileError.isEmpty {
                    HStack {
                        Text(comparison.previous == nil ? "Some files couldn’t be verified. Retry before accepting this result."
                             : "Some files couldn’t be compared with the last review.").foregroundColor(.orange)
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
            .onAppear {
                comparison.load(model)
                showSelectedFile()
            }
            .onChange(of: comparison.selectedFile) { _ in showSelectedFile() }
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
                        "This result changed. Reopen View changes from the task to review the latest version.")
                if !review.text.isEmpty {
                    Text("Your feedback stays with the original result. Find it in Decisions.")
                    UnsentReviewDrafts(model: model)
                }
                Button("Close") { ChangesWindow.close(target) }.keyboardShortcut(.cancelAction)
            }.padding().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func showSelectedFile() {
        guard let index = comparison.selectedFile,
              files.contains(where: { $0.indexForDiff == index }) else { return }
        filter = ChangeFilter()
        query = ""
        selected = index
        comparison.selectedFile = nil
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
                let source = comparison.previous != nil ? "Last review" : (target.main ? "Starting snapshot" : "Base commit")
                Text(verbatim: "\(source) \(listing["baseline"].text)\nResult \(target.request["candidate_hash"].text)")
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
            TextField("Filter paths", text: $filter.path).desktopFind().disabled(listing.isNull)
            HStack {
                TextField("Find in listed files", text: $query).desktopFind(priority: 1)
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
                        .popover(isPresented: $showSkipped) { skippedFiles(result).desktopDialog() }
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

    private func reviewFeedback() {
        guard target.isCurrent(model), model.confirmation == nil, model.pending == nil, !model.busy else { return }
        showNotes = false
        let task = target.request["task_id"].text
        if model.taskID != task || ![.inbox, .decisions].contains(model.page) ||
            !DecisionContext(model, page: model.page).showsResultDecision {
            model.openOverview(.decisions, revision: model.state["revision"].text, project: target.key[2], task: task)
        }
        if let workspace = NSApp.windows.first(where: { $0.identifier?.rawValue == "AgentPaneWorkspace" }) {
            if workspace.isMiniaturized { workspace.deminiaturize(nil) }
            workspace.makeKeyAndOrderFront(nil)
        }
        guard model.taskID == task, [.inbox, .decisions].contains(model.page) else { return }
        let context = DecisionContext(model, page: model.page)
        if context.showsResultDecision, context.targetMatches, commentBlock == nil, ChangeTarget(context)?.key == target.key {
            comparison.editingFeedback = true
        }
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
            Text(comparison.previous == nil ? "No changes from the starting version." : "No files changed since your last review.")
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
                       usedBytes: review.text.utf8.count, onComment: { note in
                guard target.isCurrent(model), commentBlock == nil, file == item, content["file"] == item,
                      comparison.error.isEmpty, fileError.isEmpty,
                      !comparison.unverified.contains(item.indexForDiff),
                      ReviewNote.payload(review.feedback, notes: review.notes + [note]).utf8.count <= ReviewNote.limit,
                      model.updateReview(target, { $0.notes.append(note) }) else { return false }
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
    var excluding: DesktopForm.Scope?
    var taskID: String?
    @State private var showing = false

    private var locked: Bool { model.confirmation != nil || model.busy || model.pending != nil }

    var body: some View {
        let drafts = model.reviewForms.filter { form in
            (taskID == nil || taskID == form.scope.taskID) &&
                (excluding.map { !form.scope.sameReview(as: $0) } ?? true)
        }
        if !drafts.isEmpty {
            let label = taskID == nil ? "Saved feedback" : "Earlier feedback"
            Button("\(label) (\(drafts.count))") { showing = true }
                .popover(isPresented: $showing) {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Saved feedback").font(.headline)
                        Text("Feedback stays on this Mac with its original result. Open the task to finish a current review.")
                            .font(.callout).foregroundColor(.secondary)
                        ScrollView {
                            VStack(alignment: .leading, spacing: 10) {
                                ForEach(drafts) { form in group(form) }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }.frame(maxHeight: 300)
                        if locked { Text("Finish the current request before discarding feedback.").font(.callout) }
                        Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
                    }.padding().frame(width: 440).desktopDialog()
                }
        }
    }

    @ViewBuilder private func group(_ form: DesktopForm) -> some View {
        let scope = form.scope
        let task = model.state.row("tasks", scope.taskID)
        let project = model.state.row("projects", scope.projectID)
        let text = ReviewDraft(form.fields)?.text ?? ""
        let status = model.formStatus(form)
        Divider()
        Text(verbatim: (project.isNull ? scope.projectID : project["display_name"].text) + " · " +
            (task.isNull ? scope.taskID : task["title"].text)).font(.headline)
        switch status {
        case .stale:
            Text("Outdated feedback. These comments belong to an earlier result and won’t transfer to a new one.")
                .foregroundColor(.orange)
        case .uncertain:
            Text("Delivery unknown. Check the request and task history before repeating it.").foregroundColor(.orange)
        case .failed: Text("Couldn’t save these edits. Copy them before leaving.").foregroundColor(.red)
        case .saving: Text("Saving…")
        default: EmptyView()
        }
        Text(verbatim: "Result " + (scope.reviewedResult?.result ?? "")).font(.caption).textSelection(.enabled)
        Text(verbatim: text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
        HStack {
            CopyReviewText(title: "Copy all", text: text)
            if status == .saved {
                Button("Open task") {
                    showing = false
                    model.openOverview(.decisions, revision: model.state["revision"].text,
                                       project: scope.projectID, task: scope.taskID)
                }.disabled(locked || model.readOnly)
            }
            Button("Discard feedback…") { _ = model.discardForm(form) }.disabled(locked)
        }
    }
}

@MainActor
struct ReviewNotes: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    var returnToTask: (() -> Void)? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var removing: ReviewNote?
    @State private var editing: ReviewNote?
    @State private var edit = ""
    private var target: ChangeTarget { comparison.target }
    private var locked: Bool {
        !target.isCurrent(model) || model.confirmation != nil || model.busy || model.pending != nil || model.reviewIssue(target) != nil
    }

    var body: some View {
        let review = model.review(for: target)
        let notes = review.notes
        let text = review.text
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Review feedback").font(.headline)
                Spacer()
                if editing == nil {
                    Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                }
            }
            ReviewSaveStatus(model: model, target: target)
            Text("Open the task to review your comments. Sending feedback can start a run and use credits.")
                .font(.callout).foregroundColor(.secondary)
            if let editing {
                editor(editing, notes: notes)
            } else if !text.isEmpty {
                HStack {
                    CopyReviewText(title: "Copy all", text: text)
                    if let returnToTask {
                        Spacer()
                        Button("Open task feedback") {
                            dismiss()
                            returnToTask()
                        }.desktopAction(.primary).disabled(locked)
                    }
                }
                ScrollView {
                    if !review.feedback.isEmpty {
                        Text(verbatim: review.feedback).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Divider()
                    }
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
            } else { Text("No unsent feedback remains.").foregroundColor(.secondary) }
        }
        .desktopDialog()
        .interactiveDismissDisabled(editing != nil)
        .alert(item: $removing) { note in
            Alert(title: Text("Remove draft comment?"), message: Text(verbatim: note.location),
                  primaryButton: .cancel(Text("Keep draft")), secondaryButton: .destructive(Text("Remove")) {
                      guard !locked, model.review(for: target).notes.contains(note) else { return }
                      model.updateReview(target) { $0.notes.removeAll { $0 == note } }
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
        let bytes = ReviewNote.payload(model.review(for: target).feedback, notes: revised).utf8.count
        let stale = !notes.contains(note) || !comparison.target.isCurrent(model)
        Text(verbatim: note.location).font(.callout)
        TextEditor(text: $edit).frame(height: 90).accessibilityLabel("Edit draft comment")
        ReviewBudget(bytes: bytes)
        if stale { Text("This draft changed. Copy your edit before closing.").foregroundColor(.orange) }
        HStack {
            Button("Cancel") { editing = nil }.keyboardShortcut(.cancelAction)
            Button("Save edit") {
                guard !locked, model.review(for: target).notes == notes,
                      notes.contains(note), !text.isEmpty, bytes <= ReviewNote.limit else { return }
                if model.updateReview(target, { $0.notes = revised }) { editing = nil }
            }.desktopAction(.primary).disabled(locked || stale || text.isEmpty || bytes > ReviewNote.limit)
        }
    }
}

extension ChangeTarget {
    var deliveryRequest: J {
        var value = request
        value["project_id"] = .string(key[2])
        value["index"] = .null
        return value
    }
}

@MainActor
private struct CheckoutDelivery: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    @State private var preview: J = .null
    @State private var refresh = 0
    @State private var error = ""
    @State private var loading = false

    private var target: ChangeTarget { comparison.target }
    private var undo: Bool { preview["action"] == "undo" }
    private var retry: Bool { preview["state"] == "interrupted" }
    private var label: String {
        if retry { return undo ? "Resume Undo" : "Resume Apply" }
        return undo ? "Undo" : "Apply to project"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if loading {
                Text("Checking your project…").foregroundColor(.secondary)
            } else if !error.isEmpty {
                Text(error).foregroundColor(.orange)
            } else if preview["state"] == "blocked" {
                Text(verbatim: preview["reason"].text).foregroundColor(.secondary)
            } else if !preview.isNull {
                if retry {
                    Text("Delivery stopped before every file was verified. Check the project and resume to finish. Other work waits until then.")
                        .foregroundColor(.orange)
                } else if undo {
                    Label("Applied to your project", systemImage: "checkmark.circle")
                } else {
                    Label("Accepted · Not applied to your project", systemImage: "tray.and.arrow.down")
                }
                HStack {
                    Button(label + "…") { submit() }
                        .disabled(!comparison.verified || !target.isCurrent(model))
                    Button("Show in Finder") {
                        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: preview["root"].text)])
                    }
                }
            }
            if !loading && !preview["pending"].isNull {
                Button("Keep current files and stop delivery…") { keepCurrent() }
                Text("This leaves any partial changes in the project and releases the queue. Review the files first.")
                    .font(.caption).foregroundColor(.secondary)
            }
            if !loading {
                Button("Check project again") { refresh += 1 }.buttonStyle(.link)
            }
        }
        .task(id: refresh) { await check() }
    }

    private func check() async {
        guard !target.main, target.isCurrent(model) else { return }
        loading = true
        defer { loading = false }
        do {
            let value = try await model.read("/api/delivery/preview", body: target.deliveryRequest)
            guard !Task.isCancelled, target.isCurrent(model) else { return }
            preview = value
            error = ""
        } catch {
            if !Task.isCancelled { self.error = "Couldn’t check the original folder. Refresh and try again." }
        }
    }

    private func keepCurrent() {
        guard target.isCurrent(model), preview["pending"]["target"] == target.deliveryRequest else { return }
        let command: J = ["kind": "checkout_delivery", "target": target.deliveryRequest,
                          "operation_id": .string(UUID().uuidString.lowercased()),
                          "preview": preview["pending"]["preview"], "action": "keep"]
        model.submit("/api/delivery/command", body: command, confirm: "Keep current files",
                     detail: "Stop this delivery and allow queued work to start. No files will be changed. The original folder may contain only part of the result. You can still export the saved copy.") { _ in
            preview = .null
            refresh += 1
        }
    }

    private func submit() {
        let files = preview["files"].items
        guard comparison.verified, target.isCurrent(model), preview["target"] == target.deliveryRequest,
              files.count == comparison.files.count, zip(files, comparison.files).allSatisfy({
                  $0["path"] == $1["path"] && $0["status"] == $1["status"]
              }) else {
            error = "The saved files changed. Reopen the task and review all changes."
            return
        }
        let operation: J = retry ? preview["resume_operation_id"] : .string(UUID().uuidString.lowercased())
        let command: J = ["kind": "checkout_delivery", "target": preview["target"],
                          "operation_id": operation, "preview": preview["preview"], "action": preview["action"]]
        let list = files.map { file -> String in
            let status = file["status"].text
            let verb: String
            switch status {
            case "added": verb = undo ? "Remove" : "Add"
            case "deleted": verb = undo ? "Restore" : "Remove"
            default: verb = undo ? "Restore" : "Edit"
            }
            return verb + " · " + file["path"].text
        }.joined(separator: "\n")
        let effect = undo ? "Restore the original files. AgentPane stops if they changed after Apply."
            : "Copy all accepted changes, including setup files, into the original folder. AgentPane keeps a private backup."
        model.submit("/api/delivery/command", body: command, confirm: label,
                     detail: effect + "\nNo commit or push.\n\n" + preview["root"].text + "\n\n" + list) { _ in
            preview = .null
            refresh += 1
        }
    }
}
