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
    let hasSelectedInput: Bool
    let single: Bool
    let resultID: String
    let reviewScope: DesktopForm.Scope?
    let inspectionOnly: Bool
    private(set) var roundComparison: (commit: String, base: String, previous: String?, previousCommit: String?)?
    private let source: [String]
    private var publication: [String] = []

    private static func comparisonSource(_ plan: J) -> [String] {
        guard plan["task_branch"].validTaskBranch else { return [] }
        let source = [plan["task_branch"].text, plan["reserved_base"].text] + plan["files"].items.map(\.text)
        guard !plan["edits"].items.isEmpty else { return source }
        return source + [plan["reviewed_base"].text, plan["branch"].text, plan.editSummary]
    }

    private static func publicationKey(_ task: J, project: J) -> [String] {
        let publication = task["active_attempt"]["candidate_publication"]
        return [publication.id, publication["completed_at"].text, publication["snapshot_id"].text,
                project["repository_identity"].text, project["repository_path"].text, project["base_revision"].text]
    }

    init?(_ context: DecisionContext) {
        guard context.exactSnapshot, let identity = context.identity, !context.attempt.id.isEmpty,
              !context.single || context.boundResult else { return nil }
        inspectionOnly = false
        resultID = context.run["result"].id
        reviewScope = DesktopForm.Scope.review(identity: identity, project: context.project, task: context.task)
        let plan = context.state.workspacePlan(for: context.task)
        hasSelectedInput = !plan["edits"].items.isEmpty
        source = Self.comparisonSource(plan)
        publication = Self.publicationKey(context.task, project: context.project)
        key = context.key + [context.snapshot.id, context.attempt["candidate_hash"].text, resultID] +
            publication + [reviewScope == nil ? "view" : "review"] + source
        request = ["task_id": context.task["id"], "attempt_id": context.attempt["id"],
                   "snapshot_id": context.snapshot["id"], "candidate_hash": context.attempt["candidate_hash"]]
        main = context.main
        single = context.single
        title = context.task["title"].text
    }

    init?(progression context: DecisionContext) {
        let saved = context.progressionSnapshot
        guard context.page == .decisions, context.current, context.targetMatches,
              context.task["project_id"] == context.project["id"], !saved.isNull else { return nil }
        let view = context.attempt["progression"]
        inspectionOnly = true
        reviewScope = nil
        resultID = ""
        single = false
        main = context.main
        title = context.task["title"].text
        let plan = context.state.workspacePlan(for: context.task)
        hasSelectedInput = !plan["edits"].items.isEmpty
        source = Self.comparisonSource(plan)
        key = context.key + ["progression", view["revision"].text, saved["kind"].text, saved.id,
                             saved["manifest_hash"].text, view["candidate"]["snapshot_id"].text,
                             view["workspace_mode"].text, context.project["base_revision"].text,
                             context.project["repository_identity"].text, context.project["repository_path"].text] + source
        request = ["task_id": context.task["id"], "attempt_id": context.attempt["id"],
                   "snapshot_id": saved["id"], "candidate_hash": saved["manifest_hash"]]
    }

    init?(rounds: J, index: Int, sincePrevious: Bool, task: J, model: DesktopModel) {
        let rows = rounds["rounds"].items
        let plan = model.state.workspacePlan(for: task)
        let project = model.state.row("projects", task["project_id"].text)
        guard let identity = model.identity, !model.readOnly, model.state.row("tasks", task.id) == task,
              project.has("id", "repository_identity", "repository_path"), rows.indices.contains(index),
              rounds.matchesRounds(task.roundsQuery), rounds.matchesRoundPlan(plan), rounds.has("branch", "base"),
              !model.state.agentCheckTaskIDs.contains(task.id), !sincePrevious || index > 0 else { return nil }
        let round = rows[index]
        let previous = sincePrevious ? rows[index - 1]["snapshot_id"].text : nil
        let previousCommit = sincePrevious ? rows[index - 1]["commit"].text : nil
        roundComparison = (round["commit"].text, rounds["base"].text, previous, previousCommit)
        hasSelectedInput = !plan["edits"].items.isEmpty
        source = Self.comparisonSource(plan)
        key = [identity.instanceKey, identity.incarnation, project.id, task.id, round["attempt_id"].text,
               "local-review", project["repository_identity"].text, project["repository_path"].text,
               round["commit"].text, round["snapshot_id"].text, round["candidate_hash"].text, round["tree"].text,
               round["parent"].text, previous ?? "", previousCommit ?? ""] + source
        request = ["task_id": task["id"], "attempt_id": round["attempt_id"],
                   "snapshot_id": round["snapshot_id"], "candidate_hash": round["candidate_hash"]]
        title = task["title"].text
        main = false
        single = task["workflow"]["family"] == "single_agent"
        resultID = ""
        reviewScope = nil
        inspectionOnly = true
    }

    func isCurrent(_ model: DesktopModel) -> Bool {
        let task = model.state.row("tasks", key[3])
        guard task.id.utf8.elementsEqual(request["task_id"].text.utf8),
              source == Self.comparisonSource(model.state.workspacePlan(for: task)) else { return false }
        if roundComparison != nil {
            let project = model.state.row("projects", key[2])
            return !model.readOnly && model.identity?.instanceKey == key[0] && model.identity?.incarnation == key[1] &&
                task["project_id"] == project["id"] && project["repository_identity"].text == key[6] &&
                project["repository_path"].text == key[7] && !model.state.agentCheckTaskIDs.contains(task.id)
        }
        if inspectionOnly {
            guard !model.readOnly, let current = ChangeTarget(progression: DecisionContext(model)) else { return false }
            return current.key == key && current.request == request && current.main == main
        }
        let project = model.state.row("projects", key[2])
        guard !model.readOnly, let identity = model.identity, identity.instanceKey == key[0], identity.incarnation == key[1],
              task["project_id"].text == key[2], project.id == key[2],
              publication == Self.publicationKey(task, project: project) else { return false }
        let attempt = task["active_attempt"], result = task["workflow"]["run"]["result"]
        if let reviewScope,
           reviewScope != DesktopForm.Scope.review(identity: identity, project: project, task: task) {
            return false
        }
        let accepted = attempt["accepted_snapshot_id"]
        let kind: J = single || accepted.isNull ? "candidate" : "accepted"
        guard single == (task["workflow"]["family"] == "single_agent"),
              attempt["id"] == request["attempt_id"], attempt["candidate_hash"] == request["candidate_hash"],
              task["snapshots"].items.contains(where: {
                  $0["kind"] == kind && $0["id"] == request["snapshot_id"] && $0["attempt_id"] == request["attempt_id"] &&
                  $0["manifest_hash"] == request["candidate_hash"] && ($0["complete"].flag || $0["complete"] == 1)
              }) else { return false }
        if single {
            return result.id == resultID && result["snapshot_id"] == request["snapshot_id"] &&
                result["candidate_hash"] == request["candidate_hash"] &&
                task["workflow"]["run"]["attempt_id"] == request["attempt_id"]
        }
        return accepted.isNull || accepted == request["snapshot_id"]
    }
}

