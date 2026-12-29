import SwiftUI

enum QueueGroup: String, CaseIterable {
    case needsYou = "Needs you", running = "Running", waiting = "Waiting", done = "Just done"
}

struct QueueRun: Equatable {
    let identity: DesktopIdentity
    let project, task, attempt: String
    let repository: J
}

// The selected request and the task's live grid are distinct destinations, even for the same task.
enum QueueFocus: Equatable {
    case list
    case request(String, J)
    case reviewer(String, J, J)
    case serviceCheck(String, J)
    case providerCheck(String, String)
    case prompt(String, J)
    case folder(String)
    case task(String)
    case live(QueueRun)
}

struct QueueEntry: Identifiable {
    let identity: DesktopIdentity
    let group: QueueGroup
    let focus: QueueFocus
    let project: J
    let ticket: WorkspaceTicket?
    let item: J
    let summary: String
    var requestDate: Date?
    var requestNumber: Int?
    var deadline: Date?
    var waitReason: String?

    var id: String {
        switch focus {
        case .list: return "list"
        case .request(let id, _): return "request:" + id
        case .reviewer(let task, let saved, _): return "reviewer:\(task):\(saved["failed_request_id"].text)"
        case .serviceCheck(let task, let check): return "check:\(task):\(check["attempt_id"].text):\(check["check_id"].text)"
        case .providerCheck(let batch, let id): return "provider:\(batch):\(id)"
        case .folder(let id): return "folder:" + id
        case .task(let id): return "task:" + id
        case .prompt(let id, _): return "prompt:" + id
        case .live(let run): return "live:" + run.task
        }
    }

    var taskID: String { ticket?.id ?? "" }
    var projectID: String { project.id }
    var title: String {
        if let ticket { return ticket.task["title"].text }
        if case .providerCheck = focus { return WorkspaceTicket.providerName(item["provider"].text) + " check" }
        if item["title"].present { return item["title"].text }
        return project["display_name"].text
    }
    var subtitle: String {
        let name = project["display_name"].text
        return [name == title ? "" : name, summary].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    func belongs(to scope: String) -> Bool {
        scope.isEmpty || projectID.isEmpty || projectID == scope
    }

    static func permissionStatus(target: J, request: J, task: J, session: J) -> (deadline: Date?, coversPrompt: Bool) {
        guard target["kind"] == "permission_request", request["revision"] == target["request_revision"],
              request.matches(target, "project_id", "task_id", "attempt_id", "session_id") else { return (nil, false) }
        let deadline = request["deadline_at"].timestampDate
        guard request["actionable"].flag, (target["request_revision"].number ?? -1) >= 0,
              request["id"].matchesIdentifier(target["request_id"]),
              task["id"].matchesIdentifier(target["task_id"]), task["project_id"].matchesIdentifier(target["project_id"]),
              task["active_attempt"]["id"].matchesIdentifier(target["attempt_id"]),
              session["id"].matchesIdentifier(target["session_id"]), session.matches(target, "task_id", "attempt_id")
        else { return (deadline, false) }
        let generation = request["role_generation_id"]
        return (deadline, generation.isNull || session["role_generation_id"].matchesIdentifier(generation))
    }

    static func live(_ ticket: WorkspaceTicket, identity: DesktopIdentity) -> Self {
        let run = QueueRun(identity: identity, project: ticket.project.id, task: ticket.id,
                           attempt: ticket.task["active_attempt"].id, repository: ticket.project["repository_identity"])
        return Self(identity: identity, group: .running, focus: .live(run), project: ticket.project,
                    ticket: ticket, item: .null, summary: ticket.teamLabel)
    }
}

struct QueueFilters: Equatable {
    var search = ""
    var workflow = ""
    var priority: Int64?
    var status: QueueGroup?

