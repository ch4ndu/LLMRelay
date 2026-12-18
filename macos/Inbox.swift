import SwiftUI

@MainActor
struct Inbox: View {
    @ObservedObject var model: DesktopModel
    @State private var search = ""
    @FocusState private var searching: Bool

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
                            if tickets.isEmpty && notices.isEmpty {
                                Text(query.isEmpty ? "No tickets here yet." : "No matches.")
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
            Group {
                if let selected {
                    InboxDetail(model: model, ticket: selected).id(selected.id)
                } else {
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
                Button { model.newTicket() } label: {
                    Image(systemName: "square.and.pencil").font(.title3)
                }
                .buttonStyle(.plain).help("New ticket").accessibilityLabel("New ticket")
                .disabled(model.state["projects"].items.isEmpty)
            }.frame(height: 30)
            HStack(spacing: 7) {
                Image(systemName: "magnifyingglass")
                TextField("Search tickets", text: $search)
                    .textFieldStyle(.plain).focused($searching).foregroundColor(.primary)
                if search.isEmpty {
                    Text("⌘F").font(.caption)
                } else {
                    Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain).accessibilityLabel("Clear search")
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
            if !query.isEmpty {
                Image(systemName: "magnifyingglass").font(.largeTitle)
                Text(hasRows ? "Choose a search result" : "No matches").font(.title2.bold())
                Button("Clear search") { search = "" }
            } else if model.state["projects"].items.isEmpty {
                Image(systemName: "folder.badge.plus").font(.system(size: 40)).foregroundColor(.accentColor)
                Text("Add your first project").font(.title.bold())
                Text("Choose a local Git repository to get started.").foregroundColor(.secondary)
                Button("Add project…") { model.navigate(.projects) }.buttonStyle(.borderedProminent)
                Button("Inspect installed providers") { model.navigate(.providers) }.buttonStyle(.link)
            } else {
                Image(systemName: "tray").font(.largeTitle).foregroundColor(.secondary)
                Text(hasRows ? "Select an item to review" : "Create your first ticket").font(.title2.bold())
                Button("New ticket") { model.newTicket() }.buttonStyle(.borderedProminent)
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

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: item["title"].text).font(.headline)
            Text(verbatim: item["reason"].text).font(.callout).textSelection(.enabled)
            if !item["target"].isNull {
                Button(item["action"]["label"].text) {
                    model.openOverviewAttention(desktopDigest(item.id), revision: revision)
                }
            }
            ForEach(item["held_tasks"].items, id: \.heldTaskID) { held in
                let task = model.state["tasks"].items.first { $0.id == held.heldTaskID }
                Button(task?["title"].text ?? held.heldTaskID) {
                    var target = held
                    target["kind"] = "task"
                    model.navigate(.tickets, target: target)
                }
            }
            if !item["details"].text.isEmpty {
                DisclosureGroup("Technical details") {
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