// Both windows use the same verification outcome for the exact saved result.
@MainActor
final class SavedComparison: ObservableObject {
    let target: ChangeTarget
    let previous: String?
    @Published var editingFeedback = false
    let deliveryDraft = DeliveryDraft()
    @Published var showingDelivery = false
    @Published fileprivate var windowSheetOpen = false
    @Published fileprivate var workspaceSheetOpen = false
    var commentSheetOpen: Bool { windowSheetOpen || workspaceSheetOpen }
    @Published private(set) var selection: ComparisonSelection?
    @Published private(set) var history: SavedComparison?
    @Published private(set) var progress: ReviewProgress?
    @Published private(set) var reviewSummary = ReviewSummary()
    @Published private(set) var summaryIssue = ""
    @Published private(set) var summarizing = false
    private var selectedRead: Task<J, Error>?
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
        let comparison = SavedComparison(target: target, previous: target.roundComparison?.previous)
        active[target.key] = Reference(value: comparison)
        return comparison
    }

    fileprivate static func retire(_ identity: DesktopIdentity) {
        let session = [identity.instanceKey, identity.incarnation]
        for (key, reference) in active where key.starts(with: session) {
            active[key] = nil
            reference.value?.retire()
        }
    }

    fileprivate func retire() {
        selectedRead?.cancel()
        selectedRead = nil
        history?.retire()
        history = nil
        selection = nil
        progress = nil
        reviewSummary = ReviewSummary()
        summaryIssue = ""
        listing = .null
        error = ""
        unverified.removeAll()
        editingFeedback = false
        showingDelivery = false
        windowSheetOpen = false
        workspaceSheetOpen = false
    }

    var files: [J] { listing["files"].items }
    var changedFiles: [J] { files.filter { !$0.unchangedSetup } }
    var selectedFile: Int64? { selection?.index }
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
        return edits + " · " + (setupCount == 1 ? "1 setup file already present" : "\(setupCount) setup files already present")
    }

    var unavailable: [J] { files.filter { !$0.unchangedSetup && $0["preview_kind"] != "text" } }

    func setViewed(_ value: Bool, item: J, model: DesktopModel) {
        guard target.isCurrent(model), verified, !commentSheetOpen, !item.unchangedSetup,
              model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil, model.pending == nil,
              selection?.path == Data(item["path"].text.utf8), selectedFile == item.indexForDiff,
              files.contains(item) else { return }
        progress?.setViewed(value, index: item.indexForDiff, defaults: model.preferences.store)
    }

    func setHistory(_ enabled: Bool, model: DesktopModel) {
        guard target.isCurrent(model), !commentSheetOpen, !target.inspectionOnly, previous == nil else { return }
        let baseline = listing["review_snapshot_id"].text
        if !enabled {
            history = nil
        } else if !baseline.isEmpty && history?.previous != baseline {
            history = SavedComparison(target: target, previous: baseline)
        }
    }

    @discardableResult
    func select(_ item: J, model: DesktopModel, anchor: ComparisonSelection.Anchor? = nil) -> Bool {
        guard !commentSheetOpen else { return false }
        guard target.isCurrent(model), let saved = files.first(where: { $0.indexForDiff == item.indexForDiff }),
              saved == item, saved["path"].text.utf8.elementsEqual(item["path"].text.utf8) else {
            model.showError(DesktopError.stale.localizedDescription)
            return false
        }
        if history != nil { history = nil }
        if selectedFile != item.indexForDiff {
            selectedRead?.cancel()
            selectedRead = nil
        }
        selection = ComparisonSelection(index: item.indexForDiff, path: Data(item["path"].text.utf8), anchor: anchor)
        return true
    }

    // Two viewports may be showing the same selected file. Share its verified page only.
    func selectedPage(_ item: J, model: DesktopModel) async throws -> J {
        let path = Data(item["path"].text.utf8)
        guard selectedFile == item.indexForDiff, selection?.path == path, target.isCurrent(model) else { throw DesktopError.stale }
        let read = selectedRead ?? Task { try await self.fetch(item, model: model) }
        selectedRead = read
        do {
            let page = try await read.value
            try Task.checkCancellation()
            guard selectedFile == item.indexForDiff, selection?.path == path, page["file"] == item,
                  target.isCurrent(model) else { throw DesktopError.stale }
            return page
        } catch {
            if !Task.isCancelled, selectedRead == read { selectedRead = nil }
            throw error
        }
    }

    var uncounted: [J] {
        changedFiles.filter { $0["preview_kind"] == "text" && reviewSummary.counts[$0.indexForDiff] == nil }
    }

    func summarize(_ model: DesktopModel, limit: Int, includeSelection: Bool = false) async {
        guard verified, !summarizing, target.isCurrent(model) else { return }
        summarizing = true
        summaryIssue = ""
        defer { summarizing = false }
        for item in uncounted.prefix(min(16, max(0, limit))) {
            guard !Task.isCancelled, verified, target.isCurrent(model) else { return }
            guard await countLines(item, model: model) else { return }
        }
        // The reader may have moved during the batch. Reuse only its current,
        // already requested page, without starting another indexed read.
        if includeSelection, !Task.isCancelled, verified, target.isCurrent(model), selectedRead != nil,
           let item = uncounted.first(where: { $0.indexForDiff == selectedFile }) {
            _ = await countLines(item, model: model)
        }
    }

    private func countLines(_ item: J, model: DesktopModel) async -> Bool {
        let selected = selectedFile == item.indexForDiff && selectedRead != nil
        do {
            let page: J
            if selected {
                page = try await selectedPage(item, model: model)
            } else {
                page = try await fetch(item, model: model)
            }
            let result = try await ReviewSummary.inspect(page, preview: reviewSummary.excerpt == nil)
            guard !Task.isCancelled, verified, target.isCurrent(model) else { return false }
            reviewSummary.record(result, at: item.indexForDiff)
            return true
        } catch {
            guard !Task.isCancelled, target.isCurrent(model) else { return false }
            if selected, selectedFile != item.indexForDiff, verified { return true }
            summaryIssue = error.localizedDescription
            return false
        }
    }

    var previewSummary: String {
        let total = files.count - setupCount
        let skipped = unavailable.count
        guard skipped > 0 else { return total == 0 ? "" : "\(total) available to preview" }
        if total == skipped { return "Metadata only · \(skipped) without text previews" }
        return "Partial preview · \(total - skipped) with text · \(skipped) without"
    }

    func load(_ model: DesktopModel, retry: Bool = false) {
        guard !loading, target.isCurrent(model), retry || (listing.isNull && error.isEmpty) else { return }
        loading = true
        error = ""
        Task {
            defer { loading = false }
            do {
                let page = try await model.readChanges(target, previous: previous)
                try Task.checkCancellation()
                guard target.isCurrent(model), listing.isNull ||
                    (listing["baseline"].text.utf8.elementsEqual(page["baseline"].text.utf8) && listing["files"] == page["files"] &&
                     zip(files, page["files"].items).allSatisfy({ $0["path"].text.utf8.elementsEqual($1["path"].text.utf8) }))
                else { throw DesktopError.invalid }
                if progress == nil {
                    let restored = await ReviewProgress.restore(key: target.key, previous: previous, listing: page,
                                                                defaults: model.preferences.store)
                    guard !Task.isCancelled, target.isCurrent(model) else { return }
                    progress = restored
                }
                listing = page
                if let history, history.previous != page["review_snapshot_id"].text { self.history = nil }
                if selection == nil, let first = changedFiles.first { select(first, model: model) }
                for item in files where unverified.contains(item.indexForDiff) {
                    _ = try await fetch(item, model: model)
                }
            } catch {
                guard !Task.isCancelled, target.isCurrent(model) else { return }
                self.error = Self.message(error)
            }
        }
    }

    func fetch(_ item: J, model: DesktopModel) async throws -> J {
        do {
            let result = try await model.readChanges(target, index: item.indexForDiff, previous: previous)
            try Task.checkCancellation()
            guard target.isCurrent(model), result["file"] == item, result["file"]["path"].text.utf8.elementsEqual(item["path"].text.utf8),
                  result["baseline"].text.utf8.elementsEqual(listing["baseline"].text.utf8) else { throw DesktopError.invalid }
            if unverified.contains(item.indexForDiff) { unverified.remove(item.indexForDiff) }
            return result
        } catch {
            if !Task.isCancelled, target.isCurrent(model) {
                if selectedFile == item.indexForDiff { selectedRead = nil }
                unverified.insert(item.indexForDiff)
            }
            throw error
        }
    }

    static func message(_ failure: Error) -> String {
        switch failure as? DesktopError {
        case .unsupported: return "Update the service to compare saved files, then reopen the task."
        case .refused, .invalid:
            return "Couldn’t verify the saved files. Check the project and retry. Comparisons support up to 256 paths, 10 MiB per file and 100 MiB total."
        default: return "Couldn’t verify the comparison. Check the service connection and try again."
        }
    }
}

@MainActor
struct PreviewStatus: View {
    @Environment(\.studio) private var studio
    @ObservedObject var comparison: SavedComparison
    @State private var showing = false

    var body: some View {
        if comparison.verified && !comparison.unavailable.isEmpty {
            HStack {
                Text(verbatim: comparison.previewSummary).foregroundColor(studio.colors.warning)
                Button("See files without previews") { showing = true }.desktopAction(.navigation)
                    .popover(isPresented: $showing) {
                        VStack(alignment: .leading, spacing: 10) {
                            Text("Files without a confirmed preview").font(.headline)
                            Text("Sizes and modes don’t verify file contents. Inspect both saved versions in a suitable viewer before deciding.")
                            ScrollView {
                                LazyVStack(alignment: .leading, spacing: 10) {
                                    ForEach(comparison.unavailable, id: \.indexForDiff) { item in
                                        VStack(alignment: .leading) {
                                            Text(verbatim: item["path"].text).textSelection(.enabled)
                                            Text(verbatim: item["status"].text.capitalized + " · " + item.diffMetadata)
                                                .font(.caption.monospacedDigit()).textSelection(.enabled)
                                            Text(verbatim: item.previewIssue ?? "Refresh to check preview availability.")
                                                .font(.callout).foregroundColor(studio.muted)
                                        }
                                    }
                                }.frame(maxWidth: .infinity, alignment: .leading)
                            }.frame(maxHeight: 210)
                            Button("Close") { showing = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                        }.padding().frame(width: 395).desktopDialog()
                    }
            }
        }
    }
}

@MainActor
struct ViewChanges: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    private let comparison: SavedComparison?
    private let windowLabel: String?

    init(context: DecisionContext, comparison: SavedComparison? = nil, windowLabel: String? = nil) {
        self.context = context
        self.comparison = comparison
        self.windowLabel = windowLabel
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
                Label(windowLabel ?? (context.acceptedResult ? "View accepted changes" : "View changes"),
                      systemImage: "macwindow.on.rectangle")
            }.desktopAction(.secondary).help("Open the saved comparison in a separate window.")
                .disabled(!target.isCurrent(context.model))
            if !target.isCurrent(context.model) { Text("Refresh to compare the current result.") }
        } else if !context.snapshot.isNull || context.reviewingResult {
            Text("Comparison unavailable. Refresh to check the saved result.").foregroundColor(studio.colors.warning)
        }
    }
}

