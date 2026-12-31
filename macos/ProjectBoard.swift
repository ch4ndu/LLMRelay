import SwiftUI

enum BoardColumn: String, CaseIterable {
    case todo = "To do", progress = "In progress", review = "Review", done = "Done"

    var symbol: String {
        switch self {
        case .todo: return "circle"
        case .progress: return "clock"
        case .review: return "eye"
        case .done: return "checkmark.circle"
        }
    }

    var color: Color {
        switch self {
        case .todo: return .secondary
        case .progress: return .blue
        case .review: return .orange
        case .done: return .green
        }
    }

    var placeholder: String {
        switch self {
        case .todo: return "No drafts or queued tasks."
        case .progress: return "No tasks are running."
        case .review: return "Finished work will appear here for your review."
        case .done: return "Completed tasks will appear here."
        }
    }
}

extension WorkspaceTicket {
    fileprivate var boardWorkflow: String {
        let family = task["workflow"]["family"].text
        return family.isEmpty ? "trip" : family
    }

    var column: BoardColumn {
        if task["lifecycle"] == "done" && lane == .queued { return .todo }
        switch task["lifecycle"].text {
        case "backlog", "ready": return .todo
        case "done", "cancelled", "ended": return .done
        case "awaiting_review":
            let phase = task["active_attempt"]["phase"]
            let run = task["workflow"]["run"]
            if phase == "awaiting_human_review" || (run["stage"] == "awaiting_human" && run["probe_admission_id"].isNull) {
                return .review
            }
            return .progress
        default: return .progress
        }
    }
}

struct ProjectQueue {
    let waiting: [WorkspaceTicket]
    let underway: [WorkspaceTicket]
    let occupying: WorkspaceTicket?
    private let tickets: [WorkspaceTicket]

    // Snapshot order accounts for priority, manual order and creation time.
    // Rank the entire queue even when the board is filtered.
    init(_ tickets: [WorkspaceTicket]) {
        self.tickets = tickets
        waiting = tickets.filter { $0.task["lifecycle"] == "ready" }
        underway = tickets.filter { $0.column == .progress || $0.column == .review }
        occupying = underway.first {
            $0.task.isolatedTask && !$0.task["workflow"]["allow_parallel"].flag &&
                !$0.parked && !$0.task["active_attempt"].id.isEmpty
        }
    }

    var summary: String {
        let review = underway.filter { $0.column == .review }.count
        return "\(waiting.count) queued · \(underway.count - review) in progress · \(review) for review"
    }

    func position(_ id: String) -> Int? {
        waiting.firstIndex { $0.id == id }.map { $0 + 1 }
    }

    func earlierTask(for ticket: WorkspaceTicket, decisions: [J]) -> WorkspaceTicket? {
        guard ticket.task.isolatedTask, ticket.task["lifecycle"] == "ready" else { return nil }
        let decision = TicketQueueState(task: ticket.task, project: ticket.project, decisions: decisions).decision
        let blocker = decision["primary_blocker"]
        let id = blocker["evidence"]["task_id"].text
        guard decision["reason_code"].oneOf("scheduler.repository_claim_active", "scheduler.original_queue_wait"),
              blocker["code"] == decision["reason_code"], !id.isEmpty, id != ticket.id else { return nil }
        return tickets.first {
            $0.id == id && $0.project.id == ticket.project.id && $0.task["lifecycle"] == "ready" &&
                $0.task.isolatedTask && !$0.task["workflow"]["allow_parallel"].flag
        }
    }
}

