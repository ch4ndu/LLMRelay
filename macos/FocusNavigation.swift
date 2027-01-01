import SwiftUI

private enum FocusTab: String, CaseIterable {
    case queue = "Queue", tasks = "Tasks", sessions = "Sessions", chat = "Chat", memory = "Memory"

    var symbol: String {
        switch self {
        case .queue: return "tray"
        case .tasks: return DesktopPage.tickets.symbol
        case .sessions: return DesktopPage.sessions.symbol
        case .chat: return DesktopPage.chat.symbol
        case .memory: return DesktopPage.ledger.symbol
        }
    }

    var railLabel: String { self == .sessions ? "Sessions and Watch" : rawValue }
}

enum TaskListSection: String {
    case board = "Board", ideas = "Ideas", upNext = "Up next"
}

@MainActor
struct QueueFindRequest {
    let id = UUID()
    let identity: DesktopIdentity
    let route: DesktopBinding
    let scope: String
    let window: ObjectIdentifier
    let targetReview: Binding<DesktopBinding?>
    weak var workspace: WorkspaceModel?

    static func editingOrPending(_ model: DesktopModel) -> Bool {
        model.pending != nil || model.hasOpenWork || model.composingTask || model.addProjectRequest != nil
    }

    static func allowed(_ model: DesktopModel, workspace: WorkspaceModel, window: NSWindow) -> Bool {
        window === NSApp.keyWindow && window.isVisible && window.attachedSheet == nil && window.sheetParent == nil &&
            NSApp.modalWindow == nil && workspace.observed == .running && !workspace.busy && workspace.shutdown == nil &&
            workspace.folderReview == nil && workspace.pendingDeletionReview == nil && !model.state.isNull &&
            !model.busy && !model.readOnly && !editingOrPending(model) && model.confirmation == nil &&
            model.terminalOwner.isEmpty && ChangesWindow.editing == nil
    }

    func current(_ model: DesktopModel, in active: NSWindow) -> Bool {
        guard let workspace, window == ObjectIdentifier(active), model.identity == identity, targetReview.wrappedValue != route,
              model.preparationRoute == route, model.workspaceProjectID == scope, model.queueFind?.id == id else { return false }
        return Self.allowed(model, workspace: workspace, window: active)
    }
}

@MainActor
private struct FocusRoutes {
    let model: DesktopModel
    let workspace: WorkspaceModel
    let offline: Bool

    var current: FocusTab? {
        guard !offline else { return nil }
        switch model.page {
        case .inbox where model.queueFocus != nil: return .queue
        case .sessions: return .sessions
        case .chat: return .chat
        case .ledger: return .memory
        case .providers, .overview, .presets, .diagnostics: return nil
        default: return .tasks
        }
    }

    var blocked: Bool {
        workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil ||
            model.busy || model.editingIdeaID != nil || model.confirmation != nil || !model.terminalOwner.isEmpty || ChangesWindow.editing != nil
    }

    func open(_ tab: FocusTab) {
        guard !blocked, !offline else { return }
        let project = model.visibleProjectID
        switch tab {
        case .queue:
            if model.queueFocus == nil { model.openQueue(project: project) }
        case .tasks: model.filterWorkspace(project)
        case .sessions: openSessions(project)
        case .chat:
            if model.page != .chat { model.showChats(project: project) }
        case .memory: model.openOverview(.ledger, revision: model.state["revision"].text, project: project)
        }
    }

    func openSessions(_ project: String, needsInput: Bool = false) {
        let revision = model.state["revision"].text
        if model.page == .sessions, model.projectID == project, model.taskID.isEmpty, model.sessionID.isEmpty,
           model.target.isNull, !model.canDiscardEdits() { return }
        model.openOverview(.sessions, revision: revision, project: project)
        guard model.page == .sessions, model.projectID == project, model.taskID.isEmpty, model.sessionID.isEmpty,
              model.target.isNull, model.state["revision"].text == revision, !blocked else { return }
        model.sessionTab = needsInput ? 2 : 1
    }
}

@MainActor
struct FocusDestinations: View {
    enum Layout { case tabs, rail }

    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let offline: Bool
    let layout: Layout

    static func railWidth(_ studio: StudioStyle) -> CGFloat { min(260, 188 * studio.textScale) }

    private var routes: FocusRoutes { FocusRoutes(model: model, workspace: workspace, offline: offline) }
    private var available: [FocusTab] { FocusTab.allCases.filter { $0 != .chat || model.state["chat"].showsChat } }

