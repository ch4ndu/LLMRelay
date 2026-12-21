import SwiftUI

enum QueueReadiness: String, CaseIterable {
    case eligible = "Ready for final checks"
    case manual = "Waiting for you to start"
    case waiting = "On hold"
    case unknown = "Status unknown"
}

struct QueuePreview {
    struct Entry: Identifiable {
        let task: J
        let readiness: QueueReadiness
        let reason: String
        let agentCheck: Bool
        let position: Int?
        var id: String { task.id }
        var prepareOnly: Bool { task["attention"] == "run_next_requested" }
        var exception: String? {
            if prepareOnly { return agentCheck ? "Agent check · Prepare only" : "Prepare only" }
            if agentCheck { return "Agent check" }
            if task["task_access"]["state"] == "active" { return "Full access" }
            return nil
        }
    }

    let rows: [Entry]
    let limits: J
    let warnings: [J]

    @MainActor init(model: DesktopModel, project: J) {
        self.init(state: model.state, project: project, access: model.teamAccess(project),
                  restoreHeld: model.workspaceIndex.restoreHeld)
    }

    init(state: J, project: J, access: TeamAccess?, restoreHeld: Bool) {
        limits = project["run_controls"]
        warnings = state["attention"].items.filter {
            $0["target"]["project_id"].text == project.id &&
                ($0.id.hasPrefix("codex_capacity:") || $0.id.hasPrefix("provider_failure_hold:"))
        }
        let tasks = state["tasks"].items.filter { $0["project_id"].text == project.id }
        let byID = Dictionary(tasks.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let decisions = Dictionary(grouping: state["decisions"].items, by: { $0["subject"]["task_id"].text })
        let checks = state.agentCheckTaskIDs
        var position = 0
        rows = tasks.compactMap { task in
            guard task["lifecycle"] == "ready", !task["archived"].flag else { return nil }
            let check = checks.contains(task.id)
            if !check { position += 1 }
            let queue = TicketQueueState(task: task, project: project, decisions: decisions[task.id] ?? [], access: access)
            let decision = queue.decision
            let blocker = decision["primary_blocker"]
            var readiness = restoreHeld ? QueueReadiness.waiting : queue.queueReadiness
            let reason: String
            if restoreHeld {
                reason = "Database restore on hold. Review recovery in Diagnostics."
            } else if readiness == .manual && check {
                reason = "This agent check can run with approval. Review it in Project setup."
            } else if readiness == .manual, let dependency = task["dependencies"].items
                        .compactMap({ byID[$0["task_id"].text] }).first(where: { $0["lifecycle"] != "done" }) {
                // Manual mode stops the scheduler before it evaluates dependencies.
                readiness = .waiting
                reason = "Manual starts · Waiting for “\(dependency["title"].text)” to finish."
            } else if readiness == .manual {
                reason = task["workspace_mode"] == "main_checkout"
                    ? "Original folder tasks need Automatic starts. Final checks are pending."
                    : "Choose Prepare this task only in Task settings or switch the queue to Automatic."
            } else if readiness == .unknown {
                reason = "Refresh the board to check this task."
            } else if decision["reason_code"] == "scheduler.dependency_incomplete",
                      blocker["code"] == decision["reason_code"],
                      let dependency = byID[blocker["evidence"]["task_id"].text] {
                reason = "Waiting for “\(dependency["title"].text)” to finish."
            } else {
                reason = queue.progress.message
            }
            return Entry(task: task, readiness: readiness, reason: reason, agentCheck: check, position: check ? nil : position)
        }
    }

    var counts: String {
        let groups = Dictionary(grouping: rows, by: \.readiness)
        var text = "\(rows.count) queued · \(groups[.eligible]?.count ?? 0) ready for final checks"
        if let manual = groups[.manual] { text += " · \(manual.count) waiting for you" }
        if let waiting = groups[.waiting] { text += " · \(waiting.count) on hold" }
        if let unknown = groups[.unknown] { text += " · \(unknown.count) unknown" }
        return text
    }

    var summary: String {
        var lines = [counts, QueueLimits.status(limits), QueueLimits.counts(limits)]
        if !warnings.isEmpty { lines.append("Review \(warnings.count) provider alerts in Queue preview.") }
        let exceptions = rows.filter { !$0.prepareOnly }.compactMap { row in
            row.exception.map { "• \(row.task["title"].text) · \($0)" }
        }
        if !exceptions.isEmpty { lines += ["Can run even in Manual mode, subject to checks and limits"] + exceptions }
        let preparation = rows.filter(\.prepareOnly).map { "• \($0.task["title"].text) · \($0.exception ?? "")" }
        if !preparation.isEmpty { lines += ["Preparation only · Choose Continue in Decisions to start"] + preparation }
        return lines.filter { !$0.isEmpty }.joined(separator: "\n")
    }
}

@MainActor
struct QueuePreviewButton: View {
    @ObservedObject var model: DesktopModel
    let project: J
    @State private var showing = false
    @State private var afterDismiss: (() -> Void)?

    var body: some View {
        Button("Queue preview") { showing = true }
            .help("Review all queued tasks, provider usage and run limits")
            .sheet(isPresented: $showing, onDismiss: {
                let action = afterDismiss
                afterDismiss = nil
                action?()
            }) {
                QueueSheet(model: model, projectID: project.id) { action in
                    afterDismiss = action
                    showing = false
                }.desktopDialog()
            }
    }
}

@MainActor
private struct QueueSheet: View {
    @ObservedObject var model: DesktopModel
    let projectID: String
    let close: ((() -> Void)?) -> Void
    @State private var editingVersion: J?