    func matches(_ row: QueueEntry) -> Bool {
        if let status, status != row.group { return false }
        if let priority, row.ticket?.task["priority"].number != priority { return false }
        if !workflow.isEmpty, row.ticket?.workflow != workflow { return false }
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        if query.isEmpty || row.ticket?.matches(query) == true { return true }
        let target = row.item["target"]
        return [row.title, row.subtitle, row.waitReason ?? "", row.id, row.item.id, row.item["reason"].text,
                row.project["repository_path"].text,
                target["request_id"].text, target["session_id"].text, target["recovery_id"].text]
            .contains { $0.localizedCaseInsensitiveContains(query) }
    }
}

extension WorkspaceTicket {
    var runSummary: String {
        let attempt = task["active_attempt"]
        if task["lifecycle"] == "done" && lane == .queued { return "Repair pending" }
        if task["lifecycle"] == "done" { return "Finished" }
        if !attempt.id.isEmpty { return "Attempted" }
        if task.fields["active_attempt"] == J.null && task["lifecycle"].oneOf("backlog", "ready", "cancelled", "ended") {
            return "Never started"
        }
        return "Run status unavailable"
    }
}

// Resolve the same start and scheduler evidence as taskWait without scanning the whole snapshot per row.
private struct QueueWaits {
    let starts, decisions, plans, ends, deliveries: [String: [J]]

    init(_ state: J) {
        starts = Dictionary(grouping: state["start_requests"].items) { $0["task_id"].text }
        decisions = Dictionary(grouping: state["decisions"].items) { $0["subject"]["task_id"].text }
        plans = Dictionary(grouping: state["workspace_plans"].items) { $0["task_id"].text }
        ends = Dictionary(grouping: state["task_end"].items) { $0["task_id"].text }
        deliveries = Dictionary(grouping: state["deliveries"].items) { $0["target"]["task_id"].text }
    }

    func plan(for task: J) -> J {
        plans[task.id]?.first {
            $0["task_id"].text.utf8.elementsEqual(task.id.utf8) && $0["version"] == task["version"]
        } ?? .null
    }

