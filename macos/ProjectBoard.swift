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
        case .todo: return "Choose New task to get started."
        case .progress: return "No tasks are running."
        case .review: return "Finished work will appear here for your review."
        case .done: return "Completed tasks will appear here."
        }
    }
}

extension WorkspaceTicket {
    var column: BoardColumn {
        switch task["lifecycle"].text {
        case "backlog", "ready": return .todo
        case "done", "cancelled": return .done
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
        occupying = underway.first { $0.originalFolder && !$0.task["active_attempt"].id.isEmpty }
    }

    var summary: String {
        let review = underway.filter { $0.column == .review }.count
        return "\(waiting.count) queued · \(underway.count - review) in progress · \(review) for review"
    }

    func position(_ id: String) -> Int? {
        waiting.firstIndex { $0.id == id }.map { $0 + 1 }
    }

    func earlierTask(for ticket: WorkspaceTicket, decisions: [J]) -> WorkspaceTicket? {
        guard ticket.originalFolder, ticket.task["lifecycle"] == "ready" else { return nil }
        let decision = TicketQueueState(task: ticket.task, project: ticket.project, decisions: decisions).decision
        let blocker = decision["primary_blocker"]
        let id = blocker["evidence"]["task_id"].text
        guard decision["reason_code"] == "scheduler.original_queue_wait",
              blocker["code"] == decision["reason_code"], !id.isEmpty, id != ticket.id else { return nil }
        // A task that needs a folder recheck can still hold its place in this queue.
        return tickets.first { $0.id == id && $0.project.id == ticket.project.id && $0.originalFolder && $0.column == .todo }
    }
}

@MainActor
struct ProjectBoard: View {
    @ObservedObject var model: DesktopModel
    @FocusState private var searching: Bool
    private var project: J { model.state.row("projects", model.workspaceProjectID) }
    private var workflow: J { model.state.workflowForProject(project.id) }
    private var revision: String { model.state["revision"].text }
    private var filtered: Bool {
        let filter = model.ticketFilters
        return !filter.workflow.isEmpty || filter.highPriority || !filter.boardSearch.isEmpty
    }

    private func matches(_ ticket: WorkspaceTicket, query: String) -> Bool {
        let filter = model.ticketFilters
        if filter.highPriority && ticket.task["priority"].number != 1 { return false }
        let family = ticket.task["workflow"]["family"].text
        if !filter.workflow.isEmpty && filter.workflow != (family.isEmpty ? "trip" : family) { return false }
        return ticket.matches(query)
    }