    var body: some View {
        Group {
            switch layout {
            case .tabs: tabs
            case .rail: rail
            }
        }.disabled(offline || routes.blocked)
    }

    private var tabs: some View {
        HStack(spacing: 2) {
            ForEach(available, id: \.self) { tab in
                let selected = tab == routes.current
                destination(tab) {
                    Text(tab.rawValue).font(studio.body.weight(selected ? .semibold : .regular))
                        .foregroundColor(selected && studio.reading != nil ? studio.colors.accent : studio.colors.text)
                        .frame(minWidth: 64, minHeight: studio.row).padding(.horizontal, studio.rowGap)
                        .background(selected ? studio.colors.paper : Color.clear, in: RoundedRectangle(cornerRadius: studio.radius))
                }
            }
        }
        .padding(3).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    private var rail: some View {
        let project = model.state.row("projects", model.visibleProjectID)
        let scope = project.isNull ? "All projects" : project["display_name"].text
        return ScrollView {
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: scope).font(studio.heading(.headline)).foregroundColor(studio.colors.text)
                    .lineLimit(2).truncationMode(.middle).help(scope)
                    .padding(.horizontal, studio.gap).padding(.top, studio.inset)
                section("Work", [.queue, .tasks, .sessions])
                section("Context", [.chat, .memory])
            }
            .padding(.horizontal, studio.gap).padding(.bottom, studio.inset)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(studio.colors.paper)
    }

    @ViewBuilder private func section(_ title: String, _ tabs: [FocusTab]) -> some View {
        Text(title).font(studio.secondary).foregroundColor(studio.muted).accessibilityAddTraits(.isHeader)
            .padding(.horizontal, studio.gap).padding(.top, studio.inset).padding(.bottom, studio.rowGap)
        ForEach(tabs.filter(available.contains), id: \.self) { tab in
            let selected = tab == routes.current
            destination(tab) {
                HStack(spacing: studio.gap) {
                    Image(systemName: tab.symbol).frame(width: 18).accessibilityHidden(true)
                    Text(tab.railLabel).fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }
                .font(studio.body.weight(selected ? .semibold : .regular)).multilineTextAlignment(.leading)
                .foregroundColor(selected ? studio.colors.accent : studio.muted)
                .padding(.horizontal, studio.gap).frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading)
                .background(selected ? studio.colors.soft : Color.clear, in: RoundedRectangle(cornerRadius: studio.radius))
            }
        }
    }

    private func destination<Content: View>(_ tab: FocusTab, @ViewBuilder label: () -> Content) -> some View {
        let origin = model.binding
        let project = model.visibleProjectID
        return Button {
            guard model.binding == origin, project == model.visibleProjectID else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            routes.open(tab)
        } label: {
            label().contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(tab == routes.current ? .isSelected : [])
            .accessibilityHint(Text(tab == .sessions ? "Watch live agents or open Needs you to answer requests." : ""))
    }
}