    func reason(for ticket: WorkspaceTicket) -> String? {
        let task = ticket.task
        if let rows = ends[ticket.id], rows.count == 1, let end = TaskEnd(rows[0], task: task), end.phase == .held {
            return end.row["reason"].text
        }
        if let start = starts[ticket.id]?.first, start["version"] == task["version"], start["reason"].present {
            return start["reason"].text
        }
        let decision = TicketQueueState(task: task, project: ticket.project, decisions: decisions[ticket.id] ?? []).decision
        let blocker = decision["primary_blocker"]
        if blocker["code"] == decision["reason_code"], blocker["message"].present { return blocker["message"].text }
        if task["progress"]["waiting_reason"].present { return task["progress"]["waiting_reason"].text }
        let target = task.acceptedDeliveryTarget
        if target.deliveryTargetValid,
           let delivery = deliveries[ticket.id]?.first(where: { $0["target"].sameDeliveryTarget(target) }),
           delivery["state"] == "rework", delivery["reason"].present { return delivery["reason"].text }
        return nil
    }
}

@MainActor
extension DesktopModel {
    var queueEntries: [QueueEntry] {
        guard let identity else { return [] }
        let tickets = workspaceIndex.tickets
        let byID = Dictionary(tickets.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let projects = state["projects"].items
        let projectByID = Dictionary(projects.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let sessions = Dictionary(state["active_sessions"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let requests = Dictionary(state["permission_requests"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var entries = [QueueEntry]()
        var covered = Set<String>()
        var prompts = Set<String>()
        for item in state["attention"].items {
            let target = item["target"]
            let project = projectByID[target["project_id"].text] ?? .null
            let task = target["task_id"].text
            let ticket: WorkspaceTicket? = byID[task].flatMap { $0.project.id == project.id ? $0 : nil }
            if let ticket {
                if item.isAutomaticWait || (item["action"]["kind"] == "review_plan" && ticket.task.automaticTaskStep != nil) {
                    continue
                }
                covered.insert(ticket.id)
                if target["kind"] == "session" { prompts.insert(target["session_id"].text) }
            }
            var summary = ticket == nil ? item["action"]["label"].text : item["title"].text
            if let ticket, item["action"]["kind"] == "review_plan", target["phase"] == "awaiting_plan_approval" {
                summary = ticket.task.targetPlanLabel(ticket.targetNotice)
            }
            var deadline: Date?
            if target["kind"] == "permission_request" {
                let session = sessions[target["session_id"].text] ?? .null
                let role = desktopWords(session["role"].text)
                let shortID = String(target["request_id"].text.suffix(8))
                summary = [summary, role, shortID].filter { !$0.isEmpty }.joined(separator: " · ")
                if let request = requests[target["request_id"].text] {
                    let status = QueueEntry.permissionStatus(target: target, request: request,
                                                             task: ticket?.task ?? .null, session: session)
                    deadline = status.deadline
                    if status.coversPrompt { prompts.insert(session.id) }
                }
            }
            entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .request(item.id, target),
                                      project: project, ticket: ticket, item: item, summary: summary, deadline: deadline))
        }
        let checkNames = Dictionary(state["trip_checks"].items.map { ($0.id, $0["check_key"].text) },
                                    uniquingKeysWith: { first, _ in first })
        let checks = Dictionary(grouping: state["trip_task_verification"].items.filter {
            $0.has("attempt_id", "check_id") && $0["authorization"]["source"] == "service_check" &&
                $0["authorization"]["action_state"] == "actionable" &&
                ($0["authorization"]["authorized"] == false || $0["authorization"]["state"] == "pending")
        }, by: { $0["attempt_id"].text })
        for batch in state["provider_validation"]["batches"].items {
            for check in batch["checks"].items {
                let status = check["state"]
                let group: QueueGroup
                if status.oneOf("delivery_unknown", "failed") { group = .needsYou }
                else if status == "running" { group = .running }
                else if status.oneOf("pending", "reserved", "cancel_requested") { group = .waiting }
                else { continue }
                let label = [check["model"].text, desktopWords(status.text)].filter { !$0.isEmpty }.joined(separator: " · ")
                entries.append(QueueEntry(identity: identity, group: group, focus: .providerCheck(batch.id, check.id),
                                          project: .null, ticket: nil, item: check, summary: label))
            }
        }
        for project in projects {
            let original = workspaceIndex.byProject[project.id]?.contains { $0.originalFolder && $0.column == .todo } == true
            if let issue = teamAccess(project, original: original).folderIssue {
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .folder(project.id),
                                          project: project, ticket: nil, item: .null, summary: issue))
            }
        }
        let waits = QueueWaits(state)
        for ticket in tickets {
            if let replacement = ReviewReplacement(task: ticket.task, in: state) {
                let revision = ticket.task["active_attempt"]["progression"]["revision"]
                let focus = QueueFocus.reviewer(ticket.id, replacement.binding, revision)
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: focus, project: ticket.project,
                                          ticket: ticket, item: replacement.binding, summary: replacement.stage + " · No verdict"))
                covered.insert(ticket.id)
            }
            for check in checks[ticket.task["active_attempt"].id] ?? [] {
                guard check.fields["task_id"] == nil || check["task_id"] == ticket.task["id"] else { continue }
                let name = checkNames[check["check_id"].text] ?? ""
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .serviceCheck(ticket.id, check),
                                          project: ticket.project, ticket: ticket, item: check,
                                          summary: "Review service check · " + (name.isEmpty ? check["check_id"].text : name)))
                covered.insert(ticket.id)
            }
            for session in ticket.sessions where session["status"] == "running" && !prompts.contains(session.id) &&
                !session["native_prompt"].isNull && !session["native_prompt"]["dismissed"].flag && session.promptMatchesCurrentRun {
                entries.append(QueueEntry(identity: identity, group: .needsYou,
                                          focus: .prompt(session.id, session["role_generation_id"]), project: ticket.project,
                                          ticket: ticket, item: session, summary: "Check the \(desktopWords(session["role"].text)) terminal"))
                covered.insert(ticket.id)
            }
            if ticket.lane == .attention && !covered.contains(ticket.id) {
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .task(ticket.id),
                                          project: ticket.project, ticket: ticket, item: .null, summary: ticket.status,
                                          waitReason: waits.reason(for: ticket)))
                covered.insert(ticket.id)
            }
            if hasQueueTerminal(ticket) {
                entries.append(.live(ticket, identity: identity))
                continue
            }
            guard !covered.contains(ticket.id) else { continue }
            let group: QueueGroup
            switch ticket.lane {
            case .attention: continue
            case .draft, .queued: group = .waiting
            case .done: group = .done
            case .running:
                group = ticket.task["progress"]["waiting_reason"].present ? .waiting : .running
            }
            var wait = group == .waiting ? waits.reason(for: ticket) : nil
            var summary = wait ?? ticket.status
            if group == .done && !ticket.timestamp.isEmpty { summary += " · " + ticket.timestamp }
            if group == .waiting, ticket.task.isolatedTask {
                let plan = waits.plan(for: ticket.task)
                if ticket.task["lifecycle"].oneOf("backlog", "ready") && plan["reserved_base"].present {
                    if let issue = state.workspaceRunIssue(for: ticket.task) {
                        wait = issue
                        summary = issue + " · " + summary
                    } else {
                        summary = "Fresh plan · " + summary
                    }
                } else if plan["needs_review"].flag {
                    wait = plan.workspaceReason ?? "Review workspace changes"
                    summary = "Review workspace changes · " + summary
                }
                if plan["branch"].present { summary += " · Starting branch · " + plan["branch"].text }
            }
            entries.append(QueueEntry(identity: identity, group: group, focus: .task(ticket.id),
                                      project: ticket.project, ticket: ticket, item: .null, summary: summary, waitReason: wait))
        }
        return TaskAttention(state: state, tickets: tickets).orderedQueue(entries)
    }

    func hasQueueTerminal(_ ticket: WorkspaceTicket) -> Bool {
        ticket.sessions.contains {
            $0["status"] == "running" && $0["setup_operation_id"].isNull &&
                preparationWatch($0, projectID: ticket.project.id) != nil
        }
    }
}

