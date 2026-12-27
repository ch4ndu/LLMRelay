import SwiftUI

extension DesktopRequest {
    var cleansWorkspace: Bool { path == "/api/command" && kind == "cleanup_workspace" }
}

private enum CleanupAction: String {
    case delete, discard, retry

    var title: String {
        switch self {
        case .delete: return "Delete task workspaces"
        case .discard: return "Discard accepted result"
        case .retry: return "Retry cleanup"
        }
    }
}

extension J {
    var cleanupQuery: J { ["task_id": self["task_id"], "expected_version": self["expected_version"]] }

    var validCleanupCommand: Bool {
        fields.count == 6 && self["kind"] == "cleanup_workspace" && self["operation_id"].deliveryUUID &&
            self["task_id"].deliveryIdentifier && (self["expected_version"].number ?? 0) > 0 &&
            self["review_key"].validWorkspaceKey &&
            CleanupAction(rawValue: self["action"].text) != nil
    }

    private var validCleanupSize: Bool {
        fields["bytes"] == J.null || (self["bytes"].number ?? -1) >= 0
    }

    var validCleanupSummaries: Bool {
        guard case .array(let rows) = self["workspace_cleanup"] else { return false }
        let tasks = Dictionary(self["tasks"].items.map { ($0.id, $0) }, uniquingKeysWith: { _, _ in J.null })
        var seen = Set<String>()
        for row in rows {
            let id = row["task_id"].text
            guard row.fields.count == 9, seen.insert(id).inserted, let task = tasks[id], row["task_id"].matchesIdentifier(task["id"]),
                  row["project_id"].matchesIdentifier(task["project_id"]), row["version"] == task["version"],
                  (row["version"].number ?? 0) > 0, row["state"].present, row["reason"].isString,
                  row["can_review"] == true || row["can_review"] == false, row.validCleanupSize,
                  let count = row["workspace_count"].number, let left = row["remaining_count"].number,
                  left >= 0, left <= count else { return false }
        }
        return true
    }

    func cleanupSummary(_ task: J) -> J {
        self["workspace_cleanup"].items.first { $0["task_id"].matchesIdentifier(task["id"]) } ?? .null
    }

    func matchesCleanupPreview(_ query: J) -> Bool {
        guard fields.count == 11, self["task_id"].matchesIdentifier(query["task_id"]), self["version"] == query["expected_version"],
              (self["version"].number ?? 0) > 0, self["state"].oneOf("workspace_retained", "cleanup_held"),
              self["reason"].isString, validCleanupSize,
              case .array(let actions) = self["actions"], case .array(let spaces) = self["workspaces"],
              case .array(let dependents) = self["dependents"], case .array(let kept) = self["kept"],
              case .array(let lost) = self["lost"], kept.allSatisfy({ $0.present }), lost.allSatisfy({ $0.present }),
              actions.count <= 1 else { return false }
        if let action = actions.first {
            guard self["state"] == "workspace_retained", self["review_key"].validWorkspaceKey,
                  CleanupAction(rawValue: action.text) != nil, !spaces.isEmpty else { return false }
        } else if fields["review_key"] != J.null { return false }
        var attempts = Set<String>(), paths = Set<String>()
        var total: Int64 = 0
        var measured = !spaces.isEmpty
        for space in spaces {
            guard space.fields.count == 6, space.has("attempt_id", "path", "state"), space["reason"].isString, space.validCleanupSize,
                  attempts.insert(space["attempt_id"].text).inserted, paths.insert(space["path"].text).inserted,
                  case .array(let extras) = space["unexpected"], extras.allSatisfy({ $0.present }) else { return false }
            if let bytes = space["bytes"].number {
                guard bytes <= Int64.max - total else { return false }
                total += bytes
            } else { measured = false }
        }
        guard measured ? self["bytes"].number == total : self["bytes"].isNull else { return false }
        return dependents.allSatisfy { $0.fields.count == 2 && $0.has("task_id", "title") && $0["task_id"] != self["task_id"] }
    }

    func matchesCleanupSummary(_ summary: J) -> Bool {
        summary["can_review"].flag && summary["task_id"].matchesIdentifier(self["task_id"]) &&
            summary["version"] == self["version"] &&
            summary["workspace_count"].number == Int64(self["workspaces"].items.count) &&
            (summary.fields["bytes"] == J.null || summary["bytes"] == self["bytes"])
    }