@MainActor
struct ProjectBoard: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @FocusState private var searching: Bool
    private var project: J { model.state.row("projects", model.workspaceProjectID) }
    private var activeProject: Bool { !project.isNull && !project["archived"].flag }
    private var revision: String { model.state["revision"].text }
    private var filtered: Bool {
        let filter = model.ticketFilters
        return !filter.workflow.isEmpty || filter.highPriority || !filter.boardSearch.isEmpty
    }

    private func matches(_ ticket: WorkspaceTicket, query: String) -> Bool {
        let filter = model.ticketFilters
        if filter.highPriority && ticket.task["priority"].number != 1 { return false }
        if !filter.workflow.isEmpty && filter.workflow != ticket.boardWorkflow { return false }
        return ticket.matches(query)
    }

    var body: some View {
        Group {
            if model.ticketFilters.taskList == .upNext {
                UpNext(model: model).id(model.taskListScope)
            } else {
                let all = model.workspaceTickets
                board(ProjectQueue(all), all: all)
                    .padding(studio.inset).background(studio.colors.canvas)
            }
        }.reviewTicketFolder(model, project: project)
    }

    private func board(_ queue: ProjectQueue, all: [WorkspaceTicket]) -> some View {
        let canAddTask = model.state.canAddTask(to: project.id)
        let query = model.ticketFilters.boardSearch.trimmingCharacters(in: .whitespacesAndNewlines)
        let tickets = all.filter { matches($0, query: query) }
        let notices = model.workspaceIndex.notices.filter { $0["target"]["project_id"].text == project.id }
        let reviews = tickets.filter { $0.column == .review }
        return VStack(alignment: .leading, spacing: studio.gap) {
            header(queue, canAddTask: canAddTask)
            if let board = model.boardConfirmation, !board.baseline.rows.isEmpty, let loaded = model.fullLoad?.time {
                Text("Visible tasks checked at \(board.time.formatted(date: .omitted, time: .standard)). Other details are from \(loaded.formatted(date: .omitted, time: .standard)).")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            if activeProject && !canAddTask && !all.isEmpty {
                ProjectSetupPrompt(model: model, compact: true)
            }
            if !notices.isEmpty {
                ScrollView {
                    ForEach(notices, id: \.id) { item in
                        ProjectNotice(model: model, item: item, revision: revision)
                    }
                }.frame(maxHeight: 116)
            } else if let review = model.folderReview, review.key == TicketFolderReview.binding(project, model.identity),
                      let issue = review.change(in: project, isolated: true) {
                HStack {
                    Label(issue, systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.warning)
                    Spacer()
                    Button("Review project folder") { model.openOverview(.projects, revision: revision, project: project.id) }
                        .desktopAction(.secondary)
                }
            } else if let review = reviews.first {
                reviewBanner(review, count: reviews.count)
            } else if let occupant = queue.occupying {
                queueBanner(occupant: occupant)
            }
            if all.isEmpty && !activeProject {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Label(project.isNull ? "Project unavailable" : "Archived project", systemImage: "archivebox")
                        .font(.title2.bold())
                    Text(project.isNull ? "Refresh the board or choose another project." :
                         "You can review past work in History. To create tasks, choose an active project.")
                        .foregroundColor(studio.muted)
                }.studioCard()
                Spacer()
            } else if all.isEmpty && !canAddTask {
                GeometryReader { bounds in
                    ScrollView {
                        VStack(spacing: studio.gap) {
                            ProjectSetupPrompt(model: model, compact: false)
                            if model.preparation == nil {
                                Label("Adding a folder doesn’t start any work.", systemImage: "checkmark.shield")
                                    .font(studio.secondary).foregroundColor(studio.muted)
                            }
                        }.frame(maxWidth: .infinity, minHeight: bounds.size.height)
                    }
                }
            } else if all.isEmpty && canAddTask {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Label("Create your first task", systemImage: "square.and.pencil").font(.title2.bold())
                    Text("Choose Quick add to describe the change. You can save a draft before you queue it.")
                        .foregroundColor(studio.muted)
                }.studioCard()
                Spacer()
            } else {
                taskColumns(queue: queue, all: all, tickets: tickets)
            }
        }
    }

    private func reviewBanner(_ ticket: WorkspaceTicket, count: Int) -> some View {
        let revision = revision
        return HStack(spacing: studio.gap) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text("Needs you · \(count) ready for review")
                    .font(studio.secondary.bold()).foregroundColor(studio.colors.accent)
                Text(verbatim: ticket.task["title"].text).font(.title3.bold()).lineLimit(2)
                Text(verbatim: ticket.teamLabel + " · " + ticket.location + " · " + ticket.task.prioritySummary)
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            Spacer()
            Button { model.openBoardTicket(ticket, revision: revision) } label: {
                Label("Review result", systemImage: "arrow.right")
            }.desktopAction(.primary)
        }.padding(studio.gap).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    @ViewBuilder private func taskColumns(queue: ProjectQueue, all: [WorkspaceTicket], tickets: [WorkspaceTicket]) -> some View {
        let attention = TaskAttention(state: model.state, tickets: all, preview: QueuePreview(model: model, project: project))
        if filtered {
            HStack {
                Text(tickets.isEmpty ? "No matching tasks." : "Showing \(tickets.count) of \(all.count) tasks.")
                Button("Clear filters") { model.ticketFilters = TicketFilters() }.desktopAction(.navigation)
            }.foregroundColor(.secondary)
        }
        GeometryReader { proxy in
            let width = max(180, (proxy.size.width - 3 * studio.gap) / 4)
            ScrollViewReader { reader in
                ScrollView(.horizontal) {
                    HStack(alignment: .top, spacing: studio.gap) {
                        ForEach(BoardColumn.allCases, id: \.self) { lane in
                            column(lane, tickets: tickets.filter { $0.column == lane }, queue: queue,
                                   attention: attention, revision: revision)
                                .frame(width: width, height: proxy.size.height).id(lane)
                        }
                    }
                }
                .onAppear {
                    if let focus = tickets.first(where: { $0.id == model.taskID }) {
                        reader.scrollTo(focus.column)
                    }
                }
            }
        }
    }

    private func header(_ queue: ProjectQueue, canAddTask: Bool) -> some View {
        let project = project
        let revision = revision
        let drafts = model.ticketDraftCounts[project.id] ?? 0
        let idle = queue.waiting.isEmpty && queue.underway.isEmpty
        let summary = idle && activeProject ? model.state.workflowForProject(project.id).enabledWorkflows : queue.summary
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text("PROJECT BOARD").font(studio.secondary.bold()).tracking(1.3).foregroundColor(studio.colors.accent)
                    Text(verbatim: project["display_name"].text).font(studio.title)
                        .lineLimit(1).truncationMode(.middle).accessibilityAddTraits(.isHeader)
                    Text(project["archived"].flag ? "Archived · No new tasks" : summary)
                        .foregroundColor(studio.muted)
                }
                Spacer(minLength: 4)
                if drafts > 0 {
                    Button("Drafts on this Mac (\(drafts))") {
                        model.openLocalDrafts(project, revision: revision)
                    }.desktopAction(.navigation).help("Open drafts on this Mac")
                }
                if !model.workspaceTickets.isEmpty { search }
                actions
            }
            if canAddTask || !model.workspaceTickets.isEmpty || project["run_controls"]["enabled"].flag ||
                model.state["tasks"].items.contains(where: {
                    $0["project_id"].text == project.id && $0["lifecycle"] == "ready" && !$0["archived"].flag
                }) {
                HStack(spacing: studio.gap) {
                    VStack(alignment: .leading, spacing: studio.rowGap) {
                        Text(project["queue_paused"].flag ? "You choose when tasks start" : "Ready tasks start automatically")
                            .fontWeight(.semibold)
                        Text(project["run_controls"]["enabled"].flag
                             ? QueueLimits.status(project["run_controls"])
                             : model.state.taskLimitRow(project["id"]).placeUsage)
                            .font(studio.secondary).foregroundColor(studio.muted)
                    }
                    Spacer()
                    WhileAwayButton(model: model)
                    QueuePreviewButton(model: model, project: project)
                        .id([model.state["incarnation"].text, project.id])
                    QueueStartMode(model: model, owner: project, revision: revision)
                    DesktopHelp("Start queued tasks", "Automatic starts can use credits. This setting applies to current and future tasks in this project. Drafts stay drafts. Manual mode doesn’t stop running work, individual starts, approved checks or tasks authorized to start in Manual mode.")
                }
                .studioCard()
            }
        }
    }

    private var actions: some View {
        let drafts = model.ticketDraftCounts[project.id] ?? 0
        let revision = revision
        let project = project
        return Menu {
            Button(drafts > 0 ? "Local drafts (\(drafts)) and archive" : "Drafts and archive") {
                model.openOverview(.tickets, revision: revision, project: project.id)
            }
            Button("Project settings") { model.openOverview(.projects, revision: revision, project: project.id) }
            Button("Sessions") { model.openOverview(.sessions, revision: revision, project: project.id) }
            Divider()
            Picker("Filter tasks by workflow", selection: $model.ticketFilters.workflow) {
                Text("All workflows").tag("")
                if model.workspaceTickets.contains(where: { $0.boardWorkflow == "trip" }) {
                    Text("TRIP team").tag("trip")
                }
                if model.workspaceTickets.contains(where: { $0.boardWorkflow == "single_agent" }) {
                    Text("Single agent").tag("single_agent")
                }
            }.pickerStyle(.inline)
            Toggle("High priority only", isOn: $model.ticketFilters.highPriority)
        } label: {
            Image(systemName: filtered ? "line.3.horizontal.decrease.circle.fill" : "ellipsis.circle")
                .font(.title2).foregroundColor(filtered ? .accentColor : .secondary)
        }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Project actions and filters")
    }

    private var search: some View {
        HStack(spacing: studio.gap) {
            Image(systemName: "magnifyingglass").foregroundColor(.secondary)
            TextField("Find a task", text: $model.ticketFilters.boardSearch)
                .textFieldStyle(.plain).desktopFind($searching)
            if model.ticketFilters.boardSearch.isEmpty {
                Text("⌘F").font(studio.secondary).foregroundColor(studio.muted)
            } else {
                Button { model.ticketFilters.boardSearch = "" } label: {
                    Image(systemName: "xmark.circle.fill")
                }.buttonStyle(.plain).desktopIcon("Clear search")
            }
        }.padding(.horizontal, studio.controlInset).frame(minWidth: 145, maxWidth: 205, minHeight: studio.row)
            .background(studio.colors.paper, in: RoundedRectangle(cornerRadius: studio.radius))
            .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(searching ? studio.colors.accent : studio.border))
    }

    private func queueBanner(occupant: WorkspaceTicket) -> some View {
        let revision = revision
        return HStack(spacing: studio.gap) {
            Image(systemName: "square.stack.3d.up").font(.title2).foregroundColor(.accentColor)
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: occupant.task["title"].text).fontWeight(.semibold).lineLimit(1)
                Text(verbatim: occupant.workflow + " · " + occupant.location + " · " + occupant.task.prioritySummary)
                    .font(studio.secondary).foregroundColor(studio.muted)
                Text("Run alone · Other tasks in this repository wait until this task releases its place.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            Spacer()
            Button("Open task") { model.openBoardTicket(occupant, revision: revision) }
                .desktopAction(.secondary)
        }.padding(studio.gap).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    private func column(_ lane: BoardColumn, tickets: [WorkspaceTicket], queue: ProjectQueue,
                        attention: TaskAttention, revision: String) -> some View {
        let selected = tickets.first { $0.id == model.taskID }?.id
        let cards = lane == .done ? tickets.sorted {
            ($0.lastActivity ?? .distantPast) > ($1.lastActivity ?? .distantPast)
        } : tickets
        return VStack(spacing: 0) {
            HStack(spacing: studio.gap) {
                Image(systemName: lane.symbol).foregroundColor(lane == .done ? studio.colors.good : studio.colors.accent)
                Text(lane.rawValue).font(studio.body.weight(.semibold))
                Text("\(tickets.count)").font(studio.secondary.bold()).monospacedDigit()
                    .padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
                    .background(studio.colors.paper, in: Capsule())
                Spacer(minLength: 0)
            }.padding(studio.controlInset)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: studio.gap) {
                        if tickets.isEmpty {
                            Text(filtered ? "No matches" : lane.placeholder)
                                .font(studio.secondary).foregroundColor(studio.muted).multilineTextAlignment(.center)
                                .padding(studio.inset).frame(maxWidth: .infinity, minHeight: studio.metrics.taskRowHeight * 2)
                                .overlay(RoundedRectangle(cornerRadius: studio.radius)
                                    .stroke(studio.border, style: StrokeStyle(dash: [5, 4])))
                        }
                        ForEach(cards) { ticket in
                            Button { model.openBoardTicket(ticket, revision: revision) } label: {
                                BoardCard(ticket: ticket, selected: selected == ticket.id, position: queue.position(ticket.id),
                                          progress: progress(ticket, attention: attention))
                            }
                            .buttonStyle(.plain).accessibilityHint("Open task details")
                            .contextMenu {
                                Button("Copy task ID") {
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(ticket.id, forType: .string)
                                }
                            }
                            .onAppear { model.boardCardAppeared(ticket.id) }
                            .onDisappear { model.boardCardDisappeared(ticket.id) }
                            .id(ticket.id)
                        }
                    }.padding(.horizontal, studio.gap).padding(.top, 2).padding(.bottom, studio.inset)
                }
                .onAppear { if let selected { proxy.scrollTo(selected) } }
                .onChange(of: selected) { id in if let id { proxy.scrollTo(id) } }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .background(studio.colors.text.opacity(0.035), in: RoundedRectangle(cornerRadius: studio.radius))
            .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(studio.border))
    }

    private func progress(_ ticket: WorkspaceTicket, attention: TaskAttention) -> String {
        if ticket.originalFolder && ticket.column == .todo { return "Original folder · Choose a separate workspace to start." }
        let start = model.state.startRequest(for: ticket.id)
        if ticket.lane == .queued, start["version"] == ticket.task["version"], start["reason"].present { return start["reason"].text }
        if let reason = attention.reason(for: ticket) { return reason }
        if model.state.endBlocksWork(ticket.task) { return ticket.status }
        guard ticket.task["lifecycle"] == "ready" || (ticket.lane == .draft && model.teamAccess(ticket.project, ticket: ticket.task).folderChanged) else {
            return ticket.status
        }
        return TicketQueueState(task: ticket.task, project: ticket.project, decisions: model.state["decisions"].items,
                                access: model.teamAccess(ticket.project)).progress.message
    }
}

