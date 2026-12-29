import SwiftUI

extension DesktopModel {
    var taskListScope: [String] {
        [generation.uuidString, identity?.instanceKey ?? "", identity?.incarnation ?? "", workspaceProjectID]
    }
}

struct TaskListSplit<Rows: View, Detail: View>: View {
    @Environment(\.studio) private var studio
    var editing = false
    @ViewBuilder let rows: () -> Rows
    @ViewBuilder let detail: () -> Detail

    var body: some View {
        GeometryReader { bounds in
            let wide = bounds.size.width >= 780
            let width = wide ? max(318, bounds.size.width * 0.38) : bounds.size.width
            let height = wide ? bounds.size.height : (editing ? 0 : min(210, bounds.size.height * 0.36))
            // Keep the same editor mounted when the list moves above it.
            ZStack(alignment: .topLeading) {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                        rows()
                    }.padding(studio.inset)
                }
                .frame(width: width, height: height)
                .clipped().accessibilityHidden(height == 0)
                .background(studio.colors.canvas)
                .overlay(alignment: wide ? .trailing : .bottom) {
                    if wide { studio.border.frame(width: 1) } else { Divider() }
                }
                detail()
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    .padding(.leading, wide ? width : 0)
                    .padding(.top, wide ? 0 : height)
            }
        }
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
    }
}

struct TaskListRow: View {
    @Environment(\.studio) private var studio
    let title: String
    let subtitle: String
    let selected: Bool
    let select: () -> Void

    var body: some View {
        Button(action: select) {
            HStack(alignment: .firstTextBaseline, spacing: studio.gap) {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: title).font(studio.body.weight(.semibold)).lineLimit(2)
                    Text(verbatim: subtitle).font(studio.secondary).foregroundColor(studio.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 0)
                if selected {
                    Image(systemName: "checkmark").foregroundColor(studio.colors.accent).accessibilityHidden(true)
                }
            }
            .multilineTextAlignment(.leading).padding(.horizontal, studio.controlInset).padding(.vertical, studio.rowGap)
            .frame(minHeight: studio.metrics.taskRowHeight)
            .background(selected ? studio.colors.paper : Color.clear)
            .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 5) } }
            .clipShape(RoundedRectangle(cornerRadius: studio.radius, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(Text(verbatim: title + ", " + subtitle))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help(Text(verbatim: title + "\n" + subtitle))
    }
}

private struct InboxAttentionRow: Identifiable {
    let ticket: WorkspaceTicket?
    let item: J
    let rank: TaskAttentionRank
    var id: String {
        if let ticket, item.isNull { return "task:" + ticket.id }
        return "attention:" + item.id + ":" + (DesktopActivation.fingerprint(item["target"]) ?? "")
    }

    func reason(for ticket: WorkspaceTicket, actions: TaskAttention, request: QueueEntry?, at now: Date) -> String? {
        if item.isNull || ticket.task["lifecycle"] == "ending" { return actions.reason(for: ticket) }
        guard item["target"]["kind"] == "permission_request" else { return item["reason"].text }
        guard let request, request.item == item, request.taskID == ticket.id else {
            return "Refresh to check this permission request."
        }
        let step = request.step(at: now)
        if step.owner == .unknown, let reason = step.reason { return reason + ". " + step.next + "." }
        return step.reason
    }

    static func rows(state: J, index: WorkspaceIndex, attention: TaskAttention) -> [Self] {
        let cards = index.tickets.filter { $0.attentionCount > 0 }
        let owners = Dictionary(cards.flatMap { ticket in ticket.attentionItems.map { ($0.id, ticket) } },
                                uniquingKeysWith: { first, _ in first })
        let notices = Set(index.notices.map(\.id))
        var rows = [Self]()
        for item in state["attention"].items {
            if notices.contains(item.id) {
                rows.append(Self(ticket: nil, item: item, rank: attention.rank(item, ticket: nil)))
            } else if let ticket = owners[item.id] {
                rows.append(Self(ticket: ticket, item: item, rank: attention.rank(item, ticket: ticket)))
            }
        }
        for ticket in cards where ticket.attentionItems.isEmpty {
            rows.append(Self(ticket: ticket, item: .null, rank: attention.rank(.null, ticket: ticket)))
        }
        return rows.sorted { $0.rank < $1.rank }
    }
}