    func permitsCleanup(_ command: J, summary: J) -> Bool {
        command.validCleanupCommand && matchesCleanupPreview(command.cleanupQuery) &&
            matchesCleanupSummary(summary) && self["state"] == "workspace_retained" &&
            self["review_key"].text.utf8.elementsEqual(command["review_key"].text.utf8) &&
            self["actions"].items.contains(command["action"])
    }

    fileprivate var cleanupSize: String {
        guard let size = self["bytes"].number else { return "Size unknown" }
        return "\(size.formatted()) bytes"
    }

    var cleanupStatus: String { cleanupStatus(size: cleanupSize) }

    fileprivate func cleanupStatus(size: String) -> String {
        let reason = self["reason"].text
        return desktopWords(self["state"].text) + " · " + size +
            "\nWorkspaces remaining: \(self["remaining_count"].number ?? 0) of \(self["workspace_count"].number ?? 0)" +
            (reason.isEmpty ? "" : "\n" + reason)
    }

    var hasUnexpectedFiles: Bool { self["workspaces"].items.contains { !$0["unexpected"].items.isEmpty } }

    func cleanupDetails(task: J, project: J) -> String {
        var lines = [project["display_name"].text + " · " + task["title"].text,
                     "Original folder stays at " + project["repository_path"].text,
                     "Local branches, commits, reports, checks, decision history, pull request links, pushed work and separate copies stay.",
                     "Cleanup can permanently remove files and Git worktree registrations for the attempts below.",
                     desktopWords(self["state"].text) + " · " + cleanupSize, self["reason"].text]
        for space in self["workspaces"].items {
            lines += ["\nAttempt " + space["attempt_id"].text, space["path"].text,
                      desktopWords(space["state"].text) + " · " + space.cleanupSize, space["reason"].text]
            for entry in space["unexpected"].items { lines.append("Unexpected entry · " + entry.text) }
        }
        for item in self["kept"].items { lines.append("Kept · " + item.text) }
        for item in self["lost"].items { lines.append("Lost · " + item.text) }
        for child in self["dependents"].items {
            lines.append("Dependent task · " + child["title"].text + " (" + child["task_id"].text + ")")
        }
        return lines.filter { !$0.isEmpty }.joined(separator: "\n")
    }
}

@MainActor
struct WorkspaceStorage: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                Text("Task workspace storage").font(.title2).accessibilityAddTraits(.isHeader)
                Text("Open a task to check all attempts, including earlier revisions and parallel workspaces.")
                Text("Saved copies still use disk space after task workspaces are removed. Check size measures only the listed workspaces.")
                Button("Refresh") { model.refresh() }.disabled(model.busy)
                let rows = model.state["workspace_cleanup"].items
                if rows.isEmpty { Text("No task workspaces reported.") }
                ForEach(rows.indices, id: \.self) { index in
                    let row = rows[index]
                    let task = model.state.row("tasks", row["task_id"].text)
                    let project = model.state.row("projects", row["project_id"].text)
                    Divider()
                    Text(verbatim: project["display_name"].text + " · " + task["title"].text).font(.headline)
                    WorkspaceSize(model: model, summary: row)
                    Button("Open task history") {
                        model.openOverview(.history, revision: model.binding.revision, project: project.id, task: task.id)
                        if model.page == .history && model.taskID == task.id { model.historySection = .activity }
                    }.disabled(model.busy || project.isNull)
                }
            }.padding()
        }
    }
}

