import SwiftUI

extension J {
    func dependencyWait(for task: J, source: J) -> String? {
        let target = source.acceptedDeliveryTarget
        guard target.deliveryTargetValid else { return nil }
        let record = delivery(for: target)
        guard !record.isNull || workspacePlan(for: source)["task_branch"].validTaskBranch else { return nil }
        let name = "“\(source["title"].text)”"
        if record["state"] == "merged" {
            let branch = workspacePlan(for: task)["branch"]
            let start = branch.validStartingBranch ? "starting branch “\(branch.text)”" : "starting point"
            return "\(name) merged on GitHub. Check that this task’s \(start) includes the merged changes, then refresh. Argus Prime leaves your checkout unchanged."
        }
        return "\(name) still needs a confirmed merge. Open Changes on that task and review the pull request."
    }
}

enum QueueReadiness: String, CaseIterable {
    case requested = "Start requested"
    case eligible = "Ready for start checks"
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
        let plan: J
        var id: String { task.id }
        var prepareOnly: Bool { task.isolatedTask && task["attention"] == "run_next_requested" }
        var exception: String? {
            guard task.isolatedTask else { return nil }
            if readiness == .requested { return "Start requested" }
            if prepareOnly { return agentCheck ? "Agent check · Prepare only" : "Prepare only" }
            if agentCheck { return "Agent check" }
            if task["task_access"]["state"] == "active" { return task["task_access"].accessTitle }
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
        let starts = Dictionary(grouping: state["start_requests"].items, by: { $0["task_id"].text })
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
            if !task.isolatedTask {
                readiness = .waiting
                reason = queue.progress.message
            } else if let active = starts[task.id]?.first, active["version"] == task["version"], active["reason"].present {
                readiness = .requested
                reason = active["reason"].text
            } else if restoreHeld {
                reason = "A restore is paused. Open Diagnostics to review recovery."
            } else if !check, let issue = state.workspaceRunIssue(for: task) {
                readiness = .waiting
                reason = issue
            } else if readiness == .manual && check {
                reason = "This agent check can run with approval. Review it in Project setup."
            } else if readiness == .manual, let dependency = task["dependencies"].items
                        .compactMap({ byID[$0["task_id"].text] }).first(where: { $0["lifecycle"] != "done" }) {
                // Manual mode stops the scheduler before it evaluates dependencies.
                readiness = .waiting
                reason = "Manual starts · Waiting for “\(dependency["title"].text)” to finish."
            } else if readiness == .manual, let wait = task["dependencies"].items.lazy.compactMap({ row -> String? in
                guard row["verified_at"].isNull, let source = byID[row["task_id"].text] else { return nil }
                return state.dependencyWait(for: task, source: source)
            }).first {
                readiness = .waiting
                reason = wait
            } else if readiness == .manual {
                reason = task["task_access"].waitsForStart ? "Authorized. Open the task to choose Start."
                    : "Open the task to choose Start or Prepare only."
            } else if readiness == .unknown {
                reason = "Refresh the board to check this task."
            } else if blocker["code"] == decision["reason_code"],
                      let wait = Self.workspaceWait(task: task, blocker: blocker, byID: byID, state: state) {
                reason = wait
            } else if decision["reason_code"] == "scheduler.dependency_incomplete",
                      blocker["code"] == decision["reason_code"],
                      let dependency = byID[blocker["evidence"]["task_id"].text] {
                reason = state.dependencyWait(for: task, source: dependency) ?? "Waiting for “\(dependency["title"].text)” to finish."
            } else {
                reason = queue.progress.message
            }
            return Entry(task: task, readiness: readiness, reason: reason, agentCheck: check, position: check ? nil : position,
                         plan: check ? .null : state.workspacePlan(for: task))
        }
    }

    private static func workspaceWait(task: J, blocker: J, byID: [String: J], state: J) -> String? {
        func acceptedLocally(_ owner: J) -> Bool {
            owner.acceptedDeliveryTarget.deliveryTargetValid && state.workspacePlan(for: owner)["task_branch"].validTaskBranch
        }
        let evidence = blocker["evidence"]
        let code = blocker["code"].text
        switch code {
        case "scheduler.repository_claim_active":
            guard let owner = byID[evidence["task_id"].text] else { return nil }
            let title = owner["title"].text
            if blocker["message"].present { return blocker["message"].text }
            if state.parkedTask(owner) {
                return "“\(title)” keeps its workspace without using a task place. Review the folder conflict before starting."
            }
            if acceptedLocally(owner) {
                return "“\(title)” still reserves a workspace. Check the repository and delivery status."
            }
            if owner.mainCheckout { return "Waiting for “\(title)” to release the original folder." }
            if owner.isolatedTask && !owner["workflow"]["allow_parallel"].flag {
                return "“\(title)” is set to Run alone. It must release this repository first."
            }
            return task["workflow"]["allow_parallel"].flag
                ? "Waiting for “\(title)” to release this repository."
                : "Run alone · Waiting for “\(title)” to finish."
        case "scheduler.global_capacity_full", "scheduler.project_capacity_full":
            if blocker["message"].present { return blocker["message"].text }
            let owners = evidence["claims"].items.compactMap { byID[$0["task_id"].text] }.filter { !state.parkedTask($0) }
            guard !owners.isEmpty else { return nil }
            let limit = code == "scheduler.project_capacity_full"
                ? "This project has reached its task limit." : "All app task places are in use."
            if let owner = owners.first(where: acceptedLocally) {
                return "\(limit) Check the remaining activity for “\(owner["title"].text)”."
            }
            let names = owners.map { "“\($0["title"].text)”" }.joined(separator: " and ")
            return "\(limit) \(names) \(owners.count == 1 ? "is" : "are") active in this project."
        default:
            return nil
        }
    }

    var counts: String {
        let groups = Dictionary(grouping: rows, by: \.readiness)
        var text = "\(rows.count) queued · \(groups[.eligible]?.count ?? 0) ready for start checks"
        if let requested = groups[.requested] { text += " · \(requested.count) with Start requested" }
        if let manual = groups[.manual] { text += " · \(manual.count) waiting for you" }
        if let waiting = groups[.waiting] { text += " · \(waiting.count) on hold" }
        if let unknown = groups[.unknown] { text += " · \(unknown.count) unknown" }
        return text
    }

    var summary: String {
        var lines = [counts, QueueLimits.status(limits), QueueLimits.counts(limits)]
        if !warnings.isEmpty { lines.append("Review \(warnings.count) provider alerts in Task queue.") }
        if rows.contains(where: { $0.plan.fields["task_branch"] != nil }) { lines.append(localReviewNotice) }
        for row in rows where row.task.isolatedTask && !row.agentCheck {
            let name = row.plan["branch"].present ? row.plan["branch"].text : "Unconfirmed"
            lines.append("• \(row.task["title"].text) · Separate workspace · \(row.task.taskConcurrency) · Starting branch · \(name)")
        }
        for row in rows where row.task.mainCheckout {
            lines.append("• \(row.task["title"].text) · Original folder · On hold. \(row.reason)")
        }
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
    var label = "Queue"
    @State private var showing = false
    @State private var afterDismiss: (() -> Void)?

    var body: some View {
        Button { showing = true } label: {
            Label(label, systemImage: "list.number")
        }.desktopAction(.secondary)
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
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let projectID: String
    let close: ((() -> Void)?) -> Void
    @State private var editingVersion: J?

    var body: some View {
        let project = model.state.row("projects", projectID)
        let revision = model.state["revision"].text
        let preview = QueuePreview(model: model, project: project)
        let limits = QueueLimits(preview.limits)
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text(editingVersion == nil ? "Task queue" : "Run limits").font(studio.title)
                    Text(verbatim: project["display_name"].text).foregroundColor(studio.muted).lineLimit(1)
                }
                Spacer()
                if editingVersion == nil {
                    Button("Run limits…") { editingVersion = project["version"] }.desktopAction(.secondary)
                        .disabled(limits == nil || model.readOnly || model.busy || model.pending != nil)
                }
            }
            Divider()
            if project.isNull || projectID != model.workspaceProjectID || projectID != model.projectID ||
                (editingVersion != nil && editingVersion != project["version"]) {
                Text("This project changed. Return to the board for the latest queue.")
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
                        \(project["queue_paused"].flag ? "Manual" : "Automatic") starts stay in place. Tasks authorized to start in Manual mode count toward automatic starts. Running work continues.

                        Current queue
                        \(preview.summary)

                        \(project["repository_path"].text)
                        """
                        model.submit("/api/command", body: draft.command(project: project, reset: reset),
                                     confirm: "Apply run limits", detail: detail)
                    }
                }
            } else {
                Text(preview.counts).font(.headline).monospacedDigit()
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: studio.gap) {
                        if model.readOnly {
                            Label("Showing saved information. Reconnect and refresh to make changes.", systemImage: "wifi.slash")
                                .foregroundColor(studio.colors.warning)
                        }
                        VStack(alignment: .leading, spacing: 8) {
                            let manual = project["queue_paused"].flag
                            Text(manual ? "Manual · You choose when to start" : "Automatic · Ready tasks can start on their own")
                                .font(.headline)
                            Text("Each task uses a separate workspace. Run alone waits for the repository to be free. Later starts can also wait behind an earlier eligible Run alone task.")
                            Text(verbatim: "App · " + model.state.taskLimitRow(.null).placeUsage)
                            let row = model.state.taskLimitRow(project["id"])
                            let version = model.state["capacity"]["version"]
                            Text(verbatim: "Project · " + row.placeUsage)
                            let origin = model.binding
                            let issue = model.capacityBlock ?? (model.state.capacityScope(project["id"]) == nil
                                ? "Refresh to verify the current project." : nil)
                            if let issue { Text(verbatim: issue) }
                            TaskLimitMenu(current: row["limit"], scope: project["display_name"].text) { next in
                                close {
                                    guard origin == model.binding, model.project == project else {
                                        model.showError(DesktopError.stale.localizedDescription)
                                        return
                                    }
                                    model.reviewCapacity(project["id"], version: version, limit: next)
                                }
                            }.disabled(issue != nil || model.busy || model.confirmation != nil)
                            Text("Run limits control automatic work separately. Settings → Task limits shows app, project and provider usage.")
                            Text(QueueLimits.status(preview.limits)).fontWeight(.semibold)
                            if limits?.enabled == true {
                                Text(QueueLimits.counts(preview.limits)).monospacedDigit()
                            } else if limits == nil {
                                Text("Refresh or check for a service update to manage run limits.").foregroundColor(studio.colors.warning)
                            }
                            Text("Start requests, approved agent checks and tasks authorized to start when eligible can use credits even in Manual mode. Start needs app and project places and does not count toward automatic starts. Prepare only pauses before agent work.")
                                .font(.callout).foregroundColor(studio.muted)
                            Text(providerPromptNotice).font(.callout).foregroundColor(studio.muted)
                        }.studioCard()
                        if !preview.warnings.isEmpty { usage(preview) }
                        if preview.rows.isEmpty { Text("No tasks are queued. Drafts stay on the board.").font(.headline) }
                        ForEach(QueueReadiness.allCases, id: \.self) { status in
                            let rows = preview.rows.filter { $0.readiness == status }
                            if !rows.isEmpty {
                                Divider()
                                Text(status.rawValue + " (\(rows.count))").font(.headline).accessibilityAddTraits(.isHeader)
                                ForEach(rows) { row in entry(row, revision: revision).studioCard() }
                            }
                        }
                        if preview.warnings.isEmpty { usage(preview) }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(2)
                }
                Divider()
                done
            }
        }.padding(studio.inset).frame(width: 630, height: 460, alignment: .topLeading)
    }

    private var done: some View {
        HStack {
            Button("Refresh") { model.refresh() }.disabled(model.refreshing || model.busy).desktopAction(.secondary)
            Spacer()
            Button("Done") { close(nil) }.keyboardShortcut(.cancelAction).desktopAction(.primary)
        }
    }

    private func entry(_ entry: QueuePreview.Entry, revision: String) -> some View {
        let ticket = model.workspaceTickets.first { $0.id == entry.id }
        let origin = model.binding
        let number = entry.position.map { "#\($0)  " } ?? ""
        let badges = [entry.exception, ticket?.teamLabel, ticket?.location].compactMap { $0 }
        return HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: number + entry.task["title"].text).font(.headline)
                Text(verbatim: badges.joined(separator: " · ")).font(.callout).foregroundColor(studio.muted)
                Text(verbatim: entry.task.taskConcurrency).font(.callout)
                Text(verbatim: entry.reason).font(.callout)
                if !entry.plan.isNull {
                    Text(verbatim: entry.plan.workspaceRunSummary).font(.callout).textSelection(.enabled)
                    if let reason = entry.plan.workspaceReason, !entry.reason.contains(reason) {
                        Text(verbatim: reason).font(.callout)
                    }
                    if model.state.canReviewWorkspace(entry.task) {
                        Button("Review starting branch and setup…") {
                            close { model.openWorkspaceSetup(entry.task, origin: origin) }
                        }.desktopAction(.navigation)
                            .disabled(model.readOnly || model.busy || model.pending != nil || model.hasOpenWork ||
                                      model.preparation != nil || model.confirmation != nil)
                    }
                }
                if entry.prepareOnly { Text("After preparation, choose Continue in Decisions to start.").font(.callout) }
            }
            Spacer(minLength: 6)
            if entry.agentCheck {
                Button("View check") {
                    close { model.openOverview(.decisions, revision: revision, project: projectID, task: entry.id) }
                }.desktopAction(.navigation)
            } else if let ticket {
                Button("Open task") { close { model.openBoardTicket(ticket, revision: revision) } }
                    .desktopAction(.navigation)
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
            Text("Codex and Claude usage is unavailable. Run limits don’t cap spending.")
            ForEach(model.providerInspections.lastGeminiQuota, id: \.self) { line in Text(verbatim: line) }
            if let used = capacity["occupied_global"].number, let total = capacity["global_processes"].number {
                Text("\(used) of \(total) service process slots in use across all projects.")
                StudioDisclosure("Service capacity by provider") {
                    ProviderCapacityRows(state: model.state)
                }
            } else { Text("Service capacity unknown.") }
            ForEach(preview.warnings, id: \.id) { warning in
                HStack {
                    Label(warning["title"].text + " · " + warning["task_title"].text, systemImage: "exclamationmark.triangle")
                    Spacer()
                    Button("Review") { close { model.openAttention(warning["target"], id: warning.id) } }
                }
            }
        }.font(.callout).studioCard()
    }
}