@MainActor
struct TaskChanges: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    let compact: Bool
    @StateObject private var comparison: SavedComparison
    @State private var reviewing = false

    init(context: DecisionContext, target: ChangeTarget, compact: Bool) {
        self.context = context
        self.compact = compact
        _comparison = StateObject(wrappedValue: SavedComparison.review(target))
    }

    var body: some View {
        let files = comparison.changedFiles
        VStack(alignment: .leading, spacing: studio.gap) {
            if reviewing {
                ComparisonWorkspace(model: context.model, comparison: comparison, backLabel: "Back to files") {
                    reviewing = false
                }.frame(height: max(540, studio.bodySize * 40))
            } else {
                Text(comparison.summary).font(compact ? .headline : .title2.bold())
                HStack {
                    Button("Review changes") { open() }.desktopAction(.secondary)
                    ViewChanges(context: context, comparison: comparison, windowLabel: "Open in separate window")
                }
            }
            if !reviewing && !comparison.error.isEmpty {
                Text(verbatim: comparison.error).foregroundColor(studio.colors.warning)
                if !context.showsResultDecision {
                    Button("Check again") { comparison.load(context.model, retry: true) }
                        .desktopAction(.secondary).disabled(comparison.loading)
                }
            } else if !reviewing && !files.isEmpty {
                let added = files.filter { $0["status"] == "added" }.count
                let deleted = files.filter { $0["status"] == "deleted" }.count
                Text("\(added) added · \(files.count - added - deleted) modified · \(deleted) deleted")
                    .font(.callout.monospacedDigit()).foregroundColor(studio.muted)
                LazyVStack(spacing: studio.rowGap) {
                    ForEach(files.prefix(compact ? 4 : files.count), id: \.indexForDiff) { item in
                        Divider()
                        Button { open(item) } label: {
                            HStack {
                                Image(systemName: "doc.text").foregroundColor(studio.colors.accent)
                                    .frame(width: studio.row, height: studio.row)
                                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
                                VStack(alignment: .leading) {
                                    Text(verbatim: item["path"].text).font(.body.monospaced()).lineLimit(2).truncationMode(.middle)
                                    if !compact {
                                        Text(verbatim: item.diffMetadata).font(.caption.monospacedDigit())
                                    }
                                    if let reason = item.previewIssue {
                                        Text(verbatim: reason).font(.caption).foregroundColor(studio.colors.warning)
                                    }
                                }
                                Spacer()
                                Text(verbatim: item["status"].text.capitalized).font(.callout.weight(.medium))
                                    .foregroundColor(studio.muted).fixedSize()
                                Image(systemName: "chevron.right").font(.caption)
                            }.contentShape(Rectangle())
                        }.buttonStyle(.plain).help("Open saved comparison for " + item["path"].text)
                    }
                }
                if compact && files.count > 4 {
                    Button("See all changed files") { context.model.ticketFilters.taskTab = .changes }.desktopAction(.navigation)
                }
            }
            if !compact {
                Text(context.main ? "Compared with your folder when work began." :
                    comparison.target.hasSelectedInput ? "Agent changes compared with the selected input commit. Setup copies are excluded." :
                    "Compared with the starting commit. Setup files already present are hidden.")
                    .font(.callout).foregroundColor(studio.muted)
            }
        }.onAppear { comparison.load(context.model) }
    }

    private func open(_ item: J? = nil) {
        guard context.current, context.targetMatches, comparison.target.isCurrent(context.model) else {
            context.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        guard !comparison.commentSheetOpen else {
            context.model.showError("Finish the open comment in Changes first.")
            return
        }
        if let item, !comparison.select(item, model: context.model) { return }
        comparison.setHistory(false, model: context.model)
        reviewing = true
    }
}

@MainActor
struct AcceptedChanges: View {
    let context: DecisionContext

    var body: some View {
        if context.acceptedResult, let target = ChangeTarget(context) {
            AcceptedReceipt(context: context, target: target).id(target.key)
            TaskCleanup(model: context.model, task: context.task)
        }
    }
}

@MainActor
private struct AcceptedReceipt: View {
    @Environment(\.studio) private var studio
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

    private var changedFilesOnly: Bool { comparison.target.hasSelectedInput }

    private var copyLabel: String { changedFilesOnly ? "Save changed files" : "Save project copy" }

    private var copyHelp: String {
        let scope = changedFilesOnly
            ? "Save changed files creates a Files folder with the full contents of added and modified files. Changes.json lists removals. Unchanged files and private setup copies stay out. The comparison must be verified."
            : "Save project copy creates a new folder with the entire accepted project in Files. Changes.json lists confirmed removals. Task branches require a verified comparison. Older results may list unverified absences."
        let baseline = changedFilesOnly ? "Selected input commit" : "Starting commit"
        return scope + " Keep the copy private.\n\nSave patch works for text changes. Neither export changes your project or confirms a merge. Dependent tasks need verified changes on their starting branch.\n\n\(baseline) \(startingCommit)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            let outcome = context.attempt["progression"]
            StudioBadge((outcome.acceptanceLabel ?? "Accepted") + (context.main ? " · Worked in your folder" : " · Separate copy"),
                        outcome.exceptionAccepted ? .pending : .success)
            VStack(alignment: .leading, spacing: 5) {
                Text(context.main ? "Review the edits already made in your original folder." :
                     "Acceptance keeps this result separate. Your checkout stays unchanged. Pushing and creating a pull request require separate permission.")
                let plan = model.state.workspacePlan(for: context.task)
                if !plan.isNull { Text(verbatim: plan.workspaceRunSummary).font(.callout).textSelection(.enabled) }
                if changedFilesOnly {
                    Text("Both exports cover agent changes since the selected input commit. Changed files may still contain parts of your selected edits. Unchanged files and private setup copies stay out. Keep exports private.")
                }
                DeliveryStatus(model: model, task: context.task)
                Text(verbatim: comparison.summary).font(.callout).foregroundColor(studio.muted)
                PreviewStatus(comparison: comparison)
                if !context.main && !changedFilesOnly && comparison.setupCount > 0 {
                    Text("Copies and patches include setup files already in the saved result. Turn on Show setup files already present to review them. Private ignored setup inputs stay excluded.")
                }
            }
            if outcome.exceptionAccepted {
                WorkspaceComparisonCheck(context: context, snapshot: context.snapshot["id"], accepted: true)
            }
            ViewChanges(context: context, comparison: comparison)
            if !context.main {
                HStack {
                    let unavailable = destination != nil || model.busy || model.readOnly || model.managedDataDirectory == nil
                    Button(copyLabel + "…") { chooseFolder() }.desktopAction(.secondary)
                        .disabled(unavailable || (requiresComparison && !comparison.verified))
                    Button("Save patch…") { chooseDestination() }.desktopAction(.secondary).disabled(unavailable || !comparison.verified)
                    DesktopHelp("Save accepted work", copyHelp)
                }
                if requiresComparison && !comparison.verified && !comparison.loading {
                    Text(changedFilesOnly ? "Check the agent changes in View accepted changes before saving changed files." :
                         "Check the accepted files in View accepted changes before saving a copy.").foregroundColor(studio.colors.warning)
                }
                if model.managedDataDirectory == nil {
                    Text("Reconnect to Argus Prime so it can verify its data folder before saving.").foregroundColor(studio.muted)
                }
                if destination != nil {
                    HStack {
                        ProgressView().controlSize(.small)
                        Text(verbatim: progress)
                    }
                } else if let saved {
                    let copyStatus = changedFilesOnly ? "Changed files saved to " : "Project copy saved to "
                    Text(verbatim: (copying ? copyStatus : "Patch saved to ") + saved.path).textSelection(.enabled)
                    Button("Show in Finder") {
                        NSWorkspace.shared.activateFileViewerSelecting([copying ? saved.appendingPathComponent("Files") : saved])
                    }.desktopAction(.navigation)
                } else if !status.isEmpty {
                    Text(verbatim: status).foregroundColor(studio.colors.warning)
                }
                if !unsupported.isEmpty {
                    let heading = changedFilesOnly ? "Changes the patch can’t include" : "Files that need a full copy"
                    StudioDisclosure("\(heading) (\(unsupported.count))") {
                        ForEach(Array(unsupported.enumerated()), id: \.offset) { _, file in
                            Text(verbatim: file["path"].text + " · " + issue(file["reason"].text))
                                .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                        }
                    }
                }
                if comparison.target.canInspectDelivery(model) {
                    Text("Review uses GitHub CLI to check the destination and PR. Each push needs your approval. Merging requires a separate decision and leaves your checkout unchanged.").font(.callout)
                    Button("Review pull request…") {
                        guard context.current, context.targetMatches, comparison.target.canInspectDelivery(model) else { return }
                        ChangesWindow.show(model: model, comparison: comparison, delivery: true)
                    }.desktopAction(.primary)
                        .disabled(destination != nil || model.busy || model.readOnly || model.confirmation != nil)
                }
            }
        }
        .studioCard()
        .onAppear { comparison.load(model) }
        .task(id: destination) {
            if let destination { await save(to: destination) }
        }
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.title = changedFilesOnly ? "Save changed files" : "Save a separate project copy"
        let scope = changedFilesOnly
            ? "The Files folder includes only files added or modified since the selected input commit. Changes.json lists removals."
            : "The new folder includes all saved files, even unchanged ones."
        panel.message = "Choose a location outside all Git projects and Argus Prime’s data folder. \(scope) Keep it private."
        panel.prompt = copyLabel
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
        panel.message = "Choose a new .patch file outside all Git projects and Argus Prime’s data folder. Existing files won’t be replaced."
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

    private var requiresComparison: Bool {
        context.state.workspacePlan(for: context.task)["task_branch"].validTaskBranch
    }

    private var startingCommit: String {
        requiresComparison ? context.state.workspacePlan(for: context.task)["reserved_base"].text : context.attempt["base_revision"].text
    }