@MainActor
private struct QueueStartMode: View {
    @ObservedObject var model: DesktopModel
    let owner: J
    let revision: String

    var body: some View {
        Picker("Start queued tasks", selection: Binding(
            get: { !owner["queue_paused"].flag },
            set: { automatic in
                if automatic == owner["queue_paused"].flag {
                    model.toggleAutomaticStart(project: owner, revision: revision)
                }
            })) {
                Text("Manual").tag(false)
                Text("Automatic").tag(true)
            }.labelsHidden().pickerStyle(.segmented).frame(width: 194)
            .disabled(owner.id != model.projectID || owner["archived"].flag || model.pending != nil ||
                      model.busy || model.readOnly || model.confirmation != nil || !model.storageAvailable)
    }
}

@MainActor
private struct UpNext: View {
    private struct Selection: Hashable {
        let project: String
        var task: String?
    }

    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @State private var selected: Selection?

    var body: some View {
        let scope = model.workspaceProjectID
        let projects = model.state["projects"].items.filter { scope.isEmpty || $0.id == scope }
        let active = selected ?? Selection(project: scope)
        let owner = projects.first { $0.id == active.project }
        let preview = owner.map { QueuePreview(model: model, project: $0) }
        let row = preview?.rows.first { $0.id == active.task }
        let revision = model.state["revision"].text
        TaskListSplit {
            HStack {
                Text("Up next").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Open board") { model.filterWorkspace(scope) }.desktopAction(.navigation)
            }
            ForEach(projects, id: \.id) { project in
                let queue = project.id == active.project ? preview : nil
                let entries = (queue ?? QueuePreview(model: model, project: project)).rows
                let key = Selection(project: project.id)
                let mode = project["archived"].flag ? "Archived" : project["queue_paused"].flag ? "Manual" : "Automatic"
                TaskListRow(title: project["display_name"].text, subtitle: "\(mode) · \(entries.count) queued",
                            selected: active == key) { selected = key }
                    .padding(.top, studio.gap).accessibilityHint("Review this project’s queue and limits")
                ForEach(entries) { entry in
                    let item = Selection(project: project.id, task: entry.id)
                    let position = entry.position.map { "#\($0)  " } ?? ""
                    let status = entry.exception ?? entry.readiness.rawValue
                    let priority = entry.agentCheck ? "" : " · " + entry.task.prioritySummary
                    TaskListRow(title: position + entry.task["title"].text, subtitle: status + priority + " · " + entry.reason,
                                selected: active == item) { selected = item }
                        .padding(.leading, studio.gap).accessibilityHint("Review this item in \(project["display_name"].text)")
                }
            }
        } detail: {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if let owner, let preview {
                        if let row {
                            task(row, owner: owner, revision: revision)
                        } else {
                            queue(preview, owner: owner, revision: revision)
                        }
                    } else if projects.isEmpty {
                        Text("No projects to show").font(studio.title)
                        Button("Add project…") { model.addProject() }.desktopAction(.primary).disabled(model.pending != nil)
                    } else {
                        Text("Choose a queue or task").font(studio.title)
                        Text("Choose a project to review starts and limits, or a task to see its place and what’s holding it.")
                            .foregroundColor(studio.muted)
                    }
                }.padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
            }.id(active)
        }
        .disabled(!model.terminalOwner.isEmpty)
        .onChange(of: row?.id) { if $0 == nil { selected = owner.map { Selection(project: $0.id) } } }
        .onChange(of: owner?.id) { if $0 == nil { selected = nil } }
    }

    @ViewBuilder private func queue(_ preview: QueuePreview, owner: J, revision: String) -> some View {
        let origin = model.binding
        Text(verbatim: owner["display_name"].text).font(studio.title).accessibilityAddTraits(.isHeader)
        Text(owner["queue_paused"].flag ? "Manual queue" : "Automatic queue").font(studio.body.weight(.semibold))
        if owner["archived"].flag {
            Text("Archived project")
        } else if owner.id == model.workspaceProjectID {
            Text("Automatic starts affect the whole project and can use credits. Manual keeps existing approvals.")
            QueueStartMode(model: model, owner: owner, revision: revision)
            QueuePreviewButton(model: model, project: owner, label: "Queue and run limits")
        } else {
            Button("Manage starts and run limits") {
                guard origin == model.binding, model.state.row("projects", owner.id) == owner,
                      model.workspaceProjectID.isEmpty, model.ticketFilters.taskList == .upNext else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.filterWorkspace(owner.id, section: .upNext)
            }.desktopAction(.primary)
        }
        if preview.rows.isEmpty { Text("No queued tasks.").foregroundColor(studio.muted) }
        Text(verbatim: preview.summary).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
    }

    @ViewBuilder private func task(_ row: QueuePreview.Entry, owner: J, revision: String) -> some View {
        let origin = model.binding
        let mode = owner["queue_paused"].flag ? "Manual" : "Automatic"
        Text(verbatim: owner["display_name"].text + " · " + mode + " queue").foregroundColor(studio.muted)
        Text(verbatim: row.task["title"].text).font(studio.title).accessibilityAddTraits(.isHeader)
        Text(verbatim: row.exception ?? row.readiness.rawValue).font(studio.body.weight(.semibold))
        Text(verbatim: row.reason).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
        if row.agentCheck {
            Button("View agent check") {
                model.openOverview(.decisions, revision: revision, project: owner.id, task: row.id)
            }.desktopAction(.primary)
        } else if let ticket = model.workspaceIndex.byProject[owner.id]?.first(where: { $0.id == row.id }) {
            Text(verbatim: ticket.teamLabel + " · " + ticket.location + " · " + ticket.task.prioritySummary)
            WorkspacePlanSummary(model: model, task: row.task)
            if ticket.originalFolder {
                Text("New work requires a separate workspace.").foregroundColor(studio.colors.warning)
            } else if model.state.workspaceRunIssue(for: row.task) != nil {
                Text("Open the task to check any pending Start or revoke its permission.")
            } else if row.task["task_access"].startsInManual {
                Text(verbatim: row.task["task_access"].accessTitle + " can start this task even in Manual mode.")
            } else if row.task["task_access"]["state"] == "active" {
                Text("This task is authorized and follows the project queue. In Manual mode, choose Start on the task.")
            } else if row.task["task_access"]["state"] == "blocked" {
                Text(verbatim: row.task["task_access"].accessTitle + " is blocked. Open the task to review it.")
            } else if row.prepareOnly {
                Text("Preparation stops before the agent runs. Choose Continue in Decisions to start.")
            } else if row.readiness == .manual {
                Text("Start requests only this task and can use credits. Prepare only creates the workspace and pauses.")
            }
            Button("Open task") { model.openBoardTicket(ticket, revision: revision) }.desktopAction(.primary)
            if let position = row.position, let order = row.task["manual_order"].number,
               row.task["priority"].number != nil {
                Divider()
                Text(verbatim: "Queue position \(position) · Order \(order)").font(studio.body.weight(.semibold))
                Text("Higher priority comes first. Within a priority, smaller order numbers come first. The oldest task wins a tie.")
                    .foregroundColor(studio.muted)
                if row.task.canEditQueueOrder && !owner["archived"].flag && !model.state.endBlocksWork(row.task) {
                    Button("Move earlier or later…") {
                        guard origin == model.binding, model.ticketFilters.taskList == .upNext,
                              selected == Selection(project: owner.id, task: row.id),
                              model.state.row("projects", owner.id) == owner, model.state.row("tasks", row.id) == row.task else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        model.openOverview(.tickets, revision: revision, project: owner.id, task: row.id)
                        if model.page == .tickets && model.task == row.task {
                            model.taskSettingsDestination = (row.id, row.task["version"], .order)
                        }
                    }.desktopAction(.secondary).accessibilityHint("Review the order of \(row.task["title"].text) in task settings")
                }
            }
        } else {
            Text("This task is unavailable. Refresh to check the queue.").foregroundColor(studio.muted)
        }
    }
}

