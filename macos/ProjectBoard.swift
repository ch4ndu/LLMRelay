import SwiftUI

@MainActor
struct ProjectBoard: View {
    @ObservedObject var model: DesktopModel
    @State private var search = ""
    @State private var workflow = ""
    @State private var highPriority = false
    @FocusState private var searching: Bool

    private var filtered: Bool { !workflow.isEmpty || highPriority }

    private func matches(_ ticket: WorkspaceTicket, query: String) -> Bool {
        if highPriority && ticket.task["priority"].number != 1 { return false }
        let family = ticket.task["workflow"]["family"].text
        if !workflow.isEmpty && workflow != (family.isEmpty ? "trip" : family) { return false }
        return ticket.matches(query)
    }

    private var boardProject: J {
        let projects = model.state["projects"].items
        if model.workspaceProjectID.isEmpty && projects.count == 1 { return projects[0] }
        return projects.first { $0.id == model.workspaceProjectID } ?? .null
    }

    var body: some View {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let tickets = model.workspaceTickets.filter { matches($0, query: query) }
        let projects = model.state["projects"].items
        let revision = model.state["revision"].text
        VStack(spacing: 0) {
            header
            Divider()
            if model.state.isNull || model.readOnly {
                VStack(spacing: 12) {
                    Text("Connect to the service to load the board.").font(.headline)
                    Button("Refresh") { model.refresh() }.desktopAction(.primary)
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if projects.isEmpty {
                VStack(spacing: 12) {
                    Image(systemName: "folder.badge.plus").font(.largeTitle).foregroundColor(.secondary)
                    Text("Add a project to start your board.").font(.headline)
                    Button("Add project…") { model.addProject() }.desktopAction(.primary)
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                controls(projects, count: tickets.count)
                GeometryReader { proxy in
                    let count = CGFloat(TicketLane.allCases.count)
                    let width = max(180, (proxy.size.width - (count - 1) * 10) / count)
                    ScrollView(.horizontal) {
                        HStack(alignment: .top, spacing: 10) {
                            ForEach(TicketLane.allCases, id: \.self) { lane in
                                column(lane, tickets: tickets.filter { $0.lane == lane }, revision: revision)
                                    .frame(width: width, height: proxy.size.height)
                            }
                        }
                    }
                }
                .padding(.horizontal, 14)
                Divider()
                HStack {
                    if filtered || !query.isEmpty {
                        Text(tickets.isEmpty ? "No tickets match these filters." : "Showing filtered tickets.")
                        Button("Clear filters") {
                            search = ""
                            workflow = ""
                            highPriority = false
                        }.controlSize(.small)
                    } else if tickets.isEmpty {
                        Text(boardProject["queue_paused"].flag
                             ? "Choose New ticket to save a draft. Automatic start is off. Change it in Manage tickets."
                             : "Choose New ticket to save a draft.")
                    } else {
                        Text("Select a ticket to see what to do next.")
                    }
                    Spacer()
                    Text("Local time")
                }
                .font(.callout).foregroundColor(.secondary)
                .padding(.horizontal, 20).frame(minHeight: 40)
            }
        }
        .background(Color(nsColor: .windowBackgroundColor))
        .onChange(of: model.workspaceSearchRequested) { requested in
            if requested {
                searching = true
                model.workspaceSearchRequested = false
            }
        }
    }

    private var header: some View {
        let project = boardProject
        let revision = model.state["revision"].text
        let drafts = model.forms(.ticket).count
        return HStack(spacing: 14) {
            Text("Project board").font(.title2.bold())
            Spacer()
            if !project.isNull && project.id == model.projectID && drafts > 0 {
                Text(drafts == 1 ? "1 local draft in Manage tickets" : "\(drafts) local drafts in Manage tickets")
                    .foregroundColor(.secondary)
            }
            Button("Manage tickets") {
                model.openOverview(.tickets, revision: revision, project: project.id)
            }.help("Resume local drafts, edit tickets, view the archive and control automatic starts.")
                .disabled(model.readOnly || model.state["projects"].items.isEmpty)
        }
        .padding(.horizontal, 20).frame(height: 54)
        .background(Color(nsColor: .controlBackgroundColor))
    }

    private func controls(_ projects: [J], count: Int) -> some View {
        let project = projects.first { $0.id == model.workspaceProjectID }
        return HStack(spacing: 12) {
            Menu {
                Picker("Project", selection: Binding(get: { model.workspaceProjectID },
                                                     set: { model.filterWorkspace($0) })) {
                    Text("All projects").tag("")
                    ForEach(projects, id: \.id) { row in
                        Text(verbatim: row["display_name"].text).tag(row.id)
                    }
                }.pickerStyle(.inline)
            } label: {
                Text(verbatim: project?["display_name"].text ?? "All projects")
                    .font(.title.bold()).lineLimit(1).truncationMode(.middle)
            }
            .menuStyle(.borderlessButton)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: 300, alignment: .leading)
            Text(count == 1 ? "1 ticket" : "\(count) tickets")
                .foregroundColor(.secondary).fixedSize()
            Spacer(minLength: 4)
            HStack(spacing: 7) {
                Image(systemName: "magnifyingglass").foregroundColor(.secondary)
                TextField("Search tickets", text: $search)
                    .textFieldStyle(.plain).focused($searching)
                if search.isEmpty {
                    Text("⌘F").font(.caption).foregroundColor(.secondary)
                } else {
                    Button { search = "" } label: {
                        Image(systemName: "xmark.circle.fill")
                    }.buttonStyle(.plain).desktopIcon("Clear search")
                }
            }
            .padding(.horizontal, 9).frame(minWidth: 155, maxWidth: 235, minHeight: 29)
            .background(RoundedRectangle(cornerRadius: 7).fill(Color(nsColor: .textBackgroundColor)))
            .overlay(RoundedRectangle(cornerRadius: 7).stroke(searching ? Color.accentColor : Color.secondary.opacity(0.22)))
            Menu {
                Picker("Workflow", selection: $workflow) {
                    Text("All workflows").tag("")
                    Text("TRIP").tag("trip")
                    Text("Single agent").tag("single_agent")
                }.pickerStyle(.inline)
                Divider()
                Toggle("High priority only", isOn: $highPriority)
            } label: {
                Image(systemName: filtered ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle")
                    .font(.title3).foregroundColor(filtered ? .accentColor : .secondary)
            }
            .menuStyle(.borderlessButton).fixedSize()
            .desktopIcon("Filter tickets")
        }
        .padding(.horizontal, 20).padding(.vertical, 18)
    }

    private func column(_ lane: TicketLane, tickets: [WorkspaceTicket], revision: String) -> some View {
        let selected = tickets.first { $0.id == model.taskID }?.id
        return VStack(spacing: 0) {
            Rectangle().fill(lane.color).frame(height: 3)
            HStack(spacing: 6) {
                Image(systemName: lane.symbol).foregroundColor(lane.color)
                Text(lane.title).fontWeight(.medium)
                Text("\(tickets.count)").font(.caption.bold())
                    .padding(.horizontal, 5).padding(.vertical, 2)
                    .background(Color.secondary.opacity(0.1), in: RoundedRectangle(cornerRadius: 5))
                Spacer(minLength: 0)
            }
            .padding(.vertical, 12)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 12) {
                        if tickets.isEmpty {
                            Text("No tickets here").font(.callout).foregroundColor(.secondary)
                                .padding(.vertical, 12)
                        }
                        ForEach(tickets, id: \.id) { ticket in
                            card(ticket, selected: selected == ticket.id, revision: revision).id(ticket.id)
                        }
                    }.padding(.horizontal, 3).padding(.top, 3).padding(.bottom, 16)
                }
                .onAppear { if let selected { proxy.scrollTo(selected) } }
                .onChange(of: selected) { id in if let id { proxy.scrollTo(id) } }
            }
        }.frame(minWidth: 0, maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }

    private func card(_ ticket: WorkspaceTicket, selected: Bool, revision: String) -> some View {
        let projectID = ticket.task["project_id"].text
        let queued = ticket.task["lifecycle"] == "ready"
        let draft = ticket.task["lifecycle"] == "backlog"
        let state = TicketQueueState(task: ticket.task, project: ticket.project, decisions: model.state["decisions"].items)
        let attention = model.state["attention"].items.first {
            let target = $0["target"]
            return target["task_id"].text == ticket.id && target["project_id"].text == projectID &&
                ["attempt", "recovery_record", "session", "permission_request", "role_settings"].contains(target["kind"].text)
        }
        return VStack(alignment: .leading, spacing: 5) {
            Button {
                model.openOverview(.tickets, revision: revision, project: projectID, task: ticket.id)
            } label: {
                BoardCard(ticket: ticket, selected: selected,
                          progress: draft || queued ? state.label : ticket.status)
            }
            .buttonStyle(.plain)
            .accessibilityHint("Open ticket details")
            .contextMenu {
                Button("Copy ticket ID") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(ticket.id, forType: .string)
                }
            }
            if let item = attention {
                Button(item["action"]["label"].text) {
                    model.openAttention(item["target"], id: item.id)
                }.desktopAction(.navigation)
            } else if (draft || queued) && state.progress.remedy == .project {
                Button("Open project setup") {
                    model.openOverview(.projects, revision: revision, project: projectID, task: ticket.id)
                }.desktopAction(.navigation)
            }
        }
    }
}

