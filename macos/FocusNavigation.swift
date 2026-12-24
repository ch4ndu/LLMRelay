import SwiftUI

private enum FocusTab: String, CaseIterable {
    case queue = "Queue", tasks = "Tasks", chat = "Chat", memory = "Memory"
}

enum TaskListSection: String {
    case board = "Board", ideas = "Ideas", upNext = "Up next"
}

@MainActor
struct FocusNavigation: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let offline: Bool
    let showSettings: () -> Void
    let refresh: () -> Void
    @Binding var sidebar: Bool

    private var current: FocusTab? {
        guard !offline else { return nil }
        switch model.page {
        case .inbox where model.queueFocus != nil: return .queue
        case .chat: return .chat
        case .ledger: return .memory
        case .providers, .overview, .presets, .diagnostics: return nil
        default: return .tasks
        }
    }

    private var newTaskBlock: String? {
        if offline { return "Connect to the service first." }
        if workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil {
            return "Finish the current action first."
        }
        return model.quickAddBlock
    }

    var body: some View {
        HStack(spacing: 12) {
            HStack(spacing: 10) {
                Text("AgentPane").font(.title3.bold())
                if model.returnPage != nil && !offline {
                    Button { model.goBack() } label: {
                        Image(systemName: "chevron.left").frame(width: 26, height: 30).contentShape(Rectangle())
                    }.buttonStyle(.plain).desktopIcon(model.backLabel).keyboardShortcut("[")
                        .disabled(navigationBlocked)
                }
                DesktopHelp("Keyboard shortcuts", "Press ⌘N for a new task, ⌘F to find, ⌘R to refresh and ⌘[ to go back. ⌘, opens Settings. ⌘W closes the window. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
                actions
                if model.busy || model.showingRefresh {
                    ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: 2) {
                ForEach(FocusTab.allCases.filter { $0 != .chat || model.state["chat"].showsChat }, id: \.self) { tab in
                    Button { open(tab) } label: {
                        Text(tab.rawValue).font(.body.weight(tab == current ? .semibold : .regular))
                            .frame(minWidth: 76, minHeight: 29).padding(.horizontal, 6)
                            .background(tab == current ? studio.colors.paper : Color.clear, in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityAddTraits(tab == current ? .isSelected : [])
                }
            }
            .padding(3).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
            .disabled(offline || navigationBlocked)
            HStack(spacing: 12) {
                projects
                Button(action: showSettings) {
                    Image(systemName: "gearshape").font(.title2)
                        .frame(width: 32, height: 32).contentShape(Rectangle())
                }.buttonStyle(.plain).desktopIcon("Settings", help: "Settings (⌘,)").keyboardShortcut(",")
                    .disabled(navigationBlocked)
                Button {
                    guard newTaskBlock == nil else { return }
                    model.quickAdd()
                } label: {
                    Image(systemName: "plus").font(.title3.bold())
                        .frame(width: 36, height: 36)
                        .foregroundColor(newTaskBlock == nil ? studio.colors.ink : studio.muted)
                        .background(newTaskBlock == nil ? studio.colors.accent : studio.colors.soft, in: Circle())
                }
                .buttonStyle(.plain).keyboardShortcut("n")
                .desktopIcon("Quick add", help: newTaskBlock ?? "Add an idea or task (⌘N)")
                .accessibilityHint(Text(newTaskBlock ?? "Save an idea or choose a project and review a task"))
                .disabled(newTaskBlock != nil)
            }.frame(maxWidth: .infinity, alignment: .trailing)
        }
        .padding(.horizontal, 18).padding(.vertical, studio.compact ? 7 : 11)
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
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

    private var projects: some View {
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
        .disabled(offline || navigationBlocked)
    }

    private var navigationBlocked: Bool {
        workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil ||
            model.busy || model.editingIdeaID != nil || model.confirmation != nil || !model.terminalOwner.isEmpty || ChangesWindow.editing != nil
    }

    private func changeScope(_ project: String) {
        guard !navigationBlocked, !offline else { return }
        let revision = model.state["revision"].text
        switch model.page {
        case .inbox where model.queueFocus != nil: model.openQueue(project: project)
        case .chat: model.showChats(project: project)
        case .board: model.filterWorkspace(project, section: model.ticketFilters.taskList)
        case .ledger, .history, .automation, .decisions, .sessions, .projects:
            model.openOverview(model.page, revision: revision, project: project)
        default: model.filterWorkspace(project)
        }
    }

    private func open(_ tab: FocusTab) {
        guard !navigationBlocked, !offline else { return }
        let project = model.visibleProjectID
        switch tab {
        case .queue:
            if model.queueFocus == nil { model.openQueue(project: project) }
        case .tasks: model.filterWorkspace(project)
        case .chat:
            if model.page != .chat { model.showChats(project: project) }
        case .memory: model.openOverview(.ledger, revision: model.state["revision"].text, project: project)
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
