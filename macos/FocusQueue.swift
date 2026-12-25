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
        return [row.title, row.subtitle, row.id, row.item.id, row.item["reason"].text, row.project["repository_path"].text,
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

@MainActor
extension DesktopModel {
    var queueEntries: [QueueEntry] {
        guard let identity else { return [] }
        let tickets = workspaceIndex.tickets
        let byID = Dictionary(tickets.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let projects = state["projects"].items
        var entries = [QueueEntry]()
        var covered = Set<String>()
        var prompts = Set<String>()
        for item in state["attention"].items {
            let target = item["target"]
            let project = state.row("projects", target["project_id"].text)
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
            if target["kind"] == "permission_request" {
                let session = state.row("active_sessions", target["session_id"].text)
                let role = desktopWords(session["role"].text)
                let shortID = String(target["request_id"].text.suffix(8))
                summary = [summary, role, shortID].filter { !$0.isEmpty }.joined(separator: " · ")
            }
            entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .request(item.id, target),
                                      project: project, ticket: ticket, item: item, summary: summary))
        }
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
                let name = state.row("trip_checks", check["check_id"].text)["check_key"].text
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
                                          project: ticket.project, ticket: ticket, item: .null, summary: ticket.status))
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
            var summary = group == .done && !ticket.timestamp.isEmpty ? ticket.status + " · " + ticket.timestamp : ticket.status
            if group == .waiting, let reason = state.taskWait(ticket.task) { summary = reason }
            if group == .waiting, ticket.task.isolatedTask {
                let plan = state.workspacePlan(for: ticket.task)
                if ticket.task["lifecycle"].oneOf("backlog", "ready") && plan["reserved_base"].present {
                    if let issue = state.workspaceRunIssue(for: ticket.task) {
                        summary = issue + " · " + summary
                    } else {
                        summary = "Fresh plan · " + summary
                    }
                } else if plan["needs_review"].flag { summary = "Review workspace changes · " + summary }
                if plan["branch"].present { summary += " · Starting branch · " + plan["branch"].text }
            }
            entries.append(QueueEntry(identity: identity, group: group, focus: .task(ticket.id),
                                      project: ticket.project, ticket: ticket, item: .null, summary: summary))
        }
        return QueueGroup.allCases.flatMap { group in
            let rows = entries.filter { $0.group == group }
            guard group == .done else { return rows }
            return rows.sorted { ($0.ticket?.lastActivity ?? .distantPast) > ($1.ticket?.lastActivity ?? .distantPast) }
        }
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
    @Environment(\.studio) private var studio
    @FocusState private var searching: Bool

    private var filters: QueueFilters { model.ticketFilters.queue }

    var body: some View {
        let entries = model.queueEntries
        let scoped = entries.filter { $0.belongs(to: model.workspaceProjectID) }
        let visible = scoped.filter(filters.matches)
        let selected = visible.first { $0.focus == model.queueFocus }
        GeometryReader { geometry in
            HStack(spacing: 0) {
                VStack(alignment: .leading, spacing: 0) {
                    tools(visible.count, total: entries.count)
                    rows(visible)
                }
                .frame(width: max(318, geometry.size.width * 0.38))
                .background(studio.colors.canvas)
                .disabled(!model.terminalOwner.isEmpty)
                Divider()
                if let selected {
                    QueueDetail(model: model, row: selected, revision: model.state["revision"].text)
                        .id(selected.id)
                } else {
                    empty(visible: visible, total: entries.count)
                }
            }
        }
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
        .reviewTicketFolder(model, project: model.project)
        .onChange(of: selected?.id) { id in
            if id == nil, model.queueFocus != nil, model.queueFocus != .list {
                model.clearQueueSelection()
            }
        }
    }

    private func tools(_ count: Int, total: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                TextField("Find projects, tasks or IDs", text: $model.ticketFilters.queue.search)
                    .textFieldStyle(.roundedBorder).desktopFind($searching)
                Menu {
                    Picker("Status", selection: $model.ticketFilters.queue.status) {
                        Text("All statuses").tag(nil as QueueGroup?)
                        ForEach(QueueGroup.allCases, id: \.self) { group in
                            Text(group.rawValue).tag(Optional(group))
                        }
                    }
                    Picker("Priority", selection: $model.ticketFilters.queue.priority) {
                        Text("All priorities").tag(nil as Int64?)
                        Text("High").tag(Optional(Int64(1)))
                        Text("Normal").tag(Optional(Int64(0)))
                        Text("Low").tag(Optional(Int64(-1)))
                    }
                    Picker("Workflow", selection: $model.ticketFilters.queue.workflow) {
                        Text("All workflows").tag("")
                        Text("Single agent").tag("Single agent")
                        Text("TRIP").tag("TRIP")
                    }
                    Divider()
                    Button("Clear filters") { model.ticketFilters.queue = QueueFilters() }
                } label: {
                    Image(systemName: filters == QueueFilters() ? "line.3.horizontal.decrease.circle" : "line.3.horizontal.decrease.circle.fill")
                        .font(.title3)
                }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Filter queue")
            }
            HStack {
                Text("\(count) of \(total)").monospacedDigit().foregroundColor(studio.muted)
                if filters != QueueFilters() {
                    Button("Clear") { model.ticketFilters.queue = QueueFilters() }.desktopAction(.navigation)
                }
                Spacer(minLength: 2)
                WhileAwayButton(model: model)
            }.font(.callout)
        }.padding(.horizontal, studio.inset).padding(.top, studio.gap)
    }

    private func rows(_ visible: [QueueEntry]) -> some View {
        let revision = model.state["revision"].text
        return ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: studio.compact ? 4 : 8) {
                    ForEach(QueueGroup.allCases, id: \.self) { group in
                        let items = visible.filter { $0.group == group }
                        if !items.isEmpty {
                            Text("\(group.rawValue)  \(items.count)").font(.headline)
                                .foregroundColor(studio.muted).padding(.top, studio.gap).accessibilityAddTraits(.isHeader)
                            ForEach(items) { item in
                                Button {
                                    model.selectQueueEntry(item, revision: revision)
                                } label: {
                                    QueueRow(row: item, selected: item.focus == model.queueFocus)
                                }
                                .buttonStyle(.plain)
                                .accessibilityAddTraits(item.focus == model.queueFocus ? .isSelected : [])
                                .accessibilityHint("Show details in Queue")
                                .id(item.id)
                            }
                        }
                    }
                    if visible.isEmpty {
                        Text("No items in this view.").foregroundColor(studio.muted).padding(.top, studio.inset)
                    }
                }.padding(.horizontal, studio.inset).padding(.bottom, studio.inset)
            }
            .onAppear {
                if let current = visible.first(where: { $0.focus == model.queueFocus }) {
                    reader.scrollTo(current.id)
                } else if model.queueFocus == .list, let first = visible.first, first.group == .needsYou {
                    model.selectQueueEntry(first, revision: revision)
                }
            }
            .onChange(of: model.queueFocus) { focus in
                if let row = visible.first(where: { $0.focus == focus }) { reader.scrollTo(row.id) }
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
                    model.ticketFilters.queue = QueueFilters()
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

private struct QueueRow: View {
    @Environment(\.studio) private var studio
    let row: QueueEntry
    let selected: Bool

    var body: some View {
        let decision = row.group == .needsYou
        let color = decision ? studio.colors.decision : selected ? studio.colors.paper : Color.clear
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            if let dot = studio.colors.decisionDot, decision {
                marker(dot)
            } else if row.group == .running {
                marker(studio.colors.running)
            } else if !decision {
                Image(systemName: row.group == .done ? "checkmark.circle" : "clock").foregroundColor(studio.muted)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: row.title).font(.headline).lineLimit(2)
                Text(verbatim: row.subtitle).foregroundColor(decision ? studio.colors.text : studio.muted).lineLimit(2)
            }
            Spacer(minLength: 0)
        }
        .multilineTextAlignment(.leading).padding(.horizontal, 14).padding(.vertical, studio.compact ? 6 : 11)
        .background(color)
        .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 5) } }
        .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: [row.group.rawValue, row.title, row.subtitle].joined(separator: ", ")))
        .help(row.title + "\n" + row.subtitle)
    }

    private func marker(_ color: Color) -> some View {
        Circle().fill(color).overlay(Circle().strokeBorder(studio.muted))
            .frame(width: 11, height: 11).accessibilityHidden(true)
    }
}

