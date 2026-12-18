import SwiftUI

@MainActor
private struct UnsavedForm<Value: Equatable>: ViewModifier {
    let model: DesktopModel
    let name: String
    let value: Value
    @State var original: Value
    @State private var id = UUID()

    func body(content: Content) -> some View {
        let dirty = value != original
        content
            .onAppear { model.trackEdits(id, name: name, dirty: dirty) }
            .onChange(of: dirty) { model.trackEdits(id, name: name, dirty: $0) }
            .onDisappear { model.trackEdits(id, name: name, dirty: false) }
    }
}

extension View {
    @MainActor
    func protectEdits(_ model: DesktopModel, name: String, when dirty: Bool) -> some View {
        modifier(UnsavedForm(model: model, name: name, value: dirty, original: false))
    }

    @MainActor
    func protectEdits<Value: Equatable>(_ model: DesktopModel, name: String, value: Value) -> some View {
        modifier(UnsavedForm(model: model, name: name, value: value, original: value))
    }
}

extension DesktopModel {
    func guardedSelection<Value: Equatable>(_ selection: Binding<Value>) -> Binding<Value> {
        Binding(get: { selection.wrappedValue }, set: { value in
            guard value != selection.wrappedValue, self.canDiscardEdits() else { return }
            selection.wrappedValue = value
        })
    }
}

private extension DesktopPage {
    var symbol: String {
        switch self {
        case .inbox: return "tray"
        case .board: return "rectangle.split.3x1"
        case .overview: return "rectangle.3.offgrid"
        case .tickets: return "checklist"
        case .decisions: return "checkmark.circle"
        case .sessions: return "terminal"
        case .conversations: return "bubble.left.and.bubble.right"
        case .projects: return "folder"
        case .providers: return "person.2"
        case .history: return "clock"
        case .automation: return "calendar"
        case .diagnostics: return "stethoscope"
        }
    }

    var label: String { self == .board ? "Project board" : rawValue.capitalized }
}

