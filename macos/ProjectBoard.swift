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
        case .todo: return "Add a task using + above."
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
        .padding(20)
        .background(Color(nsColor: .textBackgroundColor))
        .reviewTicketFolder(model, project: project)
    }

    private func header(_ queue: ProjectQueue) -> some View {
        let project = project
        let revision = revision
        let drafts = model.ticketDraftCounts[project.id] ?? 0
        return HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: project["display_name"].text).font(.title.bold())
                    .lineLimit(1).truncationMode(.middle).accessibilityAddTraits(.isHeader)
                HStack(spacing: 6) {
                    if let review = model.folderReview, review.key == TicketFolderReview.binding(project, model.identity),
                       review.inspection.identity == project["repository_identity"].text {
                        Label(review.inspection.branch ?? String(review.inspection.commit.prefix(10)),
                              systemImage: "arrow.triangle.branch").lineLimit(1).truncationMode(.middle)
                    }
                    Text("\(queue.waiting.count) queued · \(queue.underway.count) active").fixedSize()
                    if drafts > 0 {
                        Button("Local drafts (\(drafts))") {
                            model.openOverview(.tickets, revision: revision, project: project.id)
                            if model.page == .tickets && model.projectID == project.id {
                                model.requestedDraftList = project.id
                            }
                        }.buttonStyle(.link).fixedSize()
                    }
                }.font(.callout).foregroundColor(.secondary)
            }
            Spacer(minLength: 4)
            search
            Toggle("Automatic start", isOn: Binding(
                get: { !project["queue_paused"].flag },
                set: { _ in model.toggleAutomaticStart(project: project, revision: revision) }
            )).toggleStyle(.switch).fixedSize().disabled(project.id != model.projectID || model.pending != nil)
                .help("Eligible tasks may start and use provider quota. Tasks with full access can start even when this is off.")
            Menu {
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
                    Text(verbatim: project["queue_paused"].flag ? "Automatic start is off. Original folder tasks will wait." :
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
                if lane == .todo {
                    Button { model.newTicket() } label: { Image(systemName: "plus") }
                        .buttonStyle(.plain).desktopIcon("Add a task").disabled(model.newTicketBlock != nil)
                }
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
        guard ticket.lane == .queued || (ticket.lane == .draft && model.teamAccess(ticket.project).folderChanged) else {
            return ticket.status
        }
        return TicketQueueState(task: ticket.task, project: ticket.project, decisions: model.state["decisions"].items,
                                access: model.teamAccess(ticket.project)).label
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
                Text(verbatim: String(ticket.id.prefix(8))).font(.caption.monospaced())
                    .foregroundColor(.secondary).lineLimit(1)
                Spacer(minLength: 0)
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
                Label(progress, systemImage: "clock").font(.caption).foregroundColor(.secondary)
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