@MainActor
struct FocusQueue: View {
    @ObservedObject var model: DesktopModel
    let connected: Bool
    @Environment(\.studio) private var studio
    @State private var sidebarHidden = false
    @AppStorage("queue.sidebar.width.comfortable") private var comfortableWidth: Double?
    @AppStorage("queue.sidebar.width.trim") private var trimWidth: Double?
    @AppStorage("queue.sidebar.width.compact") private var compactWidth: Double?
    @AppStorage("queue.sidebar.width.dense") private var denseWidth: Double?

    private var savedWidth: Binding<Double?> {
        switch studio.density {
        case .comfortable: return $comfortableWidth
        case .trim: return $trimWidth
        case .compact: return $compactWidth
        case .dense: return $denseWidth
        }
    }

    private var filters: QueueFilters { model.ticketFilters.queue }

    var body: some View {
        let entries = model.queueEntries
        let visible = entries.filter { $0.belongs(to: model.workspaceProjectID) && filters.matches($0) }
        let selected = visible.first {
            $0.focus == model.queueFocus && $0.taskID == model.taskID && $0.projectID == model.projectID
        }
        let origin = model.binding
        WorkspaceSplit(name: "Queue sidebar", fraction: studio.metrics.queueSidebarFraction,
                       bounds: studio.metrics.queueSidebarBounds, minimumDetail: 480,
                       savedWidth: savedWidth, hidden: $sidebarHidden, controlsDisabled: !model.terminalOwner.isEmpty) {
            QueueSidebar(model: model, rows: visible, total: entries.count, selected: selected,
                         hidden: $sidebarHidden, origin: origin)
        } detail: {
            if let selected {
                QueueDetail(model: model, row: selected, revision: origin.revision)
                    .id(selected.id)
            } else {
                empty(visible: visible, total: entries.count)
            }
        }
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
        .reviewTicketFolder(model, project: model.project)
        .onChange(of: selected?.focus) { focus in
            if focus == nil, model.binding == origin, origin.queue != nil, origin.queue != .list {
                model.clearQueueSelection()
            }
        }
    }

    private func empty(visible: [QueueEntry], total: Int) -> some View {
        ScrollView {
            emptyActions(visible: visible, total: total)
        }
    }

    private func emptyActions(visible: [QueueEntry], total: Int) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if connected, total == 0, filters == QueueFilters(), model.identity != nil,
               !model.reconnecting, model.pending == nil, !model.hasOlderJournal,
               model.storageAvailable, model.formsAvailable, !model.workspaceIndex.restoreHeld {
                StudioArtwork(artwork: .lookout, size: 76)
            }
            if model.state["projects"].items.isEmpty {
                Text("Add your first project").font(studio.title)
                Text("Choose a Git folder on this Mac to review its branch and local changes.")
                Button("Add project…") { model.addProject() }.desktopAction(.primary)
            } else if !visible.isEmpty {
                Text("Choose an item").font(studio.title)
                Text("Select a request or task to see its details.")
            } else if total > 0 || filters != QueueFilters() {
                Text("No matching items").font(studio.title)
                Button("Show all projects and clear filters") {
                    model.openQueue(project: "")
                    if model.workspaceProjectID.isEmpty && model.queueFocus == .list {
                        model.ticketFilters.queue = QueueFilters()
                    }
                }.desktopAction(.secondary)
            } else {
                Text("Queue").font(studio.title)
                Text("No tasks or requests are listed. Review projects, drafts and setup in Tasks.")
                Button("Open Tasks") { model.filterWorkspace(model.visibleProjectID) }.desktopAction(.secondary)
            }
            Button("Sessions and permissions") {
                model.openOverview(.sessions, revision: model.state["revision"].text, project: model.visibleProjectID)
            }.desktopAction(.navigation)
        }.padding(studio.inset).frame(maxWidth: .infinity, alignment: .topLeading)
    }
}