    private func currentTarget() throws -> ChangeTarget {
        let fresh = DecisionContext(model, page: context.page)
        guard fresh.current, fresh.targetMatches, fresh.acceptedResult, !fresh.main, !model.busy,
              (copying && !requiresComparison) || comparison.verified,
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
            let baseline = startingCommit
            guard !baseline.isEmpty, !requiresComparison || comparison.listing["baseline"].text == baseline
            else { throw DesktopError.invalid }
            if copying {
                let output = try export(to: url)
                try await output.saveCopy(baseline: baseline, hash: target.request["candidate_hash"].text,
                                          changes: comparison.verified ? comparison.files : nil) { index in
                    _ = try currentTarget()
                    let page = try await model.acceptedFiles(target, index: index)
                    _ = try currentTarget()
                    let label = changedFilesOnly ? "Saving changed files" : "Saving copy"
                    progress = "\(label) · \(index + Int64(page["entries"].items.count)) of \(page["entry_count"].number ?? 0)"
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
                let suggestion = changedFilesOnly ? "Choose Save changed files for full file contents and a list of removals." :
                    "Choose Save project copy to get all the files."
                switch response["reason"].text {
                case "no_changes": status = "There are no changes to save."
                case "too_large": status = "This result is too large for a patch. " + suggestion
                default: status = "A text patch can’t include every change. " + suggestion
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

extension NSWindow {
    func retire() {
        delegate = nil
        // A closed window can stay in NSApp.windows and match a later lookup.
        identifier = nil
        endSheets()
        contentViewController = nil
        close()
    }

    private func endSheets() {
        for sheet in sheets {
            sheet.endSheets()
            endSheet(sheet)
            sheet.orderOut(nil)
        }
    }
}

@MainActor
final class ChangesWindow: NSObject, NSWindowDelegate {
    static private var open: [[String]: ChangesWindow] = [:]
    private let window: NSWindow
    private let key: [String]
    private let comparison: SavedComparison
    private weak var model: DesktopModel?

    static var editing: NSWindow? {
        open.values.first(where: { $0.window.attachedSheet != nil })?.window
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { sender.attachedSheet == nil }
    func windowWillBeginSheet(_ notification: Notification) { comparison.windowSheetOpen = true }
    func windowDidEndSheet(_ notification: Notification) { comparison.windowSheetOpen = false }

    static func show(model: DesktopModel, comparison: SavedComparison, delivery: Bool = false) {
        let target = comparison.target
        guard target.isCurrent(model) else { return }
        let controller = open[target.key] ?? ChangesWindow(model: model, comparison: comparison)
        open[target.key] = controller
        if model.terminalOwner.isEmpty && model.confirmation == nil && !model.busy {
            controller.comparison.showingDelivery = delivery && target.canInspectDelivery(model)
            if controller.comparison.showingDelivery {
                controller.comparison.deliveryDraft.review(model, comparison: controller.comparison)
            }
        }
        controller.window.makeKeyAndOrderFront(nil)
    }

    static func close(_ target: ChangeTarget) {
        open[target.key]?.window.close()
    }

    static func retire(_ model: DesktopModel, identity: DesktopIdentity?) {
        for (key, controller) in open where controller.model === model {
            open[key] = nil
            controller.comparison.retire()
            controller.window.retire()
        }
        if let identity { SavedComparison.retire(identity) }
    }

    static func showWorkspace(for model: DesktopModel) {
        guard !model.retired else { return }
        if let workspace = NSApp.windows.first(where: { $0.identifier?.rawValue == "AgentPaneWorkspace" }) {
            if workspace.isMiniaturized { workspace.deminiaturize(nil) }
            workspace.makeKeyAndOrderFront(nil)
        }
    }

    private init(model: DesktopModel, comparison: SavedComparison) {
        self.comparison = comparison
        self.model = model
        let target = comparison.target
        key = target.key
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1200, height: 790),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        super.init()
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.title = "Changes — \(target.title)"
        if let label = model.windowLabel {
            window.title = label + " · " + window.title
            window.isRestorable = false
        }
        window.collectionBehavior.insert(.fullScreenPrimary)
        let root = ComparisonRange(model: model, original: comparison).studioRoot().sessionPreferences(model.preferences)
        window.contentViewController = NSHostingController(rootView: root)
        window.contentMinSize = NSSize(width: 860, height: 490)
        let screen = window.screen?.visibleFrame.size ?? NSSize(width: 1200, height: 800)
        window.setContentSize(NSSize(width: max(860, min(screen.width - 30, 1200)),
                                     height: max(490, min(screen.height - 70, 790))))
        window.center()
    }

    func windowWillClose(_ notification: Notification) {
        comparison.showingDelivery = false
        Self.open[key] = nil
    }
}

// Only the original comparison participates in review, acceptance and delivery.
@MainActor
struct ComparisonRange: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var original: SavedComparison
    var closeWorkspace: (() -> Void)? = nil
    var showFiles = false

    var body: some View {
        let previous = original.listing["review_snapshot_id"].text
        let selected = original.history ?? original
        let delivery = closeWorkspace == nil && original.showingDelivery
        VStack(spacing: 0) {
            if closeWorkspace == nil && (delivery || original.target.canInspectDelivery(model)) {
                HStack {
                    Button(original.showingDelivery ? "Back to accepted changes" : "Review pull request…") {
                        original.setHistory(false, model: model)
                        original.showingDelivery.toggle()
                        if original.showingDelivery { original.deliveryDraft.review(model, comparison: original) }
                    }.desktopAction(.secondary)
                        .disabled(!model.terminalOwner.isEmpty || model.busy || model.confirmation != nil)
                    Text(verbatim: original.target.title).font(.headline).lineLimit(1)
                    Spacer()
                }.padding(.horizontal, studio.inset).frame(minHeight: studio.row)
                Divider()
            }
            if let round = original.target.roundComparison, original.target.isCurrent(model) {
                let source = round.previousCommit.map { "Previous commit · " + $0 + "\nPrevious snapshot · " + (round.previous ?? "") }
                    ?? ((original.target.hasSelectedInput ? "Selected input commit · " : "Starting commit · ") + round.base)
                Text(verbatim: source + "\nLocal review commit · " + round.commit)
                    .font(.callout.monospaced()).textSelection(.enabled).padding(8)
            }
            if !delivery && !original.target.inspectionOnly && !previous.isEmpty && original.target.isCurrent(model) {
                HStack {
                    Picker("Compare changes", selection: Binding(
                        get: { selected.previous != nil },
                        set: { original.setHistory($0, model: model) }
                    )) {
                        Text("All changes").tag(false)
                        Text("Since you requested changes").tag(true)
                    }.labelsHidden().pickerStyle(.segmented).frame(maxWidth: 390).disabled(original.commentSheetOpen)
                        .help("Compare the latest result with the version you last sent back for changes.")
                    Spacer()
                }.padding(.horizontal, studio.inset).frame(minHeight: studio.row)
            }
            if delivery {
                if original.target.canInspectDelivery(model) {
                    ReviewDelivery(model: model, comparison: original, draft: original.deliveryDraft)
                } else {
                    let target = original.target
                    let record = model.state.delivery(for: target.deliveryRequest)
                    if model.identity?.instanceKey == target.key[0], model.identity?.incarnation == target.key[1],
                       !model.readOnly, !record.isNull {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            Text(verbatim: target.title).font(studio.title)
                            Text(verbatim: record.deliveryStatusLines.joined(separator: "\n")).textSelection(.enabled)
                            Text("This review is no longer active. Open History to see the saved result.")
                            Button("Open task history") {
                                model.openOverview(.history, revision: model.binding.revision, project: target.key[2], task: target.key[3])
                                guard model.page == .history, model.projectID == target.key[2], model.taskID == target.key[3] else { return }
                                model.historySection = .activity
                                ChangesWindow.showWorkspace(for: model)
                            }.disabled(model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty)
                        }.padding(studio.inset)
                    } else {
                        Text("Return to the original task to inspect this delivery.")
                    }
                }
            } else {
                ChangesView(model: model, comparison: selected, closeWorkspace: closeWorkspace,
                            narrowFiles: showFiles).id(ObjectIdentifier(selected))
            }
        }
        .foregroundColor(studio.colors.text)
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

    static func matches(_ content: J, term: String) async -> Bool {
        content["before"].text.localizedCaseInsensitiveContains(term) ||
            content["after"].text.localizedCaseInsensitiveContains(term)
    }
}

@MainActor
private struct ChangesView: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    let closeWorkspace: (() -> Void)?
    @Environment(\.studio) private var studio
    private var target: ChangeTarget { comparison.target }
    private var listing: J { comparison.listing }
    @State private var content: J = .null
    @State private var fileError = ""
    @State private var showSkipped = false
    @MacSetting("diff.filesWidth") private var filesWidth: Double?
    @State private var filesHidden = false
    @State private var narrowFiles = false
    @State private var showDetails = false
    @State private var showNotes = false
    @State private var editNote: ReviewNote?
    @State private var removeNote: ReviewNote?
    @State private var pendingJump: ReviewNote?
    @State private var showSummary = false
    @State private var countLimit = 4
    @State private var reviewFilter = ReviewFilter.all
    @State private var filter = ChangeFilter()
    @State private var query = ""
    @FocusState private var filteringPath: Bool
    @FocusState private var searchingFiles: Bool
    @State private var result: ChangeSearch?
    @State private var find = ""
    @State private var reading = DiffReading()
    @State private var moveRequest: DiffMove?

    init(model: DesktopModel, comparison: SavedComparison, closeWorkspace: (() -> Void)?, narrowFiles: Bool) {
        self.model = model
        self.comparison = comparison
        self.closeWorkspace = closeWorkspace
        _narrowFiles = State(initialValue: narrowFiles)
    }

    private var review: ReviewDraft { model.review(for: target) }
    private var files: [J] { comparison.files }
    private var setupCount: Int { comparison.setupCount }
    private var searching: Bool { !filter.search.isEmpty && result?.filter != filter }
    private var viewed: Set<Int64> { comparison.progress?.viewed ?? [] }
    private var notes: [ReviewNote] { comparison.previous == nil && !target.inspectionOnly ? review.notes : [] }
    private var noteCounts: [Data: Int] {
        Dictionary(grouping: notes, by: { Data($0.path.utf8) }).mapValues(\.count)
    }
    private func matching(_ items: [J]) -> [J] {
        let matches = filter.visible(items, result: result)
        switch reviewFilter {
        case .all: return matches
        case .unviewed:
            let marks = viewed
            return matches.filter { !$0.unchangedSetup && !marks.contains($0.indexForDiff) }
        case .notes:
            let counts = noteCounts
            return matches.filter { counts[Data($0["path"].text.utf8)] != nil }
        }
    }
    private var directories: [DiffDirectory] { DiffDirectory.groups(matching(files)) }
    private var visible: [J] { directories.flatMap(\.files) }
    private var file: J {
        guard let selection = comparison.selection, let item = files.first(where: { $0.indexForDiff == selection.index }),
              Data(item["path"].text.utf8) == selection.path else { return .null }
        return matching([item]).first ?? .null
    }
    private var commentBlock: String? {
        if target.roundComparison != nil { return "Read-only comparison of saved review files." }
        if target.main { return "Original folder · Read-only review. You can copy existing comments into a new draft." }
        if target.inspectionOnly { return "Read-only saved candidate · Return to Decisions to choose an action." }
        if comparison.previous != nil {
            return "Choose All changes to add or review comments."
        }
        guard model.confirmation == nil, !model.busy, model.pending == nil, model.terminalOwner.isEmpty else {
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
            GeometryReader { geometry in
                let narrow = geometry.size.width < 790 * studio.textScale
                contents(narrow: narrow)
            }
            .onAppear {
                comparison.load(model)
                revealSelection()
            }
            .onChange(of: comparison.selection) { selection in
                revealSelection()
                if selection?.anchor != nil { narrowFiles = false }
            }
            .onChange(of: comparison.commentSheetOpen) { open in
                if !open {
                    if pendingJump != nil {
                        jumpToNote()
                    } else if file.isNull, let first = visible.first {
                        comparison.select(first, model: model)
                    }
                }
            }
            .onChange(of: filter.search) { find = $0 }
            .onChange(of: visible.map(\.indexForDiff)) { _ in
                if file.isNull, let first = visible.first, !comparison.commentSheetOpen, pendingJump == nil {
                    comparison.select(first, model: model)
                }
            }
            .task(id: comparison.loading ? nil : file["index"].number) {
                guard !comparison.loading, comparison.error.isEmpty else { return }
                await loadFile()
            }
            .task(id: comparison.loading || listing.isNull ? nil : filter) {
                guard !comparison.loading, !listing.isNull else { return }
                await search(filter)
            }
            .task(id: comparison.verified ? countLimit : 0) {
                let needed = countLimit - comparison.reviewSummary.counts.count
                if needed > 0 { await comparison.summarize(model, limit: needed, includeSelection: true) }
            }
        } else {
            VStack(alignment: .leading, spacing: 12) {
                StudioBadge("Comparison unavailable", .error)
                Text(model.readOnly ? "Reconnect to the service to check the saved files." :
                     target.inspectionOnly ? "The selection or evidence changed. Return to the task and refresh the saved changes." :
                     "The result changed. Open the task and choose View changes.")
                if !review.text.isEmpty {
                    Text("Your feedback stays with the original result. Open Saved drafts to review it.")
                    UnsentReviewDrafts(model: model)
                }
                Button("Close") {
                    if let closeWorkspace { closeWorkspace() } else { ChangesWindow.close(target) }
                }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }.studioCard().frame(maxWidth: 440).padding().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func contents(narrow: Bool) -> some View {
        VStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: studio.gap) {
                    if narrow {
                        Button { narrowFiles.toggle() } label: {
                            Label(narrowFiles ? "Back to diff" : "Files", systemImage: "sidebar.left")
                        }.desktopAction(.secondary).accessibilityValue(narrowFiles ? "Shown" : "Hidden")
                    }
                    fileNavigation
                    if !target.inspectionOnly && comparison.previous == nil && !review.text.isEmpty {
                        Button(review.title) { manageNotes() }.desktopAction(.secondary)
                            .disabled(model.confirmation != nil || model.busy || comparison.commentSheetOpen)
                    }
                    Button("Finish review…") { showSummary = true }.desktopAction(.secondary)
                        .disabled(comparison.commentSheetOpen)
                        .popover(isPresented: $showSummary) { finishSummary.desktopDialog() }
                    Text(comparison.summary).font(studio.secondary.bold())
                    Button { showDetails.toggle() } label: { Image(systemName: "questionmark.circle") }
                        .buttonStyle(.borderless).desktopIcon("About this comparison")
                        .popover(isPresented: $showDetails) { comparisonDetails.desktopDialog() }
                    if !target.inspectionOnly { UnsentReviewDrafts(model: model, excluding: target.reviewScope) }
                }.padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
            }.fixedSize(horizontal: false, vertical: true)
            comparisonNotices
            Divider()
            if narrow {
                if narrowFiles { sidebar } else { detail.frame(maxWidth: .infinity, maxHeight: .infinity) }
            } else {
                WorkspaceSplit(name: "changed files", fraction: 0.24, bounds: 225...325, minimumDetail: 490,
                               savedWidth: $filesWidth, hidden: $filesHidden,
                               controlsDisabled: !model.terminalOwner.isEmpty) {
                    sidebar
                } detail: {
                    detail.frame(maxWidth: .infinity, maxHeight: .infinity).background(studio.colors.paper)
                }
            }
        }
        .background(DiffNavigation { handle($0, narrow: narrow) })
        .sheet(isPresented: $showNotes, onDismiss: jumpToNote) {
            ReviewNotes(model: model, comparison: comparison, returnToTask: { reviewFeedback() },
                        jump: { pendingJump = $0 }, initialEdit: editNote, initialRemoval: removeNote)
                .padding(studio.inset).frame(width: 440)
                .onAppear { if closeWorkspace != nil { comparison.workspaceSheetOpen = true } }
                .onDisappear { if closeWorkspace != nil { comparison.workspaceSheetOpen = false } }
        }
    }

    private var fileNavigation: some View {
        let files = visible
        let position = files.firstIndex { $0.indexForDiff == comparison.selectedFile }
        return HStack(spacing: studio.rowGap) {
            Button { moveFile(-1) } label: { Image(systemName: "chevron.left") }
                .desktopIcon("Previous file", help: "Previous file (K)")
            if let position {
                Text("File \(position + 1) of \(files.count)").font(studio.secondary.monospacedDigit())
            } else {
                Text("\(files.count) files").font(studio.secondary)
            }
            Button { moveFile(1) } label: { Image(systemName: "chevron.right") }
                .desktopIcon("Next file", help: "Next file (J)")
        }.disabled(files.isEmpty || comparison.commentSheetOpen)
    }

    private func moveFile(_ delta: Int) {
        let matches = visible
        guard !matches.isEmpty else { return }
        let position = matches.firstIndex { $0.indexForDiff == comparison.selectedFile } ?? (delta > 0 ? -1 : 0)
        select(matches[(position + delta + matches.count) % matches.count])
    }

    private func select(_ item: J) {
        guard visible.contains(item), comparison.select(item, model: model) else { return }
        narrowFiles = false
    }

    private func handle(_ action: DiffNavigation.Action, narrow: Bool) -> Bool {
        guard model.terminalOwner.isEmpty, model.confirmation == nil, !model.busy, model.pending == nil,
              !comparison.commentSheetOpen, !showNotes, !showDetails, !showSkipped, !showSummary,
              target.isCurrent(model) else { return false }
        switch action {
        case .file(let delta):
            guard !visible.isEmpty else { return false }
            moveFile(delta)
        case .change(let delta):
            guard !(narrow && narrowFiles), !file.isNull, content["file"] == file,
                  content["content"]["kind"] == "text", fileError.isEmpty else { return false }
            moveRequest = DiffMove(delta: delta)
        case .escape:
            if narrow && narrowFiles {
                narrowFiles = false
            } else if !find.isEmpty {
                find = ""
            } else if !filter.path.isEmpty || !query.isEmpty || reviewFilter != .all {
                clearFilters()
            } else if let closeWorkspace {
                closeWorkspace()
            } else {
                ChangesWindow.close(target)
            }
        }
        return true
    }

    private func manageNotes(_ note: ReviewNote? = nil, remove: Bool = false) {
        guard target.isCurrent(model), !comparison.commentSheetOpen, model.confirmation == nil,
              !model.busy, model.terminalOwner.isEmpty else { return }
        if let note {
            guard commentBlock == nil, notes.contains(note), comparison.verified,
                  comparison.selection?.path == Data(note.path.utf8) else { return }
        }
        editNote = remove ? nil : note
        removeNote = remove ? note : nil
        showNotes = true
    }

    private func jumpToNote() {
        guard !showNotes, !comparison.commentSheetOpen, let note = pendingJump else { return }
        pendingJump = nil
        guard target.isCurrent(model), notes.contains(note), comparison.verified, model.terminalOwner.isEmpty,
              let item = files.first(where: { $0["path"].text.utf8.elementsEqual(note.path.utf8) }),
              item.previewIssue == nil else {
            model.showError("The comment or file is unavailable. Check the saved result and reopen the comment.")
            return
        }
        let anchor = ComparisonSelection.Anchor(side: note.side == "before" ? .before : .after, line: note.start)
        if comparison.select(item, model: model, anchor: anchor) {
            narrowFiles = false
            revealSelection()
        }
    }

    private var finishSummary: some View {
        let context = DecisionContext(model, page: model.page)
        let current = context.current && context.targetMatches && ChangeTarget(context)?.key == target.key
        let original = !target.inspectionOnly && comparison.previous == nil
        return VStack(alignment: .leading, spacing: studio.gap) {
            Text("Review summary").font(.title2.bold()).accessibilityAddTraits(.isHeader)
            if listing.isNull {
                Text("File count unavailable. Check the saved comparison.").foregroundColor(studio.colors.warning)
            } else {
                Text("\(viewed.count) of \(comparison.changedFiles.count) changed files viewed")
                if setupCount > 0 { Text("\(setupCount) unchanged setup files excluded") }
                if !comparison.unavailable.isEmpty {
                    Text("\(comparison.unavailable.count) files without text previews. Inspect their contents separately.")
                        .foregroundColor(studio.colors.warning)
                }
            }
            if !comparison.verified {
                Text("Verification incomplete. Check the saved files before deciding.")
                    .foregroundColor(studio.colors.warning)
            }
            if !comparison.unverified.isEmpty {
                Text("\(comparison.unverified.count) files could not be verified.").foregroundColor(studio.colors.warning)
            }
            if original {
                Text("\(notes.count) open draft comments")
                if !review.feedback.isEmpty { Text("You also have unsent feedback.") }
                Text(verbatim: "Checks · " + (current ? ReviewChecks(context).summary : "Unavailable here. Open the task to check."))
            } else {
                Text("Read-only comparison. Open the current result to review feedback and checks.")
            }
            Text("Viewed marks only track reading. Returning to the task sends nothing.").font(studio.secondary)
            HStack {
                Button("Keep reading") { showSummary = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                if original && target.reviewScope != nil {
                    Button("Return to review actions") {
                        showSummary = false
                        reviewFeedback(edit: false)
                    }.desktopAction(.primary)
                        .disabled(model.busy || model.pending != nil || model.confirmation != nil ||
                                  !model.terminalOwner.isEmpty || !target.isCurrent(model))
                }
            }
        }.padding(studio.inset).frame(width: 440)
    }

    @ViewBuilder private var comparisonNotices: some View {
        let plan = model.state.workspacePlan(for: model.state.row("tasks", target.request["task_id"].text))
        if comparison.progress?.sessionOnly == true {
            Label("Couldn’t save Viewed marks. Changes to the checklist last only in this session.",
                  systemImage: "exclamationmark.triangle").font(studio.secondary).foregroundColor(studio.colors.warning)
        }
        if !plan["edits"].items.isEmpty {
            StudioDisclosure("Agent changes · Review selected starting versions") {
                ScrollView {
                    Text(verbatim: plan.workspaceSummary).font(.callout).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 130)
            }
        }
        PreviewStatus(comparison: comparison)
        if !target.inspectionOnly && comparison.previous == nil {
            ReviewSaveStatus(model: model, target: target).font(.callout)
        }
        if let commentBlock {
            Text(verbatim: commentBlock).font(.callout).foregroundColor(studio.muted).padding(.bottom, 8)
        }
        if !comparison.unverified.isEmpty && comparison.error.isEmpty && fileError.isEmpty {
            HStack {
                Text(target.inspectionOnly ? "Some saved files couldn’t be checked." :
                     comparison.previous == nil ? "Some files couldn’t be checked. Check them again before accepting."
                         : "Some files couldn’t be compared with the last review.").foregroundColor(studio.colors.warning)
                Button("Check again") { comparison.load(model, retry: true) }.desktopAction(.secondary).disabled(comparison.loading)
            }.padding(.bottom, 8)
        }
    }

    private func revealSelection() {
        guard let index = comparison.selectedFile, let item = files.first(where: { $0.indexForDiff == index }),
              !visible.contains(where: { $0.indexForDiff == index }) else { return }
        clearFilters()
        filter.includeSetup = item.unchangedSetup
    }

    private func clearFilters() {
        filter = ChangeFilter()
        reviewFilter = .all
        query = ""
    }

    private var comparisonDetails: some View {
        VStack(alignment: .leading, spacing: 8) {
            if listing.isNull {
                Text(comparison.error.isEmpty ? "Checking the saved result…" : "We couldn’t verify the saved comparison. The number of changes is unknown.")
            } else {
                Text("Search looks inside the files that match your filters.")
                Text("Line endings").font(.headline)
                Text("CRLF marks Windows line endings. No final newline marks a file that ends without a line break. Ignore whitespace hides differences between LF and CRLF.")
                if setupCount > 0 {
                    Text("Turn on Show setup files already present to see the full Git comparison.")
                }
                let base = target.hasSelectedInput ? "Selected input commit" : "Base commit"
                let source = comparison.previous != nil ? "Previous snapshot" : (target.main ? "Starting snapshot" : base)
                Text(verbatim: "\(source) \(listing["baseline"].text)\nResult \(target.request["candidate_hash"].text)")
                    .font(.caption.monospaced()).foregroundColor(studio.muted).textSelection(.enabled)
            }
            Button("Close") { showDetails = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
        }.padding(studio.inset).frame(width: 380)
    }

    private var sidebar: some View {
        DiffNavigator(directories: directories, selection: comparison.selection, viewed: viewed, noteCounts: noteCounts,
                      counts: comparison.verified ? comparison.reviewSummary.counts : [:], select: select) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Label("Changed files", systemImage: "doc.on.doc").font(.headline)
                if !listing.isNull {
                    let count = comparison.changedFiles.count
                    Text("\(viewed.count) of \(count) viewed").font(studio.secondary.monospacedDigit())
                    ProgressView(value: Double(viewed.count), total: Double(max(count, 1)))
                        .accessibilityLabel("Review progress").accessibilityValue("\(viewed.count) of \(count) viewed")
                    counts
                }
                Picker("Show", selection: $reviewFilter) {
                    ForEach(ReviewFilter.allCases, id: \.self) { option in
                        Text(option.rawValue).tag(option)
                    }
                }.accessibilityLabel("Filter by review progress")
                if setupCount > 0 {
                    Toggle("Show setup files already present", isOn: $filter.includeSetup)
                        .fixedSize(horizontal: false, vertical: true)
                        .help("These files were present when work started. Choose All files to include them.")
                }
                searchControls
            }
        }.padding(studio.gap).background(studio.colors.paper)
    }

    @ViewBuilder private var counts: some View {
        if comparison.verified {
            Text(verbatim: comparison.reviewSummary.total(changed: comparison.changedFiles.count))
                .font(studio.secondary.monospacedDigit()).fixedSize(horizontal: false, vertical: true)
            if comparison.summarizing {
                ProgressView("Counting changed lines…").controlSize(.small)
            } else if !comparison.uncounted.isEmpty {
                let next = min(16, comparison.uncounted.count)
                Button(next == 1 ? "Count the next file" : "Count the next \(next) files") {
                    guard target.isCurrent(model), comparison.verified else { return }
                    countLimit = max(countLimit, comparison.reviewSummary.counts.count) + next
                }.desktopAction(.navigation)
            }
        }
        if !comparison.summaryIssue.isEmpty {
            Text("Line counts are incomplete. Check the saved files and try again.").foregroundColor(studio.colors.warning)
            StudioDisclosure("Technical details") { Text(verbatim: comparison.summaryIssue).textSelection(.enabled) }
        }
    }

    @ViewBuilder private var searchControls: some View {
        TextField("Filter by file name or path", text: $filter.path).desktopFind($filteringPath).disabled(listing.isNull)
            .onExitCommand { filter.path = ""; filteringPath = false }
        HStack(spacing: studio.rowGap) {
            TextField("Find in listed files", text: $query).desktopFind($searchingFiles, priority: 1)
                .onSubmit { filter.search = query }
                .onExitCommand { query = ""; filter.search = ""; searchingFiles = false }
                .onChange(of: query) { if $0 != filter.search { filter.search = "" } }
            Button { filter.search = query } label: { Image(systemName: "magnifyingglass") }
                .desktopIcon("Search listed files", help: "Press Return to search both versions of the listed files.")
                .disabled(query.isEmpty)
            DesktopHelp("Search", "Search checks both versions of files that match the path and setup filters. Review filters narrow the results. Binary files, large files and files that fail to load are skipped.")
        }.disabled(listing.isNull)
        if !filter.search.isEmpty {
            HStack {
                Text(searching ? "Searching…" : (visible.count == 1 ? "1 matching file" : "\(visible.count) matching files"))
                Spacer()
                Button("Clear") { filter.search = ""; query = "" }.help("Clear file content search")
            }.font(studio.secondary)
            if let result, result.filter == filter, !result.skipped.isEmpty {
                Button("\(result.skipped.count) couldn’t be searched") { showSkipped = true }
                    .desktopAction(.navigation)
                    .popover(isPresented: $showSkipped) { skippedFiles(result).desktopDialog() }
            }
        }
    }

    private func skippedFiles(_ search: ChangeSearch) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Files skipped during search").font(.headline)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(files, id: \.indexForDiff) { item in
                        if let reason = search.skipped[item.indexForDiff] {
                            Text(verbatim: item["path"].text).textSelection(.enabled)
                            Text(verbatim: reason).foregroundColor(studio.muted)
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 240)
            Button("Close") { showSkipped = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
        }.padding().frame(width: 360)
    }

    private func reviewFeedback(edit: Bool = true) {
        guard target.isCurrent(model), model.confirmation == nil, model.pending == nil, !model.busy,
              model.terminalOwner.isEmpty, !target.inspectionOnly, comparison.previous == nil,
              edit || !comparison.commentSheetOpen else { return }
        showNotes = false
        closeWorkspace?()
        let task = target.request["task_id"].text
        if model.page == .inbox, model.taskID == task, case .request(let id, let destination)? = model.queueFocus,
           model.state.row("attention", id)["action"]["kind"] == "review_result" {
            let item = model.state.row("attention", id)
            guard item["target"] == destination, destination["task_id"] == target.request["task_id"],
                  destination["project_id"].text == target.key[2], model.state.resolves(destination) else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            model.openQueueDecision(item, revision: model.state["revision"].text)
        } else if model.taskID != task || ![.inbox, .decisions].contains(model.page) ||
            !DecisionContext(model, page: model.page).showsResultDecision {
            model.openOverview(.decisions, revision: model.state["revision"].text, project: target.key[2], task: task)
        }
        ChangesWindow.showWorkspace(for: model)
        guard model.taskID == task, [.inbox, .decisions].contains(model.page) else { return }
        let context = DecisionContext(model, page: model.page)
        if context.current, context.showsResultDecision, context.targetMatches, ChangeTarget(context)?.key == target.key,
           !edit || commentBlock == nil {
            comparison.editingFeedback = edit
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
                        if let closeWorkspace { closeWorkspace(); return }
                        let taskID = target.request["task_id"].text
                        if model.taskID != taskID || ![.inbox, .decisions].contains(model.page) {
                            let archived = model.state["tasks"].items.first { $0.id == taskID }?["archived"].flag == true
                            model.openOverview(archived ? .decisions : .inbox, revision: model.state["revision"].text,
                                               project: target.key[2], task: taskID)
                        }
                        if model.taskID == taskID && [.inbox, .decisions].contains(model.page) { ChangesWindow.close(target) }
                    }.desktopAction(.secondary).disabled(model.busy || model.confirmation != nil)
                }
            }.padding()
        } else if listing.isNull {
            ProgressView("Comparing saved files…")
        } else if files.isEmpty {
            let unchanged = target.hasSelectedInput ? "No changes from the selected input commit." : "No changes from the starting version."
            Text(comparison.previous == nil ? unchanged : "No changes from the previous snapshot.")
        } else if searching {
            ProgressView("Searching listed files…")
        } else if file.isNull {
            VStack {
                if setupCount == files.count && !filter.includeSetup {
                    Text("Only setup files already present differ from the starting version.")
                    Button("Show setup files") { clearFilters(); filter.includeSetup = true }.desktopAction(.secondary)
                } else {
                    Text(result?.skipped.isEmpty == false && !filter.search.isEmpty
                         ? "No matches in the files we could search." : "No files match these filters.")
                    Button("Clear filters", action: clearFilters).desktopAction(.secondary)
                }
            }
        } else {
            VStack(alignment: .leading, spacing: 0) {
                fileHeader(file)
                Divider()
                if let reason = file.previewIssue {
                    VStack(alignment: .leading, spacing: 6) {
                        Label("Contents omitted", systemImage: "exclamationmark.triangle").font(.headline)
                        Text(verbatim: reason)
                        Text("Only the file metadata is shown. Line comments are unavailable.")
                        if target.roundComparison != nil {
                            Text("Inspect the file at the recorded commits with a Git viewer before deciding.")
                        } else if target.main {
                            Text("Check the original file separately before deciding. It may have changed since capture.")
                        } else if target.hasSelectedInput {
                            Text("Check both versions in a suitable viewer. After acceptance, Save changed files includes added and modified files. Changes.json lists removals.")
                        } else {
                            Text("Check both versions in a suitable viewer. After acceptance, Save project copy includes the saved result.")
                        }
                    }.padding()
                } else if content["file"] == file {
                    GeometryReader { size in
                        bodyForFile(content["content"], width: size.size.width)
                    }
                } else {
                    ProgressView("Verifying file…").padding()
                }
                Spacer(minLength: 0)
            }
        }
    }

    private func fileHeader(_ item: J) -> some View {
        let path = item["path"].text
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack(spacing: studio.gap) {
                Text(verbatim: path).font(studio.body.monospaced().bold()).textSelection(.enabled)
                    .lineLimit(2).truncationMode(.middle).help(Text(verbatim: path))
                Spacer(minLength: 0)
                Text(verbatim: item["status"].text.capitalized).font(studio.secondary.bold())
                if !item.unchangedSetup {
                    Toggle("Viewed", isOn: Binding(get: { viewed.contains(item.indexForDiff) },
                                                   set: { markViewed($0, item: item) }))
                        .toggleStyle(.checkbox).fixedSize()
                        .disabled(!comparison.verified || comparison.commentSheetOpen ||
                                  !model.terminalOwner.isEmpty || model.busy || model.confirmation != nil || model.pending != nil ||
                                  (item.previewIssue == nil && content["file"] != item))
                        .help("Track your progress. This does not accept the result.")
                }
            }
            if let change = permissionChange { Text(verbatim: change).font(studio.secondary.bold()) }
            Text(verbatim: item.diffMetadata.replacingOccurrences(of: "\n", with: "    "))
                .font(studio.secondary.monospacedDigit()).textSelection(.enabled)
        }.padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
    }

    private func markViewed(_ value: Bool, item: J) {
        guard item == file, model.terminalOwner.isEmpty,
              item.previewIssue != nil || content["file"] == item else { return }
        let matches = visible
        comparison.setViewed(value, item: item, model: model)
        guard reviewFilter == .unviewed, value, viewed.contains(item.indexForDiff), matches.count > 1,
              let position = matches.firstIndex(of: item) else { return }
        select(matches[(position + 1) % matches.count])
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

    @ViewBuilder private func bodyForFile(_ value: J, width: CGFloat) -> some View {
        let before = value["before"].text, after = value["after"].text
        if before.utf8.elementsEqual(after.utf8) {
            Text(before.isEmpty ? "Empty file. There are no lines to comment on." :
                    "File permissions or type changed. The text is the same, so you can’t add line comments.").padding()
        } else if let selection = comparison.selection {
            let item = file
            let path = file["path"].text
            DiffViewer(path: path, before: before, after: after,
                       usedBytes: review.text.utf8.count, onComment: { note in
                guard target.isCurrent(model), commentBlock == nil, file == item, content["file"] == item,
                      comparison.selectedFile == item.indexForDiff, comparison.selection?.path == Data(path.utf8),
                      comparison.verified, fileError.isEmpty,
                      !comparison.unverified.contains(item.indexForDiff),
                      ReviewNote.payload(review.feedback, notes: review.notes + [note]).utf8.count <= ReviewNote.limit,
                      model.updateReview(target, { $0.notes.append(note) }) else { return false }
                return true
            }, canComment: commentBlock == nil && comparison.verified && !comparison.commentSheetOpen,
                       navigation: selection, width: width, commentPresented: { open in
                if closeWorkspace != nil { comparison.workspaceSheetOpen = open }
            }, notes: notes.filter { $0.path.utf8.elementsEqual(path.utf8) },
                       manage: { manageNotes($0, remove: $1) }, reading: reading, moveRequest: moveRequest, search: $find)
            .id(item.indexForDiff)
        }
    }

    private func loadFile() async {
        guard !Task.isCancelled, target.isCurrent(model) else { return }
        content = .null
        fileError = ""
        find = filter.search
        let item = file
        guard !listing.isNull, !item.isNull, item.previewIssue == nil else { return }
        do {
            let result = try await comparison.selectedPage(item, model: model)
            try Task.checkCancellation()
            guard target.isCurrent(model), file == item else { return }
            content = result
            if !item.unchangedSetup, comparison.reviewSummary.counts[item.indexForDiff] == nil {
                let needed = countLimit - comparison.reviewSummary.counts.count
                await comparison.summarize(model, limit: needed, includeSelection: true)
            }
        } catch {
            guard !Task.isCancelled, target.isCurrent(model), file == item else { return }
            fileError = SavedComparison.message(error)
        }
    }

    private func search(_ scope: ChangeFilter) async {
        guard !Task.isCancelled, scope == filter, target.isCurrent(model) else { return }
        result = nil
        let term = scope.search
        guard !term.isEmpty else { return }
        var found = ChangeSearch(filter: scope)
        for item in scope.candidates(files) {
            guard !Task.isCancelled, target.isCurrent(model), scope == filter else { return }
            if item["preview_kind"].oneOf("binary", "too_large") {
                found.skipped[item.indexForDiff] = item.previewIssue
                continue
            }
            do {
                try Task.checkCancellation()
                let value = try await comparison.fetch(item, model: model)["content"]
                try Task.checkCancellation()
                guard value["kind"] == "text" else {
                    found.skipped[item.indexForDiff] = item.previewIssue ?? "No searchable text."
                    continue
                }
                if await ChangeSearch.matches(value, term: term) {
                    found.indices.insert(item.indexForDiff)
                }
            } catch {
                if Task.isCancelled { return }
                found.skipped[item.indexForDiff] = "Couldn’t verify the file. Check the service and retry."
            }
        }
        guard !Task.isCancelled, scope == filter, target.isCurrent(model) else { return }
        result = found
    }
}