private struct BoardCard: View {
    @Environment(\.studio) private var studio
    let ticket: WorkspaceTicket
    let selected: Bool
    let position: Int?
    let progress: String
    @State private var hovered = false

    private var label: String {
        if let position { return "#\(position) in queue" }
        return ticket.status
    }

    private var badgeTone: StudioBadge.Tone {
        if ticket.lane == .attention || ticket.column == .review { return .pending }
        if ticket.lane == .done && ticket.task["lifecycle"] == "done" { return .success }
        return .neutral
    }

    private var tooltip: String {
        [ticket.task["title"].text, ticket.task.prioritySummary, progress, ticket.id].joined(separator: "\n")
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        VStack(alignment: .leading, spacing: studio.gap) {
            StudioBadge(label, badgeTone)
                .fixedSize(horizontal: false, vertical: true)
            Text(verbatim: ticket.task["title"].text)
                .font(studio.body.weight(.semibold)).lineLimit(3).fixedSize(horizontal: false, vertical: true)
            metadata
            if position != nil && ticket.lane == .attention && ticket.status != progress {
                Text(verbatim: ticket.status).font(studio.secondary.weight(.semibold)).foregroundColor(studio.colors.warning)
            }
            if !progress.isEmpty && !label.contains(progress) {
                Label(progress, systemImage: ticket.lane == .attention ? "bell" : "clock")
                    .font(studio.secondary).foregroundColor(studio.colors.text).fixedSize(horizontal: false, vertical: true)
            }
            footer
        }
        .multilineTextAlignment(.leading)
        .padding(studio.controlInset).frame(maxWidth: .infinity, alignment: .leading)
        .background(shape.fill(studio.colors.paper))
        .overlay(shape.stroke(selected || hovered ? studio.colors.accent : studio.border,
                              lineWidth: selected ? 2 : 1))
        .contentShape(shape)
        .onHover { hovered = $0 }
        .help(tooltip)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var metadata: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: ticket.task.prioritySummary).fontWeight(.semibold).foregroundColor(studio.colors.text)
            if let advisory = ticket.targetNotice.targetAdvisory {
                Text(verbatim: advisory).foregroundColor(studio.colors.warning)
            }
            Label(ticket.teamLabel, systemImage: ticket.boardWorkflow == "trip" ? "person.2" : "terminal")
            Label(ticket.location, systemImage: ticket.originalFolder ? "folder" : "arrow.triangle.branch")
            if ticket.task.isolatedTask && ticket.column == .todo {
                Text(verbatim: ticket.task.taskConcurrency)
            }
            if ticket.task["task_access"]["state"] == "active" {
                Label(ticket.task["task_access"].accessTitle + " on", systemImage: "lock.open")
                    .foregroundColor(studio.colors.accent)
            }
        }.font(studio.secondary).foregroundColor(studio.muted)
    }

    @ViewBuilder private var footer: some View {
        if ticket.column == .review {
            Divider()
            Label("Review result", systemImage: "arrow.right").font(studio.body.weight(.semibold)).foregroundColor(studio.colors.accent)
        } else if position == nil && ticket.liveCount > 0 {
            Divider()
            Label(ticket.liveCount == 1 ? "1 live session" : "\(ticket.liveCount) live sessions", systemImage: "play.circle")
                .font(studio.secondary).foregroundColor(studio.colors.accent)
        }
    }
}