    var body: some View {
        let project = model.state.row("projects", projectID)
        let revision = model.state["revision"].text
        let preview = QueuePreview(model: model, project: project)
        let limits = QueueLimits(preview.limits)
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text(editingVersion == nil ? "Queue preview" : "Run limits").font(.title2.bold())
                    Text(verbatim: project["display_name"].text).foregroundColor(.secondary).lineLimit(1)
                }
                Spacer()
                if editingVersion == nil {
                    Button("Run limits…") { editingVersion = project["version"] }
                        .disabled(limits == nil || model.readOnly || model.busy || model.pending != nil)
                }
            }
            Divider()
            if project.isNull || projectID != model.workspaceProjectID || projectID != model.projectID ||
                (editingVersion != nil && editingVersion != project["version"]) {
                Text("This project changed. Close the preview and review the board again.")
                done
            } else if let limits, editingVersion != nil {
                QueueLimitEditor(project: project, original: limits, canSave: !model.readOnly && !model.busy && model.pending == nil,
                                 cancel: { editingVersion = nil }) { draft, reset in
                    let identity = model.identity
                    close {
                        guard identity == model.identity, model.page == .board, model.project == project,
                              model.workspaceProjectID == project.id, model.state["revision"].text == revision else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        let detail = """
                        \(project["display_name"].text)
                        \(draft.effect(previous: preview.limits, reset: reset))
                        \(project["queue_paused"].flag ? "Manual" : "Automatic") starts stay in place. Full access counts toward automatic starts. Running work continues.

                        Current queue
                        \(preview.summary)

                        \(project["repository_path"].text)
                        """
                        model.submit("/api/command", body: draft.command(project: project, reset: reset),
                                     confirm: "Apply run limits", detail: detail)
                    }
                }
            } else {
                Text(preview.counts).fontWeight(.semibold)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 12) {
                        if model.readOnly { Text("Saved status only. Reconnect and refresh before making changes.").foregroundColor(.orange) }
                        Text((project["queue_paused"].flag ? "Manual" : "Automatic") + " · " + QueueLimits.status(preview.limits))
                        if limits?.enabled == true {
                            Text(QueueLimits.counts(preview.limits))
                            Text("Tasks compete for the remaining starts and available slots. Final checks can change who starts next.")
                        } else if limits == nil {
                            Text("Refresh or check for a service update to manage run limits.").foregroundColor(.orange)
                        }
                        Text("Approved agent checks and tasks with Full access can use credits even in Manual mode. Preparing a task alone won’t start it.")
                            .font(.callout).foregroundColor(.secondary)
                        usage(preview)
                        if preview.rows.isEmpty { Text("No tasks are queued. Drafts stay on the board.").font(.headline) }
                        ForEach(QueueReadiness.allCases, id: \.self) { status in
                            let rows = preview.rows.filter { $0.readiness == status }
                            if !rows.isEmpty {
                                Divider()
                                Text(status.rawValue + " (\(rows.count))").font(.headline).accessibilityAddTraits(.isHeader)
                                ForEach(rows) { row in entry(row, revision: revision) }
                            }
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
                Divider()
                done
            }
        }.padding(20).frame(width: 630, height: 530, alignment: .topLeading)
    }

    private var done: some View {
        HStack {
            Button("Refresh") { model.refresh() }.disabled(model.refreshing || model.busy)
            Spacer()
            Button("Done") { close(nil) }.keyboardShortcut(.cancelAction)
        }
    }

    private func entry(_ entry: QueuePreview.Entry, revision: String) -> some View {
        let ticket = model.workspaceTickets.first { $0.id == entry.id }
        let number = entry.position.map { "#\($0)  " } ?? ""
        let badges = [entry.exception, ticket?.teamLabel, ticket?.location].compactMap { $0 }
        return HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: number + entry.task["title"].text).fontWeight(.medium)
                Text(verbatim: badges.joined(separator: " · ")).font(.caption).foregroundColor(.secondary)
                Text(verbatim: entry.reason).font(.callout)
                if entry.prepareOnly { Text("After preparation, choose Continue in Decisions to start.").font(.callout) }
            }
            Spacer(minLength: 6)
            if entry.agentCheck {
                Button("View check") {
                    close { model.openOverview(.decisions, revision: revision, project: projectID, task: entry.id) }
                }
            } else if let ticket {
                Button("Open task") { close { model.openBoardTicket(ticket, revision: revision) } }
            }
        }
    }

    @ViewBuilder private func usage(_ preview: QueuePreview) -> some View {
        let capacity = model.state["resources"]["capacity"]
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Provider usage").font(.headline)
                Spacer()
                Button("View usage") { close { model.openProviders(.usage) } }.desktopAction(.navigation)
            }
            Text("Codex and Claude quota unknown. Run limits do not cap spending.")
            ForEach(model.providerInspections.lastGeminiQuota, id: \.self) { line in Text(verbatim: line) }
            if let used = capacity["occupied_global"].number, let total = capacity["global_processes"].number {
                Text("\(used) of \(total) service process slots in use across all projects.")
                DisclosureGroup("Service capacity by provider") {
                    ProviderCapacityRows(capacity: capacity)
                }
            } else { Text("Service capacity unknown.") }
            ForEach(preview.warnings, id: \.id) { warning in
                HStack {
                    Label(warning["title"].text + " · " + warning["task_title"].text, systemImage: "exclamationmark.triangle")
                    Spacer()
                    Button("Review") { close { model.openAttention(warning["target"], id: warning.id) } }
                }
            }
        }.font(.callout).padding(12).background(Color.secondary.opacity(0.07), in: RoundedRectangle(cornerRadius: 9))
    }
}