private struct BoardCard: View {
    let ticket: WorkspaceTicket
    let selected: Bool
    let progress: String
    @State private var hovered = false

    @ViewBuilder private var roleActivity: some View {
        let running = Set(ticket.sessions.filter { $0["status"] == "running" }.map { $0["role"].text })
        let roles = RunRole.tripOrder.filter { running.contains($0) }
        if !roles.isEmpty {
            let summary = "Running sessions · " + roles.map { desktopWords($0).capitalized }.joined(separator: ", ")
            HStack(spacing: 3) {
                ForEach(RunRole.tripOrder, id: \.self) { role in
                    Capsule().fill(running.contains(role) ? RunRole.color(role) : Color.secondary.opacity(0.14))
                        .frame(height: 4)
                }
            }
            .accessibilityElement(children: .ignore).accessibilityLabel(summary)
            .help(summary)
        }
    }

    var body: some View {
        let tint = ticket.statusColor
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                ProjectBadge(project: ticket.project)
                Text(verbatim: ticket.project["display_name"].text).lineLimit(1).truncationMode(.middle)
            }
            .font(.callout).foregroundColor(.secondary)
            Text(verbatim: ticket.id).font(.caption.monospaced()).foregroundColor(.secondary)
                .lineLimit(1).truncationMode(.middle)
            Text(verbatim: ticket.task["title"].text)
                .font(.system(size: 15, weight: .semibold)).lineLimit(3).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 5) {
                Image(systemName: ticket.statusSymbol)
                Text(verbatim: progress).fixedSize(horizontal: false, vertical: true)
            }
            .font(.callout.weight(.medium)).foregroundColor(tint)
            .padding(ticket.lane == .attention ? 5 : 0)
            .background(tint.opacity(ticket.lane == .attention ? 0.1 : 0), in: RoundedRectangle(cornerRadius: 6))
            if ticket.lane == .running && ticket.task["workflow"]["family"] != "single_agent" { roleActivity }
            Divider()
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(verbatim: [ticket.provider, ticket.workflow].filter { !$0.isEmpty }.joined(separator: " · "))
                Spacer(minLength: 1)
                Text(verbatim: ticket.timestamp).lineLimit(1).layoutPriority(1)
            }.font(.caption).foregroundColor(.secondary)
        }
        .padding(13).frame(maxWidth: .infinity, alignment: .leading)
        .background(shape.fill(Color(nsColor: .controlBackgroundColor)))
        .overlay(shape.stroke(selected || hovered ? Color.accentColor : Color.secondary.opacity(0.22),
                              lineWidth: selected ? 2 : 1))
        .shadow(color: .black.opacity(hovered ? 0.09 : 0.04), radius: 2, y: 1)
        .contentShape(shape)
        .onHover { hovered = $0 }
        .help(ticket.task["title"].text + "\n" + progress + "\n" + ticket.id)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