@MainActor
private struct QueueDetail: View {
    @ObservedObject var model: DesktopModel
    let row: QueueEntry
    let revision: String
    @Environment(\.studio) private var studio

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        if let task = model.queueWatchTaskID, task == row.taskID, case .live = row.focus {
            VStack(alignment: .leading, spacing: studio.gap) {
                heading.padding(.horizontal, studio.inset).padding(.top, studio.gap)
                RunningTerminals(model: model, taskID: task)
            }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else if let ticket = row.ticket, let target = context.queueReviewTarget(row) {
            QueueReview(context: context, row: row, target: target) {
                heading
            } details: {
                TaskPlaces(state: model.state, task: ticket.task)
                LocalReviewCommits(model: model, task: ticket.task)
                if case .request(let id, _) = row.focus {
                    requestDetails(id)
                }
                taskLinks(ticket)
            }.id(target.key)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.inset) {
                    heading
                    if let ticket = row.ticket {
                        taskDetail(ticket)
                    } else if case .providerCheck(let batch, let id) = row.focus {
                        Text(verbatim: row.summary).font(.headline)
                        if row.item["reason"].present { Text(verbatim: row.item["reason"].text).textSelection(.enabled) }
                        Text(verbatim: "Batch \(batch)\nCheck \(id)").font(.callout.monospaced()).textSelection(.enabled)
                        Text("Open Earlier checks that need attention to refresh a check or review cancellation.")
                        Button("Open Agent checks") {
                            model.openOverview(.diagnostics, revision: revision, project: "")
                            if model.page == .diagnostics { model.diagnosticSection = .agents }
                        }.desktopAction(.primary)
                        Button("AI tools") { model.openSettings(.tools) }.desktopAction(.navigation)
                    } else if case .folder = row.focus {
                        Text(verbatim: row.summary).textSelection(.enabled)
                        Button("Review project folder") {
                            model.openOverview(.projects, revision: revision, project: row.projectID)
                            if model.page == .projects && model.projectID == row.projectID {
                                model.projectSetupPanel = "Repository"
                            }
                        }.desktopAction(.primary)
                    } else {
                        ProjectNotice(model: model, item: row.item, revision: revision, focused: true)
                        if row.item["target"].isNull {
                            Button("Open Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.secondary)
                        }
                    }
                }.padding(studio.inset + 6).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var heading: some View {
        let owner = row.project["display_name"].text
        let agent = row.ticket?.teamLabel ?? ""
        let label = [owner, agent].filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(verbatim: label.isEmpty ? "Argus Prime" : label).foregroundColor(studio.muted)
                    .lineLimit(model.queueWatchTaskID == nil ? nil : 2)
                Spacer()
                if row.ticket != nil {
                    Menu("Task") {
                        Button("Open task") { open(.inbox) }
                        Button("Decisions") { open(.decisions) }
                        Button("Sessions and permissions") { open(.sessions) }
                        Button("Task settings") { open(.tickets) }
                        Button("History") { open(.history) }
                        Button("Copy task ID") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(row.taskID, forType: .string)
                        }
                    }.fixedSize().disabled(!model.terminalOwner.isEmpty)
                }
            }
            Text(verbatim: row.title).font(studio.title).accessibilityAddTraits(.isHeader)
                .lineLimit(model.queueWatchTaskID == nil ? nil : 2).textSelection(.enabled).help(row.title)
            if let ticket = row.ticket {
                TargetReviewEntry(model: model, task: ticket.task)
            }
            if case .live = row.focus, let ticket = row.ticket {
                HStack {
                    Text(verbatim: ticket.status).foregroundColor(studio.muted).lineLimit(2)
                    Spacer()
                    Button("Session details") { open(.sessions) }.disabled(!model.terminalOwner.isEmpty)
                    Button("Task controls") { open(.decisions) }.disabled(!model.terminalOwner.isEmpty)
                    if model.queueWatchTaskID == ticket.id, let end = model.state.taskEnd(for: ticket.task),
                       end.review(in: model.state, task: ticket.task, project: ticket.project) != nil {
                        EndTaskControls(model: model, task: ticket.task, project: ticket.project).reviewButton(end)
                            .help(model.endEditBlock ?? "Review ending this task")
                    }
                }
            }
        }
    }

    @ViewBuilder private func taskDetail(_ ticket: WorkspaceTicket) -> some View {
        if row.group == .waiting || ticket.task["lifecycle"] == "ready" {
            WorkspacePlanSummary(model: model, task: ticket.task)
        } else {
            TaskPlaces(state: model.state, task: ticket.task)
        }
        switch row.focus {
        case .request(let id, let target):
            if row.group != .waiting && ticket.task["lifecycle"] != "ready" {
                LocalReviewCommits(model: model, task: ticket.task)
            }
            Text(verbatim: row.summary).font(.title3.bold()).textSelection(.enabled)
            if row.item["reason"].present {
                Text(verbatim: row.item["reason"].text).textSelection(.enabled)
            }
            if row.item["action"]["kind"] == "answer_question", target["kind"] == "session",
               model.state.resolves(target), target["attempt_id"] == ticket.task["active_attempt"]["id"] {
                QueueQuestion(model: model, target: target)
                    .id([target["attempt_id"].text, target["session_id"].text, target["role_generation_id"].text])
            }
            if row.item["action"]["kind"] == "review_result" {
                Text("The current result can’t be verified here. Refresh or open Decisions to review the saved evidence.")
                    .foregroundColor(studio.colors.warning)
            }
            if !target.isNull && model.state.resolves(target) {
                Button(actionLabel) {
                    model.openQueueDecision(row.item, revision: revision)
                }.desktopAction(.primary)
            } else {
                Label("This request has no current action. Refresh or inspect its history.", systemImage: "info.circle")
            }
            requestDetails(id)
        case .reviewer:
            if let replacement = ReviewReplacement(task: ticket.task, in: model.state) {
                Label(replacement.stage, systemImage: "exclamationmark.triangle").font(.title3.bold())
                Text(verbatim: replacement.failure)
                Text("You can wait or review the cost and authorize one independent reviewer for the saved result.")
                Text(verbatim: "Failed request · " + row.item["failed_request_id"].text).textSelection(.enabled)
                Button("Review in Decisions") { open(.decisions) }.desktopAction(.primary)
            }
        case .serviceCheck:
            Text(verbatim: row.summary).font(.title3.bold())
            Text("Argus Prime runs this check. Review the command and folder before you decide.")
            Text(verbatim: row.item["check_id"].text).font(.callout.monospaced()).textSelection(.enabled)
            Button("Review service check") { open(.decisions) }.desktopAction(.primary)
        case .prompt:
            Text(verbatim: row.summary).font(.title3.bold())
            Button("Open waiting session") {
                guard model.state.row("active_sessions", row.item.id) == row.item else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.openOverview(.sessions, revision: revision, project: row.projectID, task: ticket.id, session: row.item.id)
            }.desktopAction(.primary)
        case .task:
            Text(verbatim: ticket.status).font(.title3.bold())
            if let end = model.state.taskEnd(for: ticket.task), end.hasIntent {
                if end.row["reason"].present { Text(verbatim: end.row["reason"].text).textSelection(.enabled) }
            } else if ticket.task["lifecycle"] == "ready" {
                waiting(ticket)
            } else if ticket.task["progress"]["waiting_reason"].present {
                Text(verbatim: ticket.task["progress"]["waiting_reason"].text).textSelection(.enabled)
            } else if ticket.task["description"].present {
                Text(verbatim: ticket.task["description"].text).textSelection(.enabled)
            }
            if row.group == .needsYou {
                Button("Review in Decisions") { open(.decisions) }.desktopAction(.primary)
            } else {
                Button("Open task") { open(.inbox) }.desktopAction(.primary)
            }
        case .live, .folder, .list, .providerCheck:
            Text("Live output is unavailable. Open Sessions to check recorded activity.")
        }
        taskLinks(ticket)
    }

    @ViewBuilder private func requestDetails(_ id: String) -> some View {
        HeldTasks(model: model, item: row.item, revision: revision)
        StudioDisclosure("Request details") {
            Text(verbatim: id).font(.callout.monospaced()).textSelection(.enabled)
            if row.item["reason"].present && row.item["action"]["kind"] == "review_result" {
                Text(verbatim: row.item["reason"].text).textSelection(.enabled)
            }
            if row.item["details"].present {
                Text(verbatim: row.item["details"].text).textSelection(.enabled)
            }
        }
    }

    @ViewBuilder private func taskLinks(_ ticket: WorkspaceTicket) -> some View {
        Divider()
        let plan = model.state.workspacePlan(for: ticket.task)
        let run = ticket.task["lifecycle"].oneOf("backlog", "ready") && plan["reserved_base"].present
            ? "Previous run in History" : ticket.runSummary
        Text(verbatim: run + " · " + ticket.location).foregroundColor(studio.muted)
        HStack {
            if row.group == .needsYou {
                Button("Open task") { open(.inbox) }.desktopAction(.navigation)
            }
            Button("Sessions and permissions") { open(.sessions) }.desktopAction(.navigation)
            Button("History") { open(.history) }.desktopAction(.navigation)
        }
    }

    private var actionLabel: String {
        let target = row.item["target"]
        if target["kind"] == "permission_request" { return "Review permission" }
        switch row.item["action"]["kind"].text {
        case "answer_question": return "Review and reply"
        case "review_plan":
            return target["phase"] == "awaiting_implementation_authorization" ? "Review file access" : "Review plan"
        case "review_result": return target["phase"] == "awaiting_checks" ? "Review checks" : "Review result"
        default: return row.item["action"]["label"].text
        }
    }

    @ViewBuilder private func waiting(_ ticket: WorkspaceTicket) -> some View {
        let tickets = model.workspaceIndex.byProject[ticket.project.id] ?? []
        let queue = ProjectQueue(tickets)
        let preview = QueuePreview(model: model, project: ticket.project)
        if let row = preview.rows.first(where: { $0.id == ticket.id }) {
            Text(verbatim: row.reason).textSelection(.enabled)
        }
        if let earlier = queue.earlierTask(for: ticket, decisions: model.state["decisions"].items) {
            Button("Open earlier task · \(earlier.task["title"].text)") {
                model.openOverview(.inbox, revision: revision, project: ticket.project.id, task: earlier.id)
            }.desktopAction(.navigation)
        }
    }

    private func open(_ page: DesktopPage) {
        guard row.identity == model.identity, row.focus == model.queueFocus, row.taskID == model.taskID,
              row.projectID == model.projectID else { model.showError(DesktopError.stale.localizedDescription); return }
        model.openOverview(page, revision: revision, project: row.projectID, task: row.taskID)
        if page == .sessions, model.page == .sessions, model.taskID == row.taskID,
           model.projectID == row.projectID, model.sessionID.isEmpty, model.target.isNull {
            model.sessionTab = 1
        }
    }
}

@MainActor
private struct QueueQuestion: View {
    @ObservedObject var model: DesktopModel
    let target: J
    @State private var report: J = .null
    @State private var unavailable = false

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        let input = report["current_input"]
        let current = report["content_revision"] == context.attempt["content_revision"] &&
            report["attempt_id"] == target["attempt_id"] && report["task_id"] == target["task_id"]
        Group {
            if current && input["state"] == "available" && input["kind"] == "question" &&
                (input["role"] != "manager" || input["role_generation_id"] == target["role_generation_id"]) {
                Text(verbatim: input["report"]["summary"].text).font(.title3).textSelection(.enabled)
            } else if unavailable || current || context.attempt["id"] != target["attempt_id"] {
                Text("Open Decisions to check the saved question and available replies.")
            } else {
                ProgressView("Loading the question…").controlSize(.small)
            }
        }
        .task(id: context.state["revision"].text) {
            guard !current, context.attempt.id == target["attempt_id"].text else { return }
            do {
                report = try await context.readReports()
                unavailable = false
            } catch {
                if !Task.isCancelled { unavailable = true }
            }
        }
    }
}