    var body: some View {
        let all = model.workspaceTickets
        let queue = ProjectQueue(all)
        let query = model.ticketFilters.boardSearch.trimmingCharacters(in: .whitespacesAndNewlines)
        let tickets = all.filter { matches($0, query: query) }
        let notices = model.workspaceIndex.notices.filter { $0["target"]["project_id"].text == project.id }
        VStack(alignment: .leading, spacing: 16) {
            header(queue)
            if !workflow.canCreateTasks && !all.isEmpty {
                ProjectSetupPrompt(model: model, compact: true)
            }
            if !notices.isEmpty {
                ScrollView {
                    ForEach(notices, id: \.id) { item in
                        ProjectNotice(model: model, item: item, revision: revision)
                    }
                }.frame(maxHeight: 116)
            } else if let review = model.folderReview, review.key == TicketFolderReview.binding(project, model.identity),
                      let issue = review.change(in: project) {
                HStack {
                    Label(issue, systemImage: "exclamationmark.triangle").foregroundColor(.orange)
                    Spacer()
                    Button("Review folder") { model.openOverview(.projects, revision: revision, project: project.id) }
                }
            } else if let occupant = queue.occupying {
                queueBanner(queue, occupant: occupant)
            }
            if all.isEmpty && !workflow.canCreateTasks {
                VStack(spacing: 15) {
                    ProjectSetupPrompt(model: model, compact: false)
                    if model.preparation == nil {
                        Label("Adding a folder doesn’t start any work.", systemImage: "checkmark.shield")
                            .font(.callout).foregroundColor(.secondary)
                    }
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                taskColumns(queue: queue, all: all, tickets: tickets)
            }
        }
        .padding(20)
        .background(Color(nsColor: .textBackgroundColor))
        .reviewTicketFolder(model, project: project)
    }

    @ViewBuilder private func taskColumns(queue: ProjectQueue, all: [WorkspaceTicket], tickets: [WorkspaceTicket]) -> some View {
        if filtered {
            HStack {
                Text(tickets.isEmpty ? "No matching tasks." : "Showing \(tickets.count) of \(all.count) tasks.")
                Button("Clear filters") { model.ticketFilters = TicketFilters() }.desktopAction(.navigation)
            }.foregroundColor(.secondary)
        }
        GeometryReader { proxy in
            let width = max(165, (proxy.size.width - 36) / 4)
            ScrollViewReader { reader in
                ScrollView(.horizontal) {
                    HStack(alignment: .top, spacing: 12) {
                        ForEach(BoardColumn.allCases, id: \.self) { lane in
                            column(lane, tickets: tickets.filter { $0.column == lane }, queue: queue, revision: revision)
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

    private func header(_ queue: ProjectQueue) -> some View {
        let project = project
        let revision = revision
        let drafts = model.ticketDraftCounts[project.id] ?? 0
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: project["display_name"].text).font(.title.bold())
                        .lineLimit(1).truncationMode(.middle).accessibilityAddTraits(.isHeader)
                    Text(queue.waiting.isEmpty && queue.underway.isEmpty ? workflow.enabledWorkflows : queue.summary)
                        .foregroundColor(.secondary)
                }
                Spacer(minLength: 4)
                if drafts > 0 {
                    Button("On this Mac (\(drafts))") {
                        model.openOverview(.tickets, revision: revision, project: project.id)
                        if model.page == .tickets && model.projectID == project.id {
                            model.requestedDraftList = project.id
                        }
                    }.buttonStyle(.link).help("Open local drafts")
                }
                if !model.workspaceTickets.isEmpty { search }
                actions
            }
            if workflow.canCreateTasks || !model.workspaceTickets.isEmpty || project["run_controls"]["enabled"].flag ||
                model.state["tasks"].items.contains(where: {
                    $0["project_id"].text == project.id && $0["lifecycle"] == "ready" && !$0["archived"].flag
                }) {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Start queued tasks").fontWeight(.semibold)
                        Text(project["run_controls"]["enabled"].flag
                             ? QueueLimits.status(project["run_controls"])
                             : project["queue_paused"].flag ? "You choose when to start." : "Starts can use credits.")
                            .font(.callout).foregroundColor(.secondary)
                    }
                    Spacer()
                    WhileAwayButton(model: model)
                    QueuePreviewButton(model: model, project: project)
                        .id([model.state["incarnation"].text, project.id])
                    Picker("Start queued tasks", selection: Binding(
                        get: { !project["queue_paused"].flag },
                        set: { automatic in
                            if automatic == project["queue_paused"].flag {
                                model.toggleAutomaticStart(project: project, revision: revision)
                            }
                        })) {
                            Text("Manual").tag(false)
                            Text("Automatic").tag(true)
                        }.labelsHidden().pickerStyle(.segmented).frame(width: 194)
                        .disabled(project.id != model.projectID || model.pending != nil || model.busy || model.readOnly)
                    DesktopHelp("Start queued tasks", "This setting applies to this project’s current and future queue. Drafts stay drafts. Switching to Manual doesn’t stop running work, individual starts, checks you’ve approved or tasks with Full access.")
                }
                .padding(12).background(Color.secondary.opacity(0.055), in: RoundedRectangle(cornerRadius: 10))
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
            Picker("Workflow", selection: $model.ticketFilters.workflow) {
                Text("All workflows").tag("")
                Text("TRIP").tag("trip")
                Text("Single agent").tag("single_agent")
            }.pickerStyle(.inline)
            Toggle("High priority only", isOn: $model.ticketFilters.highPriority)
        } label: {
            Image(systemName: filtered ? "line.3.horizontal.decrease.circle.fill" : "ellipsis.circle")
                .font(.title2).foregroundColor(filtered ? .accentColor : .secondary)
        }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Project actions and filters")
    }

    private var search: some View {
        HStack(spacing: 7) {
            Image(systemName: "magnifyingglass").foregroundColor(.secondary)
            TextField("Find a task", text: $model.ticketFilters.boardSearch)
                .textFieldStyle(.plain).desktopFind($searching)
            if model.ticketFilters.boardSearch.isEmpty {
                Text("⌘F").font(.caption).foregroundColor(.secondary)
            } else {
                Button { model.ticketFilters.boardSearch = "" } label: {
                    Image(systemName: "xmark.circle.fill")
                }.buttonStyle(.plain).desktopIcon("Clear search")
            }
        }.padding(.horizontal, 9).frame(minWidth: 145, maxWidth: 205, minHeight: 29)
            .background(RoundedRectangle(cornerRadius: 7).fill(Color(nsColor: .controlBackgroundColor)))
            .overlay(RoundedRectangle(cornerRadius: 7).stroke(searching ? Color.accentColor : Color.secondary.opacity(0.22)))
    }

    private func queueBanner(_ queue: ProjectQueue, occupant: WorkspaceTicket) -> some View {
        let revision = revision
        return HStack(spacing: 14) {
            Image(systemName: "square.stack.3d.up").font(.title2).foregroundColor(.accentColor)
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: occupant.task["title"].text + " · Original folder").fontWeight(.semibold).lineLimit(1)
                if let next = queue.waiting.first(where: { $0.originalFolder }) {
                    let first = queue.earlierTask(for: next, decisions: model.state["decisions"].items) ?? next
                    Text(verbatim: project["queue_paused"].flag ? "Manual starts · The next task waits for this folder." :
                         "Waiting for this folder · " + first.task["title"].text)
                        .lineLimit(2).foregroundColor(.secondary)
                } else {
                    Text("Other tasks in this folder will wait until this one finishes.")
                        .foregroundColor(.secondary)
                }
            }
            Spacer()
            Button("Open task") { model.openBoardTicket(occupant, revision: revision) }
        }.padding(13).background(Color.accentColor.opacity(0.09), in: RoundedRectangle(cornerRadius: 11))
    }