@MainActor
struct AllProjects: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio

    @FocusState private var searching: Bool
    private var index: WorkspaceIndex { model.workspaceIndex }
    private var query: String { model.ticketFilters.globalSearch.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        let projects = model.state["projects"].items
        let revision = model.state["revision"].text
        let drafts = model.ticketDraftCounts
        let draftCount = drafts.values.reduce(0, +)
        if model.ticketFilters.taskList == .ideas {
            let scoped = projects.filter { model.workspaceProjectID.isEmpty || $0.id == model.workspaceProjectID }
            IdeaList(model: model, projects: scoped, drafts: drafts).id(model.taskListScope)
        } else if model.ticketFilters.needsAttention {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: studio.gap) {
                    chatHolds
                    attention(revision, actions: TaskAttention(state: model.state, tickets: index.tickets))
                }.padding(studio.inset)
            }
        } else {
            home(projects, revision: revision, drafts: drafts, draftCount: draftCount)
        }
    }

    private func home(_ projects: [J], revision: String, drafts: [String: Int], draftCount: Int) -> some View {
        let actions = TaskAttention(state: model.state, tickets: index.tickets)
        return ScrollView {
            LazyVStack(alignment: .leading, spacing: studio.gap) {
                chatHolds
                HStack {
                    VStack(alignment: .leading, spacing: studio.rowGap) {
                        Text(projects.isEmpty ? "Add your first project" : "All projects")
                            .font(studio.title).accessibilityAddTraits(.isHeader)
                        Text(projects.isEmpty ? "Choose a Git folder on this Mac. Review the branch and local changes before adding it." :
                            "Open a board to manage its tasks and queue.").foregroundColor(studio.muted)
                    }
                    Spacer()
                    if !projects.isEmpty {
                        TextField("Find projects and tasks", text: $model.ticketFilters.globalSearch)
                            .textFieldStyle(.roundedBorder).desktopFind($searching)
                            .frame(maxWidth: 190)
                        if !model.ticketFilters.globalSearch.isEmpty {
                            Button("Clear") { model.ticketFilters.globalSearch = "" }.desktopAction(.navigation)
                        }
                    }
                    Button { model.addProject() } label: { Label("Add project", systemImage: "plus") }
                        .desktopAction(projects.isEmpty ? .primary : .secondary)
                        .disabled(model.addProjectRequest != nil)
                }
                if !query.isEmpty && !projects.isEmpty {
                    searchResults(revision, actions: actions)
                } else if projects.isEmpty {
                    HStack(alignment: .top, spacing: studio.gap) {
                        step("folder", "Add a project", "Add a Git folder and set up one agent or a team.")
                        step("pencil", "Describe a task", "Explain the change and choose when to start.")
                        step("checkmark.circle", "Review the result", "Review the edits and checks before accepting.")
                    }.padding(.top, studio.inset)
                } else {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 295), spacing: studio.gap)], spacing: studio.gap) {
                        ForEach(projects, id: \.id) { project in
                            projectCard(project)
                        }
                    }
                }
                if query.isEmpty && (!projects.isEmpty || !index.notices.isEmpty) {
                    attention(revision, actions: actions)
                    taskGroup(.running, title: "In progress", revision: revision, actions: actions)
                    taskGroup(.draft, title: "Drafts", extra: draftCount, revision: revision, actions: actions)
                    LocalDraftLinks(model: model, projects: projects, revision: revision, drafts: drafts)
                }
            }.padding(studio.inset)
        }.background(studio.colors.canvas)
    }

    @ViewBuilder private var chatHolds: some View {
        ForEach(model.state["chat"]["rows"].items.filter { $0["folder_unverified"].flag }, id: \.id) { row in
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Label("Task starts are waiting for a Chat folder", systemImage: "folder.badge.questionmark")
                    .font(studio.body.weight(.semibold))
                Text(verbatim: row["title"].text + " · " + row["folder"].text).textSelection(.enabled)
                Text("Argus Prime cannot verify which project owns this folder. Reconnect it or close the chat.")
                Button("Review chat") {
                    model.showChats(project: row["project_id"].text, target: ChatTarget(row))
                }.disabled(model.busy || !model.terminalOwner.isEmpty || model.confirmation != nil)
            }.taskPanel()
        }
    }

    @ViewBuilder private func attention(_ revision: String, actions: TaskAttention) -> some View {
        let rows = InboxAttentionRow.rows(state: model.state, index: index, attention: actions)
        let permissions = Dictionary(grouping: model.queueRequests.filter {
            $0.item["target"]["kind"] == "permission_request"
        }, by: { $0.item.id })
        groupHeading(.attention, title: "Needs you", count: rows.count)
        ForEach(rows) { row in
            if let ticket = row.ticket {
                let matches = permissions[row.item.id]
                let request = matches?.count == 1 ? matches?.first : nil
                PermissionDeadline(deadline: request?.deadline) { now in
                    let reason = row.reason(for: ticket, actions: actions, request: request, at: now)
                    taskRow(ticket, revision: revision, reason: reason, item: row.item)
                }
                HeldTasks(model: model, item: row.item, revision: revision)
            } else {
                ProjectNotice(model: model, item: row.item, revision: revision)
            }
        }
    }

    private func step(_ symbol: String, _ title: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Image(systemName: symbol).foregroundColor(studio.colors.accent).font(.title2)
                .frame(width: 44, height: 44).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
            Text(title).font(studio.body.weight(.semibold))
            Text(text).foregroundColor(studio.muted)
        }.taskPanel()
    }

    private func projectCard(_ project: J) -> some View {
        let tickets = index.byProject[project.id] ?? []
        let queue = ProjectQueue(tickets)
        let ready = model.state.canAddTask(to: project.id)
        let path = project["repository_path"].text
        let revision = model.state["revision"].text
        return VStack(alignment: .leading, spacing: studio.gap) {
            Button { model.filterWorkspace(project.id) } label: {
                HStack(spacing: studio.gap) {
                    ProjectBadge(project: project).scaleEffect(1.6).padding(6)
                    VStack(alignment: .leading, spacing: studio.rowGap) {
                        Text(verbatim: project["display_name"].text).font(.title3.bold()).lineLimit(2)
                        Text(verbatim: (path as NSString).abbreviatingWithTildeInPath)
                            .foregroundColor(studio.muted).lineLimit(1).truncationMode(.middle).help(path)
                    }
                    Spacer()
                    Image(systemName: "chevron.right").foregroundColor(studio.muted)
                }.frame(minHeight: studio.row).contentShape(Rectangle())
            }.buttonStyle(.plain).help("Open board for " + project["display_name"].text)
            Divider()
            HStack(spacing: studio.gap) {
                if project["archived"].flag {
                    StudioBadge("Archived")
                } else if !ready {
                    Button("Finish setup") {
                        model.openOverview(.projects, revision: revision, project: project.id)
                        if model.page == .projects && model.projectID == project.id { model.projectSetupPanel = "Setup" }
                    }.desktopAction(.secondary)
                } else {
                    StudioBadge("Ready", .success)
                }
                Spacer(minLength: 0)
                Text(queue.summary).font(studio.secondary).foregroundColor(studio.muted).multilineTextAlignment(.trailing)
            }.frame(minHeight: studio.row)
        }.studioCard()
    }

    @ViewBuilder private func searchResults(_ revision: String, actions: TaskAttention) -> some View {
        let projects = model.state["projects"].items.filter {
            $0["display_name"].text.localizedCaseInsensitiveContains(query) ||
                $0["repository_path"].text.localizedCaseInsensitiveContains(query)
        }
        let tasks = index.tickets.filter { $0.matches(query) }
        let notices = index.notices.filter {
            $0["title"].text.localizedCaseInsensitiveContains(query) || $0["reason"].text.localizedCaseInsensitiveContains(query)
        }
        if projects.isEmpty && tasks.isEmpty && notices.isEmpty {
            Text("No results. Try another search.").foregroundColor(.secondary).taskPanel()
        }
        ForEach(projects, id: \.id) { project in projectCard(project) }
        ForEach(notices, id: \.id) { item in ProjectNotice(model: model, item: item, revision: revision) }
        taskRows(tasks, revision: revision, actions: actions)
    }

    @ViewBuilder private func taskGroup(_ lane: TicketLane, title: String, extra: Int = 0, revision: String,
                                        actions: TaskAttention) -> some View {
        let rows = index.tickets.filter { $0.lane == lane }
        groupHeading(lane, title: title, count: rows.count + extra)
        taskRows(rows, revision: revision, actions: actions)
    }

    @ViewBuilder private func groupHeading(_ lane: TicketLane, title: String, count: Int) -> some View {
        HStack {
            Image(systemName: lane.symbol).foregroundColor(lane == .attention ? studio.colors.warning : studio.colors.accent)
            Text(title).font(.title3.bold())
            Text("\(count)").font(studio.secondary.bold()).foregroundColor(studio.muted)
        }.padding(.top, studio.gap).accessibilityAddTraits(.isHeader)
        if count == 0 {
            Text(lane == .attention ? "No tasks in this section. Check Queue for other requests." :
                 lane == .running ? "No tasks in progress on the board." : "No drafts on the board.")
                .foregroundColor(studio.muted).studioCard()
        }
    }

    private func taskRows(_ rows: [WorkspaceTicket], revision: String, actions: TaskAttention) -> some View {
        ForEach(rows) { ticket in
            taskRow(ticket, revision: revision, reason: actions.reason(for: ticket))
        }
    }

    private func taskRow(_ ticket: WorkspaceTicket, revision: String, reason: String?, item: J = .null) -> some View {
        let origin = model.binding
        let identity = model.identity
        let outcome = ticket.task["active_attempt"]["progression"]
        let primary = item.isNull || item == ticket.attentionItems.first
        let summary = outcome.exceptionAccepted ? (outcome.acceptanceLabel ?? ticket.status) : ticket.status
        let status = primary ? summary : item["title"].text
        let warning = outcome.exceptionAccepted || ticket.lane == .attention
        return Button {
            guard origin == model.binding, identity != nil, identity == model.identity, !model.readOnly,
                  revision == origin.revision, model.state.row("tasks", ticket.id) == ticket.task else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            if item["target"].isNull {
                model.openBoardTicket(ticket, revision: revision)
            } else {
                model.openCurrentAttention(item, origin: origin, identity: identity, revision: revision)
            }
        } label: {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                HStack(spacing: studio.gap) {
                    Text(verbatim: ticket.project["display_name"].text).lineLimit(1)
                        .frame(maxWidth: 140, alignment: .leading).foregroundColor(studio.muted)
                    Text(verbatim: ticket.task["title"].text).fontWeight(.semibold).lineLimit(2)
                    Spacer()
                    Label(status, systemImage: outcome.exceptionAccepted ? "exclamationmark.triangle" : ticket.statusSymbol)
                        .font(studio.secondary.weight(.semibold)).foregroundColor(warning ? studio.colors.warning : studio.colors.text)
                        .frame(maxWidth: 190, alignment: .trailing)
                    Image(systemName: "chevron.right").foregroundColor(studio.muted).accessibilityHidden(true)
                }
                Text(verbatim: ticket.workflow + " · " + ticket.task.prioritySummary)
                    .font(studio.secondary).foregroundColor(studio.muted)
                if !item.isNull {
                    Text(verbatim: model.state.attentionReference(item)).font(studio.secondary)
                }
                if let reason, !reason.isEmpty, !status.contains(reason) {
                    Text(verbatim: reason).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
                }
            }.multilineTextAlignment(.leading).taskPanel().contentShape(Rectangle())
                .accessibilityElement(children: .combine)
        }.buttonStyle(.plain).help(ticket.id).accessibilityHint(item["target"].isNull ? "Open task details" : "Review this request")
    }
}