extension J {
    var indexForDiff: Int64 { self["index"].number ?? -1 }
    var diffMetadata: String {
        func version(_ side: String) -> String {
            guard let mode = self[side + "_mode"].number else { return "Absent" }
            guard let bytes = self[side + "_bytes"].number else { return "Unknown size" }
            return "\(bytes) bytes · mode " + String(mode, radix: 8)
        }
        return "Before · " + version("before") + "\nAfter · " + version("after")
    }
    var unchangedSetup: Bool {
        self["setup"] == "unchanged" && self["status"] == "added" &&
            self["before_mode"].isNull && self["after_mode"].number == 0o100644
    }
    var previewIssue: String? {
        switch self["preview_kind"].text {
        case "binary": return "Binary or non-UTF-8 content can’t be shown as text."
        case "too_large": return "This file exceeds the 512 KiB preview limit."
        case "line_limit": return "More than 20,000 lines or a line longer than 16 KiB."
        default: return nil
        }
    }
}

struct ReviewBudget: View {
    @Environment(\.studio) private var studio
    let bytes: Int

    var body: some View {
        if bytes > ReviewNote.limit {
            Text("Your feedback is too long. Remove at least \(bytes - ReviewNote.limit) bytes.")
                .font(.callout).foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
        } else if bytes > ReviewNote.limit * 3 / 4 {
            Text("\(ReviewNote.limit - bytes) bytes left for feedback and comments.")
                .font(.caption.monospacedDigit()).foregroundColor(studio.muted)
        }
    }
}

