import SwiftUI

@MainActor
struct Inbox: View {
    @ObservedObject var model: DesktopModel
    @State private var search = ""
    @FocusState private var searching: Bool

    private var draftProjects: [J] {
        let counts = model.ticketDraftCounts
        return model.state["projects"].items.filter {
            counts[$0.id] != nil && (model.workspaceProjectID.isEmpty || model.workspaceProjectID == $0.id)
        }
    }

    var body: some View {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let revision = model.state["revision"].text
        let tickets = model.workspaceTickets.filter { $0.matches(query) }
        let notices = model.workspaceIndex.notices.filter { item in
            let project = item["target"]["project_id"].text
            return (project.isEmpty || model.workspaceProjectID.isEmpty || project == model.workspaceProjectID)
                && (query.isEmpty || [item["title"].text, item["reason"].text, item["task_title"].text]
                    .contains { $0.localizedCaseInsensitiveContains(query) })
        }
        let selected = model.workspaceTickets.first { $0.id == model.taskID }
        let showSelection = tickets.contains { $0.id == model.taskID }
        HSplitView {
            VStack(spacing: 0) {
                header
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            if !notices.isEmpty {
                                groupTitle("Workspace notices", notices.count)
                                ForEach(notices, id: \.id) { item in
                                    InboxNotice(model: model, item: item, revision: revision)
                                }
                            }
                            ForEach([TicketLane.attention, .running, .queued, .draft, .done], id: \.self) { lane in
                                let rows = tickets.filter { $0.lane == lane }
                                if !rows.isEmpty {
                                    groupTitle(lane == .running ? "Running" : lane.title, rows.count)
                                    ForEach(rows) { row in
                                        Button {
                                            model.openOverview(.inbox, revision: revision, project: row.project.id, task: row.id)
                                        } label: {
                                            InboxRow(row: row, selected: selected?.id == row.id)
                                        }
                                        .buttonStyle(.plain)
                                        .accessibilityAddTraits(selected?.id == row.id ? .isSelected : [])
                                    }
                                }
                            }
                            if query.isEmpty && !draftProjects.isEmpty {
                                let counts = model.ticketDraftCounts
                                groupTitle("Private · On this Mac", draftProjects.reduce(0) { $0 + (counts[$1.id] ?? 0) })
                                ForEach(draftProjects, id: \.id) { project in
                                    Button {
                                        model.openOverview(.tickets, revision: revision, project: project.id)
                                    } label: {
                                        Label("View drafts in \(project["display_name"].text)", systemImage: "square.and.pencil")
                                    }
                                    .buttonStyle(.link)
                                    .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 10)
                                }
                            } else if tickets.isEmpty && notices.isEmpty {
                                Text(query.isEmpty ? "No tickets or notices here." : "No matches. Clear search to see all items.")
                                    .foregroundColor(.secondary).padding(.vertical, 22)
                            }
                        }.padding(.horizontal, 10).padding(.bottom, 16)
                    }
                    .onAppear { if let selected { proxy.scrollTo(selected.id, anchor: .center) } }
                    .onChange(of: model.workspaceProjectID) { _ in search = "" }
                }
            }
            .frame(minWidth: 230, idealWidth: 296, maxWidth: 322, maxHeight: .infinity)
            .background(Color(nsColor: .windowBackgroundColor))
            ZStack {
                if let selected {
                    InboxDetail(model: model, ticket: selected).id(selected.id)
                        .opacity(showSelection ? 1 : 0)
                        .disabled(!showSelection).accessibilityHidden(!showSelection)
                }
                if !showSelection {
                    placeholder(query: query, hasRows: !tickets.isEmpty || !notices.isEmpty)
                }
            }
            .frame(minWidth: 506, maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(nsColor: .controlBackgroundColor))
        }
        .onChange(of: model.workspaceSearchRequested) { requested in
            if requested { searching = true; model.workspaceSearchRequested = false }
        }
    }

    private var header: some View {
        VStack(spacing: 10) {
            HStack {
                Text("Inbox").font(.title2.bold())
                Spacer()
            }.frame(height: 30)
            HStack(spacing: 7) {
                Image(systemName: "magnifyingglass")
                TextField("Search tickets", text: $search)
                    .textFieldStyle(.plain).focused($searching).foregroundColor(.primary)
                if search.isEmpty {
                    Text("⌘F").font(.caption)
                } else {
                    Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain).desktopIcon("Clear search")
                }
            }
            .foregroundColor(.secondary).padding(8)
            .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(searching ? Color.accentColor : Color.secondary.opacity(0.16)))
            if !model.workspaceProjectID.isEmpty {
                Button { model.filterWorkspace("") } label: {
                    Label("All projects", systemImage: "chevron.backward")
                }.buttonStyle(.link).frame(maxWidth: .infinity, alignment: .leading)
            }
        }.padding(.horizontal, 16).padding(.top, 12).padding(.bottom, 6)
    }

    private func groupTitle(_ label: String, _ count: Int) -> some View {
        HStack {
            Text(label)
            Spacer()
            Text("\(count)").monospacedDigit()
        }
        .font(.callout.weight(.semibold)).foregroundColor(.secondary)
        .padding(.horizontal, 10).padding(.top, 15).padding(.bottom, 7)
    }

    private func placeholder(query: String, hasRows: Bool) -> some View {
        VStack(spacing: 14) {
            if model.state.isNull || model.readOnly {
                Text("Inbox is offline").font(.title2.bold())
                Text("Check the service in Overview, then refresh to see current tickets.")
            } else if !query.isEmpty {
                Image(systemName: "magnifyingglass").font(.largeTitle)
                Text(hasRows ? "Choose a search result" : "No matches").font(.title2.bold())
                Button("Clear search") { search = "" }
            } else if model.state["projects"].items.isEmpty {
                Image(systemName: "folder.badge.plus").font(.system(size: 40)).foregroundColor(.accentColor)
                Text("Add your first project").font(.title.bold())
                Text("Choose a local Git repository to get started.").foregroundColor(.secondary)
                Button("Add project…") { model.addProject() }.desktopAction(.primary)
                Button("Review providers") { model.openProviders(.overview) }.desktopAction(.navigation)
            } else if !hasRows && !draftProjects.isEmpty {
                Image(systemName: "square.and.pencil").font(.largeTitle).foregroundColor(.secondary)
                Text("You have drafts on this Mac").font(.title2.bold())
                Text("Resume a draft and save it to the project to see it in Inbox.")
                if draftProjects.count == 1, let project = draftProjects.first {
                    Button("View local drafts") {
                        model.openOverview(.tickets, revision: model.state["revision"].text, project: project.id)
                    }.desktopAction(.primary)
                } else {
                    Text("Choose a project under Private on the left.")
                }
            } else {
                Image(systemName: "tray").font(.largeTitle).foregroundColor(.secondary)
                Text(hasRows ? "Select an item to review" : "No tickets here yet").font(.title2.bold())
                if !hasRows {
                    Text("Choose New ticket in the sidebar to describe the work.").foregroundColor(.secondary)
                }
            }
        }.padding(20)
    }
}