@MainActor
private struct WorkspaceSize: View {
    @ObservedObject var model: DesktopModel
    let summary: J
    @State private var reading: Task<Void, Never>?
    @State private var measurement: String?
    @State private var details = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: summary.cleanupStatus(size: measurement ?? summary.cleanupSize))
            if !details.isEmpty {
                Text(verbatim: details).fixedSize(horizontal: false, vertical: true)
            }
            if (summary["remaining_count"].number ?? 0) > 0 {
                if summary["can_review"].flag && !model.readOnly {
                    Button(reading == nil ? "Check size" : "Checking size…") { checkSize() }
                        .disabled(reading != nil || model.busy || model.confirmation != nil)
                } else if summary["bytes"].isNull {
                    Text("Size unavailable. Refresh after resolving the hold or reconnecting.")
                }
            }
        }
        .textSelection(.enabled)
        .onChange(of: summary) { _ in reset() }
        .onChange(of: model.binding) { _ in reset() }
        .onChange(of: model.readOnly) { _ in reset() }
        .onDisappear { reset() }
    }

    private func reset() {
        reading?.cancel()
        reading = nil
        measurement = nil
        details = ""
    }

    private func checkSize() {
        guard reading == nil, !model.busy, model.confirmation == nil else { return }
        let origin = model.binding
        measurement = nil
        details = ""
        reading = Task { @MainActor in
            defer { if !Task.isCancelled { reading = nil } }
            do {
                let preview = try await model.cleanupPreview(for: summary)
                guard !Task.isCancelled, origin == model.binding else { return }
                let checked = Date().formatted(date: .omitted, time: .shortened)
                let total = preview["bytes"].isNull ? "Total size unavailable" : preview.cleanupSize
                measurement = "Last checked at " + checked + " · " + total
                var lines = preview["workspaces"].items.map { space in
                    space["path"].text + " · " + space.cleanupSize
                }
                if preview["state"] == "cleanup_held" {
                    lines.insert("Cleanup on hold. " + preview["reason"].text, at: 0)
                }
                details = lines.joined(separator: "\n")
            } catch {
                guard !Task.isCancelled, origin == model.binding else { return }
                details = "Size unavailable. Refresh and check again."
            }
        }
    }
}

@MainActor
struct TaskCleanup: View {
    @ObservedObject var model: DesktopModel
    let task: J
    @State private var preview: J = .null
    @State private var reading = false
    @State private var reviewedExtras = false
    @State private var origin: DesktopBinding?

    var body: some View {
        let summary = model.state.cleanupSummary(task)
        if !summary.isNull {
            VStack(alignment: .leading, spacing: 8) {
                Label("Task workspaces", systemImage: "folder").font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: summary.cleanupStatus).textSelection(.enabled)
                if summary["can_review"].flag && model.taskID != task.id && model.page == .history {
                    Button("Review workspaces in Activity") {
                        model.openOverview(.history, revision: model.binding.revision, project: task["project_id"].text, task: task.id)
                        if model.taskID == task.id { model.historySection = .activity }
                    }.disabled(model.busy)
                }
                if summary["can_review"].flag && model.taskID == task.id {
                    Button(reading ? "Checking…" : "Review workspace cleanup…") {
                        let binding = model.binding
                        preview = .null
                        reviewedExtras = false
                        reading = true
                        Task { @MainActor in
                            defer { reading = false }
                            do {
                                let value = try await model.cleanupPreview(for: summary)
                                guard binding == model.binding, model.state.cleanupSummary(task) == summary else {
                                    throw DesktopError.stale
                                }
                                origin = binding
                                preview = value
                            } catch { model.showError(error.localizedDescription) }
                        }
                    }.desktopAction(.secondary).disabled(reading || model.busy || model.readOnly || model.confirmation != nil)
                    if !preview.isNull && origin == model.binding {
                        Text(verbatim: preview.cleanupDetails(task: task, project: model.project))
                            .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                        if preview["actions"].items.isEmpty {
                            Text("Review the workspace status and refresh after resolving the hold. If a cleanup reply is missing, use Check request status first.")
                        } else if preview.hasUnexpectedFiles {
                            Toggle("I reviewed every unexpected entry above and understand these files may be deleted.", isOn: $reviewedExtras)
                        }
                        if let issue = model.cleanupBlock { Text(verbatim: issue) }
                        if preview.matchesCleanupSummary(summary) {
                            ForEach(preview["actions"].items.map(\.text), id: \.self) { name in
                                if let action = CleanupAction(rawValue: name) {
                                    Button(action.title + "…") {
                                        guard origin == model.binding, !preview.hasUnexpectedFiles || reviewedExtras else { return }
                                        model.reviewCleanup(preview, action: name, title: action.title, reviewedExtras: reviewedExtras)
                                        preview = .null
                                        reviewedExtras = false
                                    }.desktopAction(.destructive)
                                        .disabled(model.cleanupBlock != nil || model.busy || (preview.hasUnexpectedFiles && !reviewedExtras))
                                }
                            }
                        }
                    }
                }
            }.onChange(of: model.binding) { _ in
                preview = .null
                reviewedExtras = false
            }.onChange(of: summary) { _ in
                preview = .null
                reviewedExtras = false
            }
        }
    }
}