@MainActor
private struct QueueDetail: View {
    @ObservedObject var model: DesktopModel
    let row: QueueEntry
    let revision: String
    @Environment(\.studio) private var studio

    var body: some View {
        if let task = model.queueWatchTaskID, task == row.taskID, case .live = row.focus {
            VStack(alignment: .leading, spacing: studio.gap) {
                heading.padding(.horizontal, studio.inset).padding(.top, studio.gap)
                RunningTerminals(model: model, taskID: task)
            }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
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
                Text(verbatim: label.isEmpty ? "AgentPane" : label).foregroundColor(studio.muted).lineLimit(2)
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
            if !target.isNull && model.state.resolves(target) {
                Button(actionLabel) {
                    model.openQueueDecision(row.item, revision: revision)
                }.desktopAction(.primary)
            } else {
                Label("This request has no current action. Refresh or inspect its history.", systemImage: "info.circle")
            }
            HeldTasks(model: model, item: row.item, revision: revision)
            StudioDisclosure("Request details") {
                Text(verbatim: id).font(.callout.monospaced()).textSelection(.enabled)
                if row.item["details"].present {
                    Text(verbatim: row.item["details"].text).textSelection(.enabled)
                }
            }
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
            Text("AgentPane runs this check. Review the command and folder before you decide.")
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
