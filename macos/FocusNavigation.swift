import SwiftUI

private enum FocusTab: String, CaseIterable {
    case queue = "Queue", tasks = "Tasks", memory = "Memory"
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
        return model.newTicketBlock
    }

    var body: some View {
        HStack(spacing: 12) {
            HStack(spacing: 10) {
                Text("AgentPane").font(.title3.bold())
                if model.returnPage != nil && !offline {
                    Button { model.goBack() } label: {
                        Image(systemName: "chevron.left").frame(width: 26, height: 30).contentShape(Rectangle())
                    }.buttonStyle(.plain).desktopIcon(model.backLabel).keyboardShortcut("[")
                }
                DesktopHelp("Keyboard shortcuts", "Press ⌘N for a new task, ⌘F to find, ⌘R to refresh and ⌘[ to go back. ⌘, opens Settings. ⌘W closes the window. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
                actions
                if model.busy || model.showingRefresh {
                    ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: 2) {
                ForEach(FocusTab.allCases, id: \.self) { tab in
                    Button { open(tab) } label: {
                        Text(tab.rawValue).font(.body.weight(tab == current ? .semibold : .regular))
                            .frame(minWidth: 76, minHeight: 29).padding(.horizontal, 6)
                            .background(tab == current ? studio.colors.paper : Color.clear, in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityAddTraits(tab == current ? .isSelected : [])
                }
            }
            .padding(3).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
            .disabled(offline || model.busy || !model.terminalOwner.isEmpty)
            HStack(spacing: 12) {
                projects
                Button(action: showSettings) {
                    Image(systemName: "gearshape").font(.title2)
                        .frame(width: 32, height: 32).contentShape(Rectangle())
                }.buttonStyle(.plain).desktopIcon("Settings", help: "Settings (⌘,)").keyboardShortcut(",")
                    .disabled(model.busy || !model.terminalOwner.isEmpty)
                Button {
                    guard newTaskBlock == nil else { return }
                    model.newTicket()
                } label: {
                    Image(systemName: "plus").font(.title3.bold())
                        .frame(width: 36, height: 36)
                        .foregroundColor(newTaskBlock == nil ? studio.colors.ink : studio.muted)
                        .background(newTaskBlock == nil ? studio.colors.accent : studio.colors.soft, in: Circle())
                }
                .buttonStyle(.plain).keyboardShortcut("n")
                .desktopIcon("New task", help: newTaskBlock ?? "New task (⌘N)")
                .accessibilityHint(Text(newTaskBlock ?? "Open the task editor"))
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
            .disabled(model.busy)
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
        .disabled(offline || model.busy || !model.terminalOwner.isEmpty)
    }

    private func changeScope(_ project: String) {
        let revision = model.state["revision"].text
        switch model.page {
        case .inbox where model.queueFocus != nil: model.openQueue(project: project)
        case .ledger, .history, .automation, .decisions, .sessions:
            model.openOverview(model.page, revision: revision, project: project)
        case .projects where !project.isEmpty: model.openOverview(.projects, revision: revision, project: project)
        default: model.filterWorkspace(project)
        }
    }

    private func open(_ tab: FocusTab) {
        let project = model.visibleProjectID
        switch tab {
        case .queue:
            if model.queueFocus == nil { model.openQueue(project: project) }
        case .tasks: model.filterWorkspace(project)
        case .memory: model.openOverview(.ledger, revision: model.state["revision"].text, project: project)
        }
    }
}

@MainActor
struct TaskSections: View {
    @ObservedObject var model: DesktopModel
    private var project: String { model.visibleProjectID }

    var body: some View {
        Menu("Tasks") {
            Button("Board") { model.filterWorkspace(project) }
            Button("Up next and run limits") { model.filterWorkspace(project, queueOnly: true) }.disabled(project.isEmpty)
            Button("Drafts and archive") { open(.tickets) }.disabled(project.isEmpty)
            Button("Project settings") { open(.projects) }.disabled(project.isEmpty)
            Button("Templates, schedules and notes") { open(.automation) }
            Divider()
            Button("Decisions") { open(.decisions) }
            Button("Sessions and permissions") { open(.sessions) }
            Button("Done") { history(.tasks) }
            Button("History") { history(.activity) }
        }.fixedSize().disabled(!model.terminalOwner.isEmpty)
            .accessibilityLabel("Tasks section")
    }

    private func open(_ page: DesktopPage) {
        model.openOverview(page, revision: model.state["revision"].text, project: project)
    }

    private func history(_ section: HistorySection) {
        guard model.page != .history || model.canDiscardEdits() else { return }
        open(.history)
        if model.page == .history && model.taskID.isEmpty && model.projectID == project {
            model.historySection = section
        }
    }
}