struct CopyReviewText: View {
    let title, text: String
    @WindowPreferences private var preferences: MacPreferences
    @State private var copied: String?

    var body: some View {
        Button(copied ?? title) {
            copied = preferences.copy(text)
        }.desktopAction(.navigation).onChange(of: text) { _ in copied = nil }
    }
}

@MainActor
struct UnsentReviewDrafts: View {
    @Environment(\.studio) private var studio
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
            let label = taskID == nil ? "Saved drafts" : "Earlier drafts"
            Button("\(label) (\(drafts.count))") { showing = true }
                .desktopAction(.navigation)
                .popover(isPresented: $showing) {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        Label("Saved drafts", systemImage: "text.bubble").font(.title2.bold())
                        Text("Feedback stays on this Mac with its original result. Open the task to finish a current review.")
                            .font(.callout).foregroundColor(studio.muted)
                        ScrollView {
                            VStack(alignment: .leading, spacing: 10) {
                                ForEach(drafts) { form in group(form) }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }.frame(maxHeight: 300)
                        if locked { Text("Finish the current request before discarding feedback.").font(.callout) }
                        Button("Close") { showing = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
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
                .foregroundColor(studio.colors.warning)
        case .uncertain:
            Text("We don’t know if your feedback was sent. Check request status and task history before trying again.")
                .foregroundColor(studio.colors.warning)
        case .failed: Text("Couldn’t save these edits. Copy them before leaving.").foregroundColor(studio.colors.bad)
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
                }.desktopAction(.secondary).disabled(locked || model.readOnly)
            }
            Button("Discard feedback…") { _ = model.discardForm(form) }.desktopAction(.destructive).disabled(locked)
        }
    }
}