    private func column(_ lane: BoardColumn, tickets: [WorkspaceTicket], queue: ProjectQueue, revision: String) -> some View {
        let selected = tickets.first { $0.id == model.taskID }?.id
        return VStack(spacing: 0) {
            HStack(spacing: 7) {
                Image(systemName: lane.symbol).foregroundColor(lane.color)
                Text(lane.rawValue).fontWeight(.semibold)
                Text("\(tickets.count)").font(.caption.bold())
                    .padding(.horizontal, 5).padding(.vertical, 2)
                    .background(Color.secondary.opacity(0.1), in: RoundedRectangle(cornerRadius: 5))
                Spacer(minLength: 0)
            }.padding(13)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 12) {
                        if tickets.isEmpty {
                            Text(filtered ? "No matches" : lane.placeholder)
                                .font(.callout).foregroundColor(.secondary).multilineTextAlignment(.center)
                                .padding(15).frame(maxWidth: .infinity, minHeight: 100)
                                .overlay(RoundedRectangle(cornerRadius: 9)
                                    .stroke(Color.secondary.opacity(0.35), style: StrokeStyle(dash: [5, 4])))
                        }
                        ForEach(tickets) { ticket in
                            Button { model.openBoardTicket(ticket, revision: revision) } label: {
                                BoardCard(ticket: ticket, selected: selected == ticket.id,
                                          position: queue.position(ticket.id), progress: progress(ticket))
                            }
                            .buttonStyle(.plain).accessibilityHint("Open task details")
                            .contextMenu {
                                Button("Copy task ID") {
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(ticket.id, forType: .string)
                                }
                            }.id(ticket.id)
                        }
                    }.padding(.horizontal, 10).padding(.top, 2).padding(.bottom, 16)
                }
                .onAppear { if let selected { proxy.scrollTo(selected) } }
                .onChange(of: selected) { id in if let id { proxy.scrollTo(id) } }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .background(Color.secondary.opacity(0.045), in: RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).stroke(Color.secondary.opacity(0.17)))
    }

    private func progress(_ ticket: WorkspaceTicket) -> String {
        guard ticket.task["lifecycle"] == "ready" || (ticket.lane == .draft && model.teamAccess(ticket.project).folderChanged) else {
            return ticket.status
        }
        return TicketQueueState(task: ticket.task, project: ticket.project, decisions: model.state["decisions"].items,
                                access: model.teamAccess(ticket.project)).progress.message
    }
}

private struct BoardCard: View {
    let ticket: WorkspaceTicket
    let selected: Bool
    let position: Int?
    let progress: String
    @State private var hovered = false

    private var label: String {
        if let position { return "#\(position) in queue" }
        if ticket.column == .review { return "Ready to review" }
        return progress
    }

    var body: some View {
        let tint: Color = ticket.column == .review ? .orange : ticket.statusColor
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 6) {
                Text(verbatim: label).font(.caption.weight(.semibold)).foregroundColor(tint)
                    .padding(.horizontal, 6).padding(.vertical, 4)
                    .background(tint.opacity(0.10), in: RoundedRectangle(cornerRadius: 5))
            }
            Text(verbatim: ticket.task["title"].text)
                .font(.system(size: 15, weight: .semibold)).lineLimit(3).fixedSize(horizontal: false, vertical: true)
            VStack(alignment: .leading, spacing: 6) {
                Label(ticket.teamLabel, systemImage: ticket.workflow == "TRIP" ? "person.2" : "terminal")
                Label(ticket.location, systemImage: ticket.originalFolder ? "folder" : "arrow.triangle.branch")
                if ticket.task["task_access"]["state"] == "active" {
                    Label("Full access · Manage →", systemImage: "lock.open")
                        .foregroundColor(.accentColor)
                }
            }.font(.callout).foregroundColor(.secondary)
            if ticket.column == .review {
                Divider()
                Label("Review result", systemImage: "arrow.right").font(.body.weight(.semibold)).foregroundColor(.accentColor)
            } else if position != nil {
                Divider()
                Label(progress, systemImage: "clock").font(.callout).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            } else if ticket.liveCount > 0 {
                Divider()
                HStack {
                    Circle().fill(Color.accentColor).frame(width: 6, height: 6)
                    Text("\(ticket.liveCount) live")
                    Spacer()
                    Text("Open →").fontWeight(.medium)
                }.font(.callout)
            }
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(shape.fill(Color(nsColor: .controlBackgroundColor)))
        .overlay(shape.stroke(selected || hovered ? Color.accentColor : Color.secondary.opacity(0.22),
                              lineWidth: selected ? 2 : 1))
        .contentShape(shape)
        .onHover { hovered = $0 }
        .help(ticket.task["title"].text + "\n" + progress + "\n" + ticket.id)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
