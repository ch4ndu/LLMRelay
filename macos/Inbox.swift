import SwiftUI

@MainActor
struct AllProjects: View {
    @ObservedObject var model: DesktopModel

    @FocusState private var searching: Bool
    private var index: WorkspaceIndex { model.workspaceIndex }
    private var query: String { model.ticketFilters.globalSearch.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        let projects = model.state["projects"].items
        let revision = model.state["revision"].text
        let drafts = model.ticketDraftCounts
        let draftCount = drafts.values.reduce(0, +)
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                HStack {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(projects.isEmpty ? "Open your first project" : "All projects")
                            .font(.largeTitle.bold()).accessibilityAddTraits(.isHeader)
                        Text(projects.isEmpty ? "Choose a local Git folder. You can check the branch and current edits before adding it." :
                            "Each project has its own queue.").foregroundColor(.secondary)
                    }
                    Spacer()
                    if !projects.isEmpty {
                        TextField("Find across projects", text: $model.ticketFilters.globalSearch)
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
                if !query.isEmpty {
                    searchResults(revision)
                } else if projects.isEmpty {
                    HStack(alignment: .top, spacing: 14) {
                        step("folder", "Open a project", "Add a Git folder and set up one agent or a team.")
                        step("pencil", "Describe a task", "Choose when the work begins.")
                        step("checkmark.circle", "Review the result", "Check the changes and decide.")
                    }.padding(.top, 12)
                } else {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 295), spacing: 14)], spacing: 14) {
                        ForEach(projects, id: \.id) { project in
                            projectCard(project)
                        }
                    }
                }
                if query.isEmpty && (!projects.isEmpty || !index.notices.isEmpty) {
                    taskGroup(.attention, title: "Needs you", extra: index.notices.count, revision: revision)
                    ForEach(index.notices, id: \.id) { item in
                        ProjectNotice(model: model, item: item, revision: revision)
                    }
                    taskGroup(.running, title: "In progress", revision: revision)
                    taskGroup(.draft, title: "Drafts", extra: draftCount, revision: revision)
                    ForEach(projects, id: \.id) { project in
                        if let count = drafts[project.id], count > 0 {
                            Button {
                                model.openOverview(.tickets, revision: revision, project: project.id)
                                if model.page == .tickets && model.projectID == project.id {
                                    model.requestedDraftList = project.id
                                }
                            } label: {
                                Label("\(project["display_name"].text) · On this Mac (\(count))", systemImage: "square.and.pencil")
                            }.desktopAction(.navigation)
                        }
                    }
                }
            }.padding(28)
        }.background(Color(nsColor: .textBackgroundColor))
    }

    private func step(_ symbol: String, _ title: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Image(systemName: symbol).foregroundColor(.accentColor).font(.title)
            Text(title).font(.headline)
            Text(text).foregroundColor(.secondary)
        }.taskPanel()
    }

    private func projectCard(_ project: J) -> some View {
        let tickets = index.byProject[project.id] ?? []
        let queue = ProjectQueue(tickets)
        let ready = model.state.workflowForProject(project.id).canCreateTasks
        let path = project["repository_path"].text
        return Button { model.filterWorkspace(project.id) } label: {
            VStack(alignment: .leading, spacing: 15) {
                HStack(spacing: 14) {
                    ProjectBadge(project: project).scaleEffect(1.5).padding(5)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(verbatim: project["display_name"].text).font(.title3.bold())
                        Text(verbatim: (path as NSString).abbreviatingWithTildeInPath)
                            .foregroundColor(.secondary).help(path)
                    }.lineLimit(1).truncationMode(.middle)
                    Spacer()
                    Image(systemName: "chevron.right").foregroundColor(.secondary)
                }
                Divider()
                HStack(spacing: 6) {
                    if !ready {
                        Label("Finish setup", systemImage: "slider.horizontal.3").foregroundColor(.orange)
                    }
                    if ready || !tickets.isEmpty { Text(queue.summary) }
                }.font(.callout)
            }.taskPanel().contentShape(Rectangle())
        }.buttonStyle(.plain).help("Open board for " + project["display_name"].text)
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
            Image(systemName: lane.symbol).foregroundColor(lane.color)
            Text(title).font(.title3.bold())
            Text("\(rows.count + extra)").font(.caption.bold()).foregroundColor(.secondary)
        }.padding(.top, 16)
        if rows.isEmpty && extra == 0 {
            Text("Nothing here yet").foregroundColor(.secondary).taskPanel()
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
                    Text(verbatim: ticket.status).font(.callout.weight(.medium))
                        .foregroundColor(ticket.statusColor).lineLimit(2).frame(maxWidth: 190, alignment: .trailing)
                    Image(systemName: "chevron.right").foregroundColor(.secondary)
                }.taskPanel().contentShape(Rectangle())
            }.buttonStyle(.plain).help(ticket.id)
        }
    }
}

extension View {
    func taskPanel() -> some View {
        padding(16).frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 11))
            .overlay(RoundedRectangle(cornerRadius: 11).stroke(Color.secondary.opacity(0.18)))
    }
}

@MainActor
struct ProjectNotice: View {
    @ObservedObject var model: DesktopModel
    let item: J
    let revision: String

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
        VStack(alignment: .leading, spacing: 6) {
            if let run {
                Text(verbatim: run.title).font(.headline)
                Text(verbatim: run.status)
            } else if projectSetup {
                let project = model.state["projects"].items.first { $0["id"] == target["project_id"] }
                Text(verbatim: project?["display_name"].text ?? "").font(.headline)
                if !sessions.isEmpty {
                    Text("Agent checks are running. Review progress in Project setup.")
                } else if setup != nil {
                    Text("Team checks need attention. Continue or cancel them in Project setup.")
                } else {
                    Text("Check the TRIP team in Project setup to use it here.")
                }
            } else {
                Text(verbatim: item["title"].text).font(.headline)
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
                }.desktopAction(.navigation)
            }
            ForEach(item["held_tasks"].items, id: \.heldTaskID) { held in
                let task = model.state["tasks"].items.first { $0.id == held.heldTaskID }
                Button(task?["title"].text ?? held.heldTaskID) {
                    model.openOverview(.inbox, revision: revision, project: target["project_id"].text, task: held.heldTaskID)
                }
            }
            if !item["details"].text.isEmpty || (projectSetup && setup != nil && !item["reason"].text.isEmpty) {
                DisclosureGroup("Details") {
                    if projectSetup && setup != nil { Text(verbatim: item["reason"].text).textSelection(.enabled) }
                    Text(verbatim: item["details"].text).font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(10)
        .background(Color.orange.opacity(0.09), in: RoundedRectangle(cornerRadius: 10))
        .padding(.bottom, 6)
    }
}

private extension J {
    var heldTaskID: String { self["task_id"].text }
}