@MainActor
struct ReviewNotes: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    var returnToTask: (() -> Void)? = nil
    var jump: ((ReviewNote) -> Void)?
    var initialEdit: ReviewNote?
    var initialRemoval: ReviewNote?
    @Environment(\.dismiss) private var dismiss
    @State private var removing: ReviewNote?
    @State private var editing: ReviewNote?
    @State private var edit = ""
    private var target: ChangeTarget { comparison.target }
    private var locked: Bool {
        !target.isCurrent(model) || model.confirmation != nil || model.busy || model.pending != nil ||
            !model.terminalOwner.isEmpty || model.reviewIssue(target) != nil ||
            target.main || target.inspectionOnly || comparison.previous != nil || (jump != nil && !comparison.verified)
    }

    var body: some View {
        let review = model.review(for: target)
        let notes = review.notes
        let text = review.text
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Label("Review feedback", systemImage: "text.bubble").font(.title2.bold())
                Spacer()
                if editing == nil {
                    Button("Close") { dismiss() }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                }
            }
            ReviewSaveStatus(model: model, target: target)
            Text(target.main ? "These comments are read-only. Copy any feedback you want to keep for a new task." :
                "Review your drafts in the task before sending. Sending feedback can start a run and use credits.")
                .font(.callout).foregroundColor(studio.muted)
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
                            VStack(alignment: .leading, spacing: studio.rowGap) {
                                if let jump {
                                    Button {
                                        guard target.isCurrent(model), comparison.verified,
                                              model.review(for: target).notes.contains(note) else { return }
                                        jump(note)
                                        dismiss()
                                    } label: { Text(verbatim: note.location).multilineTextAlignment(.leading) }
                                    .desktopAction(.navigation).disabled(!comparison.verified)
                                    .accessibilityLabel("Go to " + note.location)
                                    Text(verbatim: note.text).textSelection(.enabled)
                                } else {
                                    Text(verbatim: note.formatted).textSelection(.enabled)
                                }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                            Button("Edit") { edit = note.text; editing = note }.desktopAction(.navigation).disabled(locked)
                                .accessibilityLabel("Edit draft on " + note.location)
                            Button { removing = note } label: {
                                Image(systemName: "trash")
                            }.desktopAction(.destructive).disabled(locked)
                                .desktopIcon("Remove draft on " + note.location)
                        }.padding(.vertical, 4)
                    }
                }.frame(maxHeight: 260)
                if locked { Text("Finish the current request or reconnect before editing drafts.").font(.caption) }
            } else { Text("No unsent feedback remains.").foregroundColor(studio.muted) }
        }
        .desktopDialog()
        .onAppear {
            if let initialEdit, notes.contains(initialEdit) {
                edit = initialEdit.text
                editing = initialEdit
            }
            if let initialRemoval, notes.contains(initialRemoval) { removing = initialRemoval }
        }
        .interactiveDismissDisabled(editing != nil)
        .alert(item: $removing) { note in
            Alert(title: Text("Remove draft comment?"), message: Text(verbatim: note.location),
                  primaryButton: .cancel(Text("Keep draft")), secondaryButton: .destructive(Text("Remove comment")) {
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
        if stale { Text("This draft changed. Copy your edit before closing.").foregroundColor(studio.colors.warning) }
        HStack {
            Button("Cancel") { editing = nil }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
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
        return value
    }

    func canInspectDelivery(_ model: DesktopModel) -> Bool {
        guard !main, !inspectionOnly, isCurrent(model), !model.state.agentCheckTaskIDs.contains(key[3]),
              model.state.workspacePlan(for: model.task)["task_branch"].validTaskBranch, model.deliveryClient != nil,
              model.task["archived"] == false, model.taskID == key[3], model.projectID == key[2], model.page == .inbox || model.page == .decisions,
              !model.state.endBlocksWork(model.task), model.task.acceptedDeliveryTarget.sameDeliveryTarget(deliveryRequest)
        else { return false }
        let context = DecisionContext(model, page: model.page)
        return context.current && context.targetMatches && context.acceptedResult && ChangeTarget(context)?.key == key
    }
}

@MainActor
struct WorkspaceComparisonCheck: View {
    let context: DecisionContext
    let snapshot: J
    let accepted: Bool
    @State private var checking = false
    @State private var message = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button("Compare workspace with saved files") { checking = true }
                .desktopAction(.secondary).disabled(checking || !snapshot.present || context.model.readOnly)
            if checking { ProgressView("Checking files…").controlSize(.small) }
            if !message.isEmpty { Text(verbatim: message).textSelection(.enabled) }
        }
        .task(id: checking) {
            guard checking else { return }
            defer { checking = false }
            message = ""
            do {
                let body: J = ["kind": "snapshot_verify", "snapshot_id": snapshot]
                let reply = try await context.model.read("/api/operation", body: body)["result"]
                guard context.current, !Task.isCancelled else { return }
                if accepted {
                    guard reply["verified"].flag else { throw DesktopError.invalid }
                    if reply["live_drift"].isNull {
                        message = "Saved files verified. The current workspace could not be compared."
                        return
                    }
                }
                let changed = accepted ? reply["live_drift"].flag : !reply["verified"].flag
                if !changed {
                    message = "The workspace matched the saved files at the last check."
                } else if accepted {
                    message = "The workspace differs from the verified accepted files."
                } else {
                    message = context.main ? "Main changed. Refresh Main and inspect the new version." :
                        "The workspace changed. To exclude later edits, choose only the saved version."
                }
            } catch {
                if !Task.isCancelled { message = "Couldn’t compare these files. Refresh the task and check the workspace before deciding." }
            }
        }
    }
}
