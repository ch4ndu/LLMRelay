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
                    LazyVStack(alignment: .leading, spacing: studio.compact ? 4 : 8) {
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
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(verbatim: title).font(.headline).lineLimit(2)
                    Text(verbatim: subtitle).foregroundColor(studio.muted).lineLimit(2)
                }
                Spacer(minLength: 0)
                if selected {
                    Image(systemName: "checkmark").foregroundColor(studio.colors.accent).accessibilityHidden(true)
                }
            }
            .multilineTextAlignment(.leading).padding(.horizontal, 14).padding(.vertical, studio.compact ? 6 : 11)
            .background(selected ? studio.colors.paper : Color.clear)
            .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 5) } }
            .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(Text(verbatim: title + ", " + subtitle))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help(Text(verbatim: title + "\n" + subtitle))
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
                    attention(revision)
                }.padding(studio.inset)
            }
        } else {
            home(projects, revision: revision, drafts: drafts, draftCount: draftCount)
        }
    }

    private func home(_ projects: [J], revision: String, drafts: [String: Int], draftCount: Int) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: studio.gap) {
                chatHolds
                HStack {
                    VStack(alignment: .leading, spacing: 6) {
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
                    searchResults(revision)
                } else if projects.isEmpty {
                    HStack(alignment: .top, spacing: 14) {
                        step("folder", "Add a project", "Add a Git folder and set up one agent or a team.")
                        step("pencil", "Describe a task", "Explain the change and choose when to start.")
                        step("checkmark.circle", "Review the result", "Review the edits and checks before accepting.")
                    }.padding(.top, 12)
                } else {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 295), spacing: 14)], spacing: 14) {
                        ForEach(projects, id: \.id) { project in
                            projectCard(project)
                        }
                    }
                }
                if query.isEmpty && (!projects.isEmpty || !index.notices.isEmpty) {
                    attention(revision)
                    taskGroup(.running, title: "In progress", revision: revision)
                    taskGroup(.draft, title: "Drafts", extra: draftCount, revision: revision)
                    LocalDraftLinks(model: model, projects: projects, revision: revision, drafts: drafts)
                }
            }.padding(studio.inset + 6)
        }.background(studio.colors.canvas)
    }

    @ViewBuilder private var chatHolds: some View {
        ForEach(model.state["chat"]["rows"].items.filter { $0["folder_unverified"].flag }, id: \.id) { row in
            VStack(alignment: .leading, spacing: 6) {
                Label("Task starts are waiting for a Chat folder", systemImage: "folder.badge.questionmark")
                    .font(.headline)
                Text(verbatim: row["title"].text + " · " + row["folder"].text).textSelection(.enabled)
                Text("AgentPane cannot verify which project owns this folder. Reconnect it or close the chat.")
                Button("Review chat") {
                    model.showChats(project: row["project_id"].text, target: ChatTarget(row))
                }.disabled(model.busy || !model.terminalOwner.isEmpty || model.confirmation != nil)
            }.taskPanel()
        }
    }

    @ViewBuilder private func attention(_ revision: String) -> some View {
        taskGroup(.attention, title: "Needs you", extra: index.notices.count, revision: revision)
        ForEach(index.notices, id: \.id) { item in
            ProjectNotice(model: model, item: item, revision: revision)
        }
    }

    private func step(_ symbol: String, _ title: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Image(systemName: symbol).foregroundColor(studio.colors.accent).font(.title2)
                .frame(width: 44, height: 44).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 12))
            Text(title).font(.headline)
            Text(text).foregroundColor(.secondary)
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
                HStack(spacing: 14) {
                    ProjectBadge(project: project).scaleEffect(1.6).padding(6)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(verbatim: project["display_name"].text).font(.title3.bold()).lineLimit(2)
                        Text(verbatim: (path as NSString).abbreviatingWithTildeInPath)
                            .foregroundColor(studio.muted).lineLimit(1).truncationMode(.middle).help(path)
                    }
                    Spacer()
                    Image(systemName: "chevron.right").foregroundColor(studio.muted)
                }.frame(minHeight: studio.row).contentShape(Rectangle())
            }.buttonStyle(.plain).help("Open board for " + project["display_name"].text)
            Divider()
            HStack(spacing: 8) {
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
                Text(queue.summary).font(.callout).foregroundColor(studio.muted).multilineTextAlignment(.trailing)
            }.frame(minHeight: studio.row)
        }.studioCard()
    }

    @ViewBuilder private func searchResults(_ revision: String) -> some View {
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
        taskRows(tasks, revision: revision)
    }

    @ViewBuilder private func taskGroup(_ lane: TicketLane, title: String, extra: Int = 0, revision: String) -> some View {
        let rows = index.tickets.filter { $0.lane == lane }
        HStack {
            Image(systemName: lane.symbol).foregroundColor(lane == .attention ? studio.colors.warning : studio.colors.accent)
            Text(title).font(.title3.bold())
            Text("\(rows.count + extra)").font(.caption.bold()).foregroundColor(.secondary)
        }.padding(.top, 16)
        if rows.isEmpty && extra == 0 {
            Text(lane == .attention ? "No tasks in this section. Check Queue for other requests." :
                 lane == .running ? "No tasks in progress on the board." : "No drafts on the board.")
                .foregroundColor(studio.muted).studioCard()
        }
        taskRows(rows, revision: revision)
    }

    private func taskRows(_ rows: [WorkspaceTicket], revision: String) -> some View {
        ForEach(rows) { ticket in
            Button {
                model.openBoardTicket(ticket, revision: revision)
            } label: {
                HStack(spacing: 14) {
                    Text(verbatim: ticket.project["display_name"].text).lineLimit(1)
                        .frame(maxWidth: 140, alignment: .leading).foregroundColor(.secondary)
                    Text(verbatim: ticket.task["title"].text).fontWeight(.semibold).lineLimit(2)
                    Spacer()
                    let outcome = ticket.task["active_attempt"]["progression"]
                    Label(outcome.acceptanceLabel ?? ticket.status, systemImage: outcome.exceptionAccepted ? "exclamationmark.triangle" : ticket.statusSymbol)
                        .font(.callout.weight(.medium)).foregroundColor(outcome.exceptionAccepted ? studio.colors.warning : ticket.statusColor)
                        .frame(maxWidth: 190, alignment: .trailing)
                    Image(systemName: "chevron.right").foregroundColor(.secondary)
                }.taskPanel().contentShape(Rectangle())
            }.buttonStyle(.plain).help(ticket.id)
        }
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
        let setup = currentSetup
        let sessions = setupSessions(setup)
        let projectSetup = target["kind"] == "project_setup"
        let run = model.preparation.flatMap {
            projectSetup && $0.projectID == target["project_id"].text &&
                ($0.projectSetup || (setup != nil && !$0.taskID.isEmpty)) ? $0 : nil
        }
        let action = projectSetup ? "Project setup" : item["action"]["label"].text
        let detail = VStack(alignment: .leading, spacing: 6) {
            if let run {
                Text(verbatim: run.title).font(.headline)
                Text(verbatim: run.status)
            } else if projectSetup {
                let project = model.state["projects"].items.first { $0["id"] == target["project_id"] }
                Text(verbatim: project?["display_name"].text ?? "").font(.headline)
                if !sessions.isEmpty {
                    Text("Agent checks are running. Review progress in Project setup.")
                } else if setup != nil {
                    Text("Continue or cancel the team check in Project setup.")
                } else {
                    Text("Finish setting up your team to use TRIP.")
                }
            } else {
                if !focused { Text(verbatim: item["title"].text).font(.headline) }
                Text(verbatim: item["reason"].text).font(.callout).textSelection(.enabled)
            }
            ForEach(sessions, id: \.id) { session in
                if !session["native_prompt"].isNull && !session["native_prompt"]["dismissed"].flag {
                    Text(session["provider"] == "agy" ? "Waiting for you in Antigravity" : "Check the agent’s terminal.")
                    Button("Open \(desktopWords(session["role"].text)) session · \(String(session.id.suffix(8)))") {
                        model.openOverview(.sessions, revision: revision, project: target["project_id"].text,
                                           session: session.id)
                    }.desktopAction(.navigation)
                }
            }
            if let run, run.projectSetup {
                Button("Return to setup") {
                    guard model.preparation === run else { model.showError(DesktopError.stale.localizedDescription); return }
                    model.openOverview(.projects, revision: revision, project: run.projectID)
                    if run.selected(model) { run.advance(model) }
                }.desktopAction(.navigation)
            } else if let run, !run.taskID.isEmpty {
                Button("Open task") {
                    model.openOverview(.inbox, revision: revision, project: run.projectID, task: run.taskID)
                }.desktopAction(.navigation)
            } else if !target.isNull {
                Button(action) {
                    guard revision == model.state["revision"].text else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.openAttention(target, id: item.id)
                }.desktopAction(focused ? .primary : .navigation)
            }
            HeldTasks(model: model, item: item, revision: revision)
            if !item["details"].text.isEmpty || (projectSetup && setup != nil && !item["reason"].text.isEmpty) {
                StudioDisclosure("Details") {
                    if projectSetup && setup != nil { Text(verbatim: item["reason"].text).textSelection(.enabled) }
                    Text(verbatim: item["details"].text).font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
        if focused {
            detail
            Text(verbatim: item.id).font(.caption.monospaced()).foregroundColor(studio.muted).textSelection(.enabled)
        } else {
            detail.studioCard()
                .overlay(RoundedRectangle(cornerRadius: 15).stroke(studio.colors.warning.opacity(0.6)))
                .padding(.bottom, 6)
        }
    }
}

@MainActor
struct HeldTasks: View {
    @ObservedObject var model: DesktopModel
    let item: J
    let revision: String

    var body: some View {
        ForEach(item["held_tasks"].items, id: \.heldTaskID) { held in
            let task = model.state.row("tasks", held.heldTaskID)
            Button(task.isNull ? held.heldTaskID : task["title"].text) {
                var target = held
                target["kind"] = "task"
                guard model.state.row("attention", item.id) == item, model.state.resolves(target) else {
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