@MainActor
struct DesktopShell: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void
    @State private var settings = false
    @AppStorage("workspaceAppearance") private var appearance = "system"

    var body: some View {
        HSplitView {
            navigation.frame(minWidth: 182, idealWidth: 216, maxWidth: 232)
            VStack(spacing: 0) {
                if model.page == .overview || model.readOnly {
                    WorkspaceHeader(model: workspace, send: send).disabled(model.busy)
                    Divider()
                }
                if !workspace.notice.isEmpty {
                    Text(verbatim: workspace.notice)
                        .font(.callout).lineLimit(3).help(workspace.notice)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(10)
                    Divider()
                }
                if let status = workspace.status, status.needsUpdate && status.observed == .running {
                    notice("This app and the installed service differ. When work is idle, choose Stop service in the LLMRelay menu, then Update service.")
                }
                if model.readOnly && model.hasDraft {
                    HStack {
                        Text(model.draftDetached
                            ? "This draft belongs to a previous service session. It cannot be submitted here."
                            : "Your draft is read-only until the workspace refreshes.")
                        Spacer()
                        Button("Discard unsaved work…") { model.reviewDiscard() }
                    }.padding(10)
                    Divider()
                }
                if let error = model.problem {
                    notice(error.localizedDescription)
                }
                if !model.message.isEmpty {
                    notice(model.message, dismiss: true)
                }
                if let pending = model.pending {
                    recovery(pending).disabled(model.busy || model.readOnly)
                }
                VStack(spacing: 0) {
                    if ![.overview, .inbox, .board].contains(model.page) && !model.state.isNull {
                        selection
                        Divider()
                    }
                    content.frame(maxWidth: .infinity, maxHeight: .infinity)
                }.background(Color(nsColor: .windowBackgroundColor))
                .disabled(model.busy || model.readOnly || workspace.status?.observed == .draining)
            }
            .frame(minWidth: 750, maxWidth: .infinity, maxHeight: .infinity)
        }
        .disabled(workspace.shutdown != nil)
        .onAppear { applyAppearance() }
        .onChange(of: appearance) { _ in applyAppearance() }
        .sheet(item: Binding(get: { model.confirmation }, set: { if $0 == nil { model.cancelConfirmation() } })) { review in
            confirmation(review)
        }
    }

    private func applyAppearance() {
        switch appearance {
        case "dark": NSApp.appearance = NSAppearance(named: .darkAqua)
        case "light": NSApp.appearance = NSAppearance(named: .aqua)
        default: NSApp.appearance = nil
        }
    }

    private var navigation: some View {
        let index = model.workspaceIndex
        let count = index.tickets.filter { $0.lane == .attention }.count + index.notices.count
        return VStack(spacing: 0) {
            HStack(spacing: 9) {
                Image(systemName: "chevron.forward.2")
                    .font(.system(size: 14, weight: .bold)).foregroundColor(.white)
                    .frame(width: 28, height: 28)
                    .background(LinearGradient(colors: [.blue, .indigo], startPoint: .topLeading,
                                               endPoint: .bottomTrailing), in: RoundedRectangle(cornerRadius: 8))
                    .accessibilityHidden(true)
                Text("LLMRelay").font(.title3.bold())
                Spacer()
                Button { model.newTicket() } label: { Image(systemName: "plus") }
                    .buttonStyle(.plain).help("New ticket").accessibilityLabel("New ticket")
                    .disabled(model.state.isNull || model.ticketHasEdits || !model.promotion.isNull || model.state["projects"].items.isEmpty)
            }.padding(.horizontal, 18).frame(height: 62)
            ScrollView {
                VStack(alignment: .leading, spacing: 3) {
                    destination(.inbox, count: count)
                    destination(.board)
                    destination(.sessions, count: index.runningSessions)
                    destination(.conversations)
                    section("Projects")
                    if !model.state["projects"].items.isEmpty {
                        projectFilter(nil)
                        ForEach(model.state["projects"].items, id: \.id) { project in
                            HStack(spacing: 2) {
                                projectFilter(project)
                                Button {
                                    model.openOverview(.projects, revision: model.state["revision"].text, project: project.id)
                                } label: {
                                    Image(systemName: "gearshape").frame(width: 24, height: 28)
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("Project settings for \(project["display_name"].text)")
                                .help("Project settings · \(project["repository_path"].text)")
                            }
                        }
                    }
                    destination(.projects)
                    section("Workspace")
                    ForEach([DesktopPage.tickets, .decisions, .providers, .history, .automation, .diagnostics, .overview], id: \.self) {
                        destination($0)
                    }
                }.padding(.horizontal, 11).padding(.bottom, 14)
            }
            Divider()
            HStack(spacing: 8) {
                if workspace.starting || workspace.installing || workspace.shutdown != nil || model.busy || (model.refreshing && model.state.isNull) {
                    ProgressView().controlSize(.small)
                } else {
                    Circle().fill(statusColor).frame(width: 8, height: 8)
                }
                Text(verbatim: serviceLabel).font(.callout.weight(.medium)).lineLimit(2)
                Spacer(minLength: 0)
                Button { send(.refresh) } label: { Image(systemName: "arrow.clockwise") }
                    .help("Refresh (⌘R)").accessibilityLabel("Refresh").disabled(workspace.busy || model.busy)
                Button { settings.toggle() } label: { Image(systemName: "slider.horizontal.3") }
                    .help("Workspace settings").accessibilityLabel("Workspace settings")
                    .popover(isPresented: $settings, arrowEdge: .trailing) { preferences }
            }
            .buttonStyle(.plain).padding(.horizontal, 15).frame(height: 50)
        }
        .background(.regularMaterial)
        .background(Color.accentColor.opacity(0.08))
        .disabled(model.busy || model.readOnly)
    }

    private var serviceLabel: String {
        if model.busy { return "Working…" }
        if workspace.shutdown == nil && workspace.status?.observed == .running { return "Service running" }
        return workspace.serviceLabel
    }

    private var statusColor: Color {
        switch workspace.status?.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }

    private var preferences: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Workspace settings").font(.headline)
            Picker("Appearance", selection: $appearance) {
                Text("System").tag("system")
                Text("Light").tag("light")
                Text("Dark").tag("dark")
            }.pickerStyle(.segmented)
            Divider()
            Label(serviceLabel, systemImage: "server.rack")
            Text("Closing the window leaves the service running. Quit LLMRelay to stop it.")
                .font(.callout).foregroundColor(.secondary)
            Text(verbatim: workspace.path).font(.caption).textSelection(.enabled).foregroundColor(.secondary)
            Button("Open dashboard") { settings = false; send(.dashboard) }
                .disabled(workspace.status?.online != true || workspace.busy)
        }.padding(18).frame(width: 340)
    }

    private func section(_ title: String) -> some View {
        Text(title).font(.callout.weight(.semibold)).foregroundColor(.secondary)
            .padding(.leading, 10).padding(.top, 17).padding(.bottom, 4)
    }

    private func destination(_ page: DesktopPage, count: Int = 0) -> some View {
        let selected = model.page == page
        return Button {
            if page == .sessions && !selected {
                showSessions()
            } else if !selected {
                model.navigate(page)
            }
        } label: {
            HStack(spacing: 9) {
                Image(systemName: page.symbol).frame(width: 18)
                Text(page == .projects ? "Manage projects" : page.label)
                Spacer(minLength: 0)
                if count > 0 {
                    Text("\(count)").font(.caption.weight(.semibold)).monospacedDigit()
                        .foregroundColor(selected ? .white : .secondary)
                        .padding(.horizontal, 6).frame(height: 18)
                        .background(selected ? Color.accentColor : Color.secondary.opacity(0.10), in: Capsule())
                }
            }
            .foregroundColor(selected ? .accentColor : .primary)
            .padding(.horizontal, 10).frame(height: 34)
            .background(selected ? Color.accentColor.opacity(0.15) : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
        .disabled(page != .overview && model.state.isNull)
    }

    private func showSessions() {
        let scope = model.visibleProjectID
        let tickets = model.workspaceIndex.tickets.filter { scope.isEmpty || $0.project.id == scope }
        let running = tickets.flatMap(\.sessions).filter { $0["status"] == "running" }
        if let session = running.first(where: { $0["task_id"].text == model.taskID }) ?? running.first,
           let ticket = tickets.first(where: { $0.id == session["task_id"].text }) {
            model.openOverview(.sessions, revision: model.state["revision"].text, project: ticket.project.id,
                               task: ticket.id, session: session.id)
        } else {
            model.openOverview(.sessions, revision: model.state["revision"].text, project: scope)
        }
    }

    private func projectFilter(_ project: J?) -> some View {
        let id = project?.id ?? ""
        let selected = (model.page == .board || model.page == .inbox) && model.workspaceProjectID == id
        return Button { model.filterWorkspace(id) } label: {
            HStack(spacing: 9) {
                if let project { ProjectBadge(project: project) }
                else { Image(systemName: "square.grid.2x2").frame(width: 18) }
                Text(verbatim: project?["display_name"].text ?? "All projects").lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 2)
                if let count = model.workspaceIndex.projectCounts[id] {
                    Text("\(count)").font(.caption.monospacedDigit()).foregroundColor(.secondary)
                }
                if selected { Image(systemName: "checkmark").font(.caption.bold()).foregroundColor(.accentColor) }
            }
            .padding(.horizontal, 10).frame(height: 33).contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var selection: some View {
        HStack(spacing: 12) {
            Text(model.page.label).font(.title2.bold())
            Spacer(minLength: 4)
            Picker("Project", selection: model.guardedSelection($model.projectID)) {
                Text("All projects").tag("")
                ForEach(model.state["projects"].items, id: \.id) { project in
                    Text(verbatim: project["display_name"].text).tag(project.id)
                }
            }.frame(maxWidth: 300)
            Picker("Task", selection: model.projectID.isEmpty ? model.guardedSelection($model.taskID) : $model.taskID) {
                Text("No task selected").tag("")
                ForEach(model.state["tasks"].items.filter {
                    model.projectID.isEmpty || $0["project_id"].text == model.projectID
                }, id: \.id) { task in
                    Text(verbatim: task["title"].text + (task["archived"].flag ? " (archived)" : "")).tag(task.id)
                }
            }.frame(maxWidth: 360)
        }
        .disabled(model.ticketHasEdits)
        .lineLimit(1).padding(.horizontal, 14).padding(.vertical, 10)
    }

    @ViewBuilder private var content: some View {
        // Keep the ticket editor mounted during the provider setup detour.
        switch model.page == .providers && model.ticketHasEdits ? .tickets : model.page {
        case .inbox: Inbox(model: model)
        case .board: ProjectBoard(model: model)
        case .overview: WorkspaceView(model: workspace, desktop: model, send: send)
        case .tickets:
            if model.draftDetached && !model.promotion.isNull {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        Text("Pending conversation import").font(.headline)
                        Text(verbatim: model.promotion["original_request"].text)
                        ForEach(model.promotion["previews"].items, id: \.id) { preview in
                            Text(verbatim: preview["text"].text)
                        }
                    }.textSelection(.enabled).padding()
                }
            } else {
                TicketsView.init(model: model)
            }
        case .decisions: DecisionsView.init(model: model)
        case .sessions: SessionsView.init(model: model)
        case .conversations: ConversationsView.init(model: model)
        case .projects: ProjectsView.init(model: model)
        case .providers: ProvidersView.init(model: model)
        case .history: HistoryView.init(model: model)
        case .automation: AutomationView.init(model: model)
        case .diagnostics: DiagnosticsView.init(model: model)
        }
    }

    private func notice(_ message: String, dismiss: Bool = false) -> some View {
        VStack(spacing: 0) {
            HStack {
                Text(verbatim: message).font(.callout).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if dismiss { Button("Dismiss") { model.showError("") }.controlSize(.small) }
            }.padding(10)
            Divider()
        }
    }

    private func recovery(_ record: SavedMutation) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Unconfirmed request", systemImage: "exclamationmark.triangle").font(.headline)
            DisclosureGroup(record.title) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if !record.projectID.isEmpty { Text(verbatim: "Project " + record.projectID) }
                        if !record.taskID.isEmpty { Text(verbatim: "Task " + record.taskID) }
                        Text(verbatim: "Reviewed revision " + record.revision)
                        Text(verbatim: record.detail)
                    }
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 128)
            }
            if record.identity != model.identity {
                Text("This request belongs to an earlier service session. Inspect the current state before removing the local record.")
            } else if let id = record.reconciliationID {
                Text(verbatim: "Pending process reconciliation · " + id.uuidString).textSelection(.enabled)
            } else if record.recovery == .inspect || record.recovery == .resend {
                Text("Refresh and check the affected item. A missing change does not prove that the service refused the request.")
            }
            HStack {
                if !record.operationID.isEmpty {
                    Text(verbatim: record.operationID).font(.caption.monospaced()).textSelection(.enabled)
                        .lineLimit(1).truncationMode(.middle)
                }
                Spacer()
                Button("Refresh") { send(.refresh) }
                if model.canRecover {
                    Button(record.reconciliationID == nil ? recoveryTitle(record.recovery) : "Check reconciliation status…") {
                        model.reviewRecovery()
                    }
                }
                Button(record.reconciliationID == nil ? "Remove saved request…" : "Remove saved reconciliation…") {
                    model.reviewRemoval()
                }
            }.controlSize(.small)
        }
        .font(.callout).padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.1))
        .disabled(model.state.isNull || !model.storageAvailable)
    }

    private func recoveryTitle(_ recovery: DesktopRecovery) -> String {
        switch recovery {
        case .provider: return "Reconcile provider checks…"
        case .conversation: return "Check request status…"
        case .resend: return "Resend saved request…"
        case .inspect: return "Review"
        }
    }

    private func confirmation(_ review: DesktopConfirmation) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(verbatim: review.title).font(.title2.bold())
            ScrollView {
                Text(verbatim: review.detail).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 330)
            Text(verbatim: "Service data folder · " + workspace.path)
                .font(.caption).foregroundColor(.secondary).textSelection(.enabled)
            HStack {
                Spacer()
                Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.cancelAction)
                Button(review.title) {
                    guard model.confirmation?.id == review.id else { return }
                    let discarding = model.readOnly && model.hasDraft
                    model.confirm()
                    if discarding && !model.hasDraft { send(.refresh) }
                }
            }
        }
        .padding(22).frame(width: 520)
    }
}