private struct InboxRow: View {
    let row: WorkspaceTicket
    let selected: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 6) {
                ProjectBadge(project: row.project)
                Text(verbatim: row.project["display_name"].text).lineLimit(1)
                Spacer(minLength: 4)
                Text(verbatim: row.timestamp).font(.caption.monospacedDigit()).fixedSize()
            }.foregroundColor(.secondary).font(.callout)
            Text(verbatim: row.task["title"].text)
                .font(.system(size: 14, weight: .semibold)).lineLimit(2).multilineTextAlignment(.leading)
            HStack(spacing: 5) {
                Image(systemName: row.statusSymbol)
                Text(verbatim: row.status).lineLimit(2)
            }
            .font(.callout.weight(.medium)).foregroundColor(row.statusColor)
        }
        .padding(11).frame(maxWidth: .infinity, alignment: .leading)
        .background(selected ? Color.accentColor.opacity(0.1) : .clear, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(selected ? Color.accentColor.opacity(0.32) : .clear))
        .overlay(alignment: .bottom) { if !selected { Divider().padding(.horizontal, 10) } }
        .contentShape(Rectangle())
    }
}

@MainActor
private struct InboxNotice: View {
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
        let preparing = setup?["state"] == "discovery" && sessions.isEmpty
        let paused = preparing && setup?["can_cancel_preparation"] == true && setup?["discovery_attempt_id"].text.isEmpty == false
        let action = preparing ? (paused ? "Review and start…" : "Review setup") : item["action"]["label"].text
        VStack(alignment: .leading, spacing: 6) {
            if preparing {
                let project = model.state["projects"].items.first { $0["id"] == target["project_id"] }
                Text(verbatim: project?["display_name"].text ?? "").font(.headline)
                Text(paused ? "Setup is paused. The manager hasn’t started." : "Review setup before continuing.")
                if paused {
                    Text("Starting lets the manager read this project and use account quota. You can also cancel preparation.")
                        .font(.callout)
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
            if !target.isNull {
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
                    var target = held
                    target["kind"] = "task"
                    model.navigate(.tickets, target: target)
                }
            }
            if !item["details"].text.isEmpty || (preparing && !paused) {
                DisclosureGroup("Details") {
                    if preparing && !paused { Text(verbatim: item["reason"].text).textSelection(.enabled) }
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