@MainActor
struct LocalDraftLinks: View {
    @ObservedObject var model: DesktopModel
    let projects: [J]
    let revision: String
    let drafts: [String: Int]

    var body: some View {
        ForEach(projects, id: \.id) { project in
            if let count = drafts[project.id], count > 0 {
                Button { model.openLocalDrafts(project, revision: revision) } label: {
                    Label("\(project["display_name"].text) · Drafts on this Mac (\(count))", systemImage: "square.and.pencil")
                }.desktopAction(.navigation)
            }
        }
    }
}

extension View {
    func taskPanel() -> some View { studioCard() }
}

private extension J {
    func attentionReference(_ item: J) -> String {
        let target = item["target"]
        let request = row("permission_requests", target["request_id"].text)
        let session = row("active_sessions", target["session_id"].text)
        let role = request["actor"].present ? request["actor"] : session["role"]
        let reference = String((request.isNull ? item.id : request.id).suffix(8))
        let time = request["created_at"].present ? request["created_at"].localTime : ""
        return [desktopWords(role.text), request["tool_name"].text, time, reference]
            .filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

@MainActor
struct ProjectNotice: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    let item: J
    let revision: String
    var focused = false

    private var currentSetup: J? {
        let target = item["target"]
        guard target["kind"] == "project_setup", !target["setup_operation_id"].text.isEmpty,
              model.state["projects"].items.contains(where: {
                  $0["id"] == target["project_id"] && $0["trip"]["setup_operation_id"] == target["setup_operation_id"]
              }) else { return nil }
        let matches = model.state["trip_setups"].items.filter {
            $0["project_id"] == target["project_id"] && $0["setup_operation_id"] == target["setup_operation_id"]
        }
        return matches.count == 1 ? matches.first : nil
    }

    private func setupSessions(_ setup: J?) -> [J] {
        guard let setup else { return [] }
        return model.state["active_sessions"].items.filter {
            $0["setup_operation_id"] == setup["setup_operation_id"] && $0["status"] == "running"
        }
    }

    var body: some View {
        let target = item["target"]
        let origin = model.binding
        let identity = model.identity
        let current = {
            guard identity != nil, model.identity == identity, model.binding == origin, origin.revision == revision,
                  !model.readOnly, model.state.row("attention", item.id) == item else {
                model.showError(DesktopError.stale.localizedDescription)
                return false
            }
            return true
        }
        let setup = currentSetup
        let sessions = setupSessions(setup)
        let projectSetup = target["kind"] == "project_setup"
        let run = model.preparation.flatMap {
            projectSetup && $0.projectID == target["project_id"].text &&
                ($0.projectSetup || (setup != nil && !$0.taskID.isEmpty)) ? $0 : nil
        }
        let action = projectSetup ? "Project setup" : item["action"]["label"].text
        let detail = VStack(alignment: .leading, spacing: studio.rowGap) {
            if let run {
                Text(verbatim: run.title).font(studio.body.weight(.semibold))
                Text(verbatim: run.status)
            } else if projectSetup {
                let project = model.state["projects"].items.first { $0["id"] == target["project_id"] }
                Text(verbatim: project?["display_name"].text ?? "").font(studio.body.weight(.semibold))
                if !sessions.isEmpty {
                    Text("Agent checks are running. Review progress in Project setup.")
                } else if setup != nil {
                    Text("Continue or cancel the team check in Project setup.")
                } else {
                    Text("Finish setting up your team to use TRIP.")
                }
            } else {
                if !focused { Text(verbatim: item["title"].text).font(studio.body.weight(.semibold)) }
                Text(verbatim: item["reason"].text).font(studio.body).textSelection(.enabled)
                if target["kind"] == "permission_request" {
                    Text(verbatim: model.state.attentionReference(item)).font(studio.secondary)
                }
            }
            ForEach(sessions, id: \.id) { session in
                if !session["native_prompt"].isNull && !session["native_prompt"]["dismissed"].flag {
                    Text(session["provider"] == "agy" ? "Waiting for you in Antigravity" : "Check the agent’s terminal.")
                    Button("Open \(desktopWords(session["role"].text)) session · \(String(session.id.suffix(8)))") {
                        guard current(), model.state.row("active_sessions", session.id) == session else { return }
                        model.openOverview(.sessions, revision: revision, project: target["project_id"].text,
                                           session: session.id)
                    }.desktopAction(.navigation)
                }
            }
            if let run, run.projectSetup {
                Button("Return to setup") {
                    guard current() else { return }
                    guard model.preparation === run else { model.showError(DesktopError.stale.localizedDescription); return }
                    model.openOverview(.projects, revision: revision, project: run.projectID)
                    if run.selected(model) { run.advance(model) }
                }.desktopAction(.navigation)
            } else if let run, !run.taskID.isEmpty {
                Button("Open task") {
                    guard current(), model.preparation === run else { return }
                    model.openOverview(.inbox, revision: revision, project: run.projectID, task: run.taskID)
                }.desktopAction(.navigation)
            } else if !target.isNull {
                Button(action) {
                    model.openCurrentAttention(item, origin: origin, identity: identity, revision: revision)
                }.desktopAction(focused ? .primary : .navigation)
            }
            HeldTasks(model: model, item: item, revision: revision)
            if !item["details"].text.isEmpty || (projectSetup && setup != nil && !item["reason"].text.isEmpty) {
                StudioDisclosure("Details") {
                    if projectSetup && setup != nil { Text(verbatim: item["reason"].text).textSelection(.enabled) }
                    Text(verbatim: item["details"].text).font(studio.code).textSelection(.enabled)
                }
            }
        }
        if focused {
            detail
            Text(verbatim: item.id).font(studio.code).foregroundColor(studio.muted).textSelection(.enabled)
        } else {
            detail.studioCard()
                .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(studio.colors.warning.opacity(0.6)))
                .padding(.bottom, studio.rowGap)
        }
    }
}

@MainActor
struct HeldTasks: View {
    @ObservedObject var model: DesktopModel
    let item: J
    let revision: String

    var body: some View {
        let origin = model.binding
        ForEach(item["held_tasks"].items, id: \.heldTaskID) { held in
            let task = model.state.row("tasks", held.heldTaskID)
            Button(task.isNull ? held.heldTaskID : task["title"].text + " · " + task.prioritySummary) {
                var target = held
                target["kind"] = "task"
                guard origin == model.binding, origin.revision == revision, !model.readOnly,
                      model.state.row("attention", item.id) == item, model.state.resolves(target) else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.openOverview(.inbox, revision: revision, project: task["project_id"].text, task: held.heldTaskID)
            }.desktopAction(.navigation)
        }
    }
}

private extension J {
    var heldTaskID: String { self["task_id"].text }
}