@MainActor
struct FocusNavigation: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let offline: Bool
    @Binding var targetReview: DesktopBinding?
    let showSettings: () -> Void
    let refresh: () -> Void
    @Binding var sidebar: Bool
    let showsTabs: Bool
    // Nil when the window has no room for the rail.
    let railHidden: Binding<Bool>?
    @State private var width: CGFloat = 0

    private var routes: FocusRoutes { FocusRoutes(model: model, workspace: workspace, offline: offline) }
    private var navigationBlocked: Bool { routes.blocked }

    private var newTaskBlock: String? {
        if offline { return "Connect to the service first." }
        if workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil {
            return "Finish the current action first."
        }
        return model.quickAddBlock
    }

    var body: some View {
        let twoRows = showsTabs && width < 530 + 34 * studio.bodySize
        VStack(spacing: studio.rowGap) {
            HStack(spacing: studio.gap) {
                workspaceActions
                if showsTabs && !twoRows { tabs }
                projectActions
            }
            if twoRows { tabs }
        }
        .padding(.horizontal, studio.inset).frame(minHeight: studio.metrics.navigationHeight)
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
        .background(GeometryReader { bounds in
            Color.clear.onAppear { width = bounds.size.width }
                .onChange(of: bounds.size.width) { width = $0 }
        })
    }

    private var tabs: some View {
        FocusDestinations(model: model, workspace: workspace, offline: offline, layout: .tabs)
    }

    private var workspaceActions: some View {
        HStack(spacing: studio.gap) {
            if let railHidden {
                Button { railHidden.wrappedValue.toggle() } label: {
                    Image(systemName: "sidebar.left").frame(minWidth: studio.row, minHeight: studio.row).contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .desktopIcon(railHidden.wrappedValue ? "Show navigation rail" : "Show navigation as tabs")
                    .disabled(navigationBlocked)
            }
            HStack(spacing: studio.rowGap) {
                StudioArtwork(artwork: .scope, size: min(24, studio.row))
                Text("Argus Prime").font(.title3.bold()).lineLimit(1)
            }
            if model.returnPage != nil && !offline {
                Button {
                    guard !navigationBlocked, !offline, let window = NSApp.keyWindow,
                          QueueFindRequest.allowed(model, workspace: workspace, window: window) else { return }
                    model.goBack()
                } label: {
                    Image(systemName: "chevron.left").frame(minWidth: studio.row, minHeight: studio.row).contentShape(Rectangle())
                }.buttonStyle(.plain).desktopIcon(model.backLabel).keyboardShortcut("[")
                    .disabled(navigationBlocked || QueueFindRequest.editingOrPending(model))
            }
            DesktopHelp("Keyboard shortcuts", "Press ⌘N for a new task, ⌘F to find, ⌘R to refresh and ⌘[ to go back. ⌘, opens Settings. ⌘W closes the window. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
            actions
            if model.busy || model.showingRefresh {
                ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private var projectActions: some View {
        HStack(spacing: studio.gap) {
            projects
            Button(action: showSettings) {
                Image(systemName: "gearshape").font(.title2)
                    .frame(minWidth: studio.row, minHeight: studio.row).contentShape(Rectangle())
            }.buttonStyle(.plain).desktopIcon("Settings", help: "Settings (⌘,)").keyboardShortcut(",")
                .disabled(navigationBlocked)
            Button {
                guard newTaskBlock == nil else { return }
                model.quickAdd()
            } label: {
                Image(systemName: "plus").font(.title3.bold())
                    .frame(minWidth: studio.row, minHeight: studio.row)
                    .foregroundColor(newTaskBlock == nil ? studio.colors.ink : studio.muted)
                    .background(newTaskBlock == nil ? studio.colors.accent : studio.colors.soft, in: Circle())
            }
            .buttonStyle(.plain).keyboardShortcut("n")
            .desktopIcon("Quick add", help: newTaskBlock ?? "Add an idea or task (⌘N)")
            .accessibilityHint(Text(newTaskBlock ?? "Save an idea or choose a project and review a task"))
            .disabled(newTaskBlock != nil)
        }.frame(maxWidth: .infinity, alignment: .trailing)
    }

    private var actions: some View {
        Menu {
            Button("Refresh", action: refresh).disabled(workspace.busy)
            Button("Service and recovery") { model.openSettings(.service) }
                .disabled(offline || !model.terminalOwner.isEmpty)
            Divider()
            Button(sidebar ? "Hide previous navigation" : "Show previous navigation temporarily") {
                guard !model.hasOpenWork, model.terminalOwner.isEmpty, model.confirmation == nil else { return }
                sidebar.toggle()
            }.disabled(model.hasOpenWork || !model.terminalOwner.isEmpty || model.confirmation != nil)
        } label: {
            Image(systemName: "ellipsis.circle").font(.title3)
        }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Workspace actions")
            .disabled(navigationBlocked)
    }

    private var findBlocked: Bool {
        offline || navigationBlocked || targetReview == model.preparationRoute || QueueFindRequest.editingOrPending(model)
    }

    private var projects: some View {
        let origin = model.preparationRoute
        let scope = model.visibleProjectID
        let selected = model.state.row("projects", model.visibleProjectID)
        let name = selected.isNull ? "All projects" : selected["display_name"].text
        return Menu {
            Button("All projects") { changeScope("") }
            Divider()
            ForEach(model.state["projects"].items, id: \.id) { project in
                let title = project["display_name"].text + (project["archived"].flag ? " (archived)" : "")
                Button(title) { changeScope(project.id) }
            }
            Divider()
            Button("Find in Queue…") { findInQueue(origin, scope: scope) }
                .disabled(findBlocked)
            Button("Manage projects") { model.filterWorkspace("") }
            Button("Add project…") { model.addProject() }.disabled(model.addProjectRequest != nil)
            if !selected.isNull {
                Button("Project folder and relink…") {
                    model.openOverview(.projects, revision: model.state["revision"].text, project: selected.id)
                    if model.page == .projects && model.projectID == selected.id { model.projectSetupPanel = "Repository" }
                }
            }
        } label: {
            Text(verbatim: name).lineLimit(1).truncationMode(.middle)
        }
        .frame(minWidth: 120, maxWidth: 188)
        .accessibilityLabel("Project").accessibilityValue(Text(verbatim: name)).help(name)
        .background {
            // Keep the window's Find command available when the Queue sidebar is hidden.
            if routes.current == .queue {
                DesktopFindField(priority: -1) { findInQueue(origin, scope: scope) }
                    .disabled(findBlocked)
            }
        }
        .disabled(offline || navigationBlocked)
        .onChange(of: findBlocked) { blocked in
            if blocked, model.queueFind != nil { model.queueFind = nil }
        }
    }

    private func findInQueue(_ origin: DesktopBinding, scope: String) {
        guard !findBlocked, origin == model.preparationRoute, scope == model.visibleProjectID,
              let identity = model.identity, let window = NSApp.keyWindow,
              QueueFindRequest.allowed(model, workspace: workspace, window: window) else { return }
        if model.queueFocus == nil { model.openQueue(project: scope) }
        guard !findBlocked, model.page == .inbox, model.queueFocus != nil, model.workspaceProjectID == scope, model.identity == identity,
              QueueFindRequest.allowed(model, workspace: workspace, window: window) else { return }
        model.selectInitialRequest = false
        model.queueFind = QueueFindRequest(identity: identity, route: model.preparationRoute, scope: scope,
                                           window: ObjectIdentifier(window), targetReview: $targetReview, workspace: workspace)
    }

    private func changeScope(_ project: String) {
        guard !navigationBlocked, !offline else { return }
        let revision = model.state["revision"].text
        switch model.page {
        case .inbox where model.queueFocus != nil: model.openQueue(project: project)
        case .chat: model.showChats(project: project)
        case .board: model.filterWorkspace(project, section: model.ticketFilters.taskList)
        case .sessions:
            routes.openSessions(project, needsInput: model.sessionTab == 2 || model.target["kind"] == "permission_request")
        case .ledger, .history, .automation, .decisions, .projects:
            model.openOverview(model.page, revision: revision, project: project)
        default: model.filterWorkspace(project)
        }
    }
}

@MainActor
struct TaskSections: View {
    @ObservedObject var model: DesktopModel
    private var project: String { model.visibleProjectID }

    private var title: String {
        switch model.page {
        case .board: return model.ticketFilters.taskList.rawValue
        case .inbox, .tickets:
            if model.composingTask || model.task["lifecycle"] == "backlog" { return "Ideas" }
            if model.task["lifecycle"] == "ready" { return "Up next" }
            if model.task["lifecycle"].oneOf("done", "cancelled", "ended") { return "Done" }
            return "Tasks"
        case .projects: return "Project settings"
        case .history: return model.historySection == .tasks ? "Done" : "History"
        case .automation: return (model.requestedAutomationSection ?? model.ticketFilters.automation).rawValue
        default: return "Tasks"
        }
    }

    private var blocked: Bool {
        model.busy || model.readOnly || model.confirmation != nil || !model.terminalOwner.isEmpty ||
            model.addProjectRequest != nil || model.editingIdeaID != nil || ChangesWindow.editing != nil
    }

    var body: some View {
        Menu(title) {
            item("Ideas") { model.filterWorkspace(project, section: .ideas) }
            item("Up next") { model.filterWorkspace(project, section: .upNext) }
            item("Done") { history(.tasks) }
            item("Templates") { model.openAutomation(.templates) }
            item("Schedules") { model.openAutomation(.schedules) }
            item("Project settings") { open(.projects) }
            Divider()
            item("Board") { model.filterWorkspace(project) }
            item("New project task…") { model.newTicket() }.disabled(model.newTicketBlock != nil)
            item("Drafts and archive") { open(.tickets) }
            item("Project notes") { model.openAutomation(.notes) }
            item("Decisions") { open(.decisions) }
            item("Sessions and permissions") { open(.sessions) }
            item("History") { history(.activity) }
        }.fixedSize().disabled(blocked)
            .accessibilityLabel("Tasks section").accessibilityValue(Text(title)).help("Switch Tasks section")
    }

    private func item(_ label: String, action: @escaping () -> Void) -> some View {
        let origin = model.binding
        let selected = project
        return Button(label) {
            guard !blocked, origin == model.binding, selected == project else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            action()
        }
    }

    private func open(_ page: DesktopPage) {
        model.openOverview(page, revision: model.state["revision"].text, project: project)
    }

    private func history(_ section: HistorySection) {
        guard model.page != .history || !model.taskID.isEmpty || model.canDiscardEdits() else { return }
        open(.history)
        if model.page == .history && model.taskID.isEmpty && model.projectID == project {
            model.historySection = section
        }
    }
}
