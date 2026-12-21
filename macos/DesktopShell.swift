import SwiftUI

// Route Find to a mounted field in the active window, including sheets and comparisons.
// A hidden or disabled field must not steal a keystroke from a different page.
struct DesktopFindField: NSViewRepresentable {
    let priority: Int
    let focus: () -> Void

    final class Anchor: NSView {
        var priority = 0
        var focus: (() -> Void)?
    }

    func makeNSView(context: Context) -> Anchor { Anchor() }

    func updateNSView(_ anchor: Anchor, context: Context) {
        anchor.priority = priority
        anchor.focus = context.environment.isEnabled ? focus : nil
    }

    @MainActor static func target(in window: NSWindow?) -> Anchor? {
        guard let window, let root = (window.attachedSheet ?? window).contentView else { return nil }
        var best: Anchor?
        func visit(_ view: NSView) {
            guard !view.isHidden, view.alphaValue > 0 else { return }
            if let field = view as? Anchor, field.focus != nil, !field.bounds.isEmpty {
                if let best, (best.visibleRect.isEmpty ? 0 : 1, best.priority)
                    >= (field.visibleRect.isEmpty ? 0 : 1, field.priority) { return }
                best = field
            }
            for child in view.subviews { visit(child) }
        }
        visit(root)
        return best
    }
}

private struct SearchableField: ViewModifier {
    let priority: Int
    @FocusState private var focused: Bool

    func body(content: Content) -> some View {
        content.desktopFind($focused, priority: priority)
    }
}

extension View {
    func desktopFind(priority: Int = 0) -> some View {
        modifier(SearchableField(priority: priority))
    }

    func desktopFind(_ field: FocusState<Bool>.Binding, priority: Int = 0) -> some View {
        focused(field).background(DesktopFindField(priority: priority) { field.wrappedValue = true })
    }
}

enum DesktopActionStyle {
    case primary, secondary, navigation, destructive
}

// Let the window receive the first keystroke. Tab can then focus controls normally.
private struct InitialDialogFocus: NSViewRepresentable {
    final class Anchor: NSView {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard let window else { return }
            DispatchQueue.main.async { [weak self, weak window] in
                guard let window, self?.window === window,
                      !(window.firstResponder is NSText), !(window.firstResponder is NSTextField) else { return }
                window.makeFirstResponder(nil)
            }
        }
    }

    func makeNSView(context: Context) -> Anchor { Anchor() }
    func updateNSView(_ anchor: Anchor, context: Context) {}
}

extension View {
    func desktopDialog() -> some View {
        background(InitialDialogFocus().frame(width: 0, height: 0))
    }

    @ViewBuilder func desktopAction(_ style: DesktopActionStyle) -> some View {
        switch style {
        case .primary: buttonStyle(.borderedProminent).controlSize(.large)
        case .secondary: buttonStyle(.bordered)
        case .navigation: buttonStyle(.link)
        case .destructive: buttonStyle(.bordered).controlSize(.large).foregroundColor(.red)
        }
    }

    func desktopIcon(_ label: String, help: String? = nil) -> some View {
        accessibilityLabel(Text(verbatim: label)).help(Text(verbatim: help ?? label))
    }
}

struct DesktopHelp: View {
    private let title, explanation: String
    private let explainTrip: Bool
    @State private var showing = false

    init(_ title: String, _ explanation: String, explainTrip: Bool = false) {
        self.title = title
        self.explanation = explanation
        self.explainTrip = explainTrip
    }

    var body: some View {
        Button { showing.toggle() } label: {
            Image(systemName: "questionmark.circle").frame(width: 28, height: 28).contentShape(Rectangle())
        }
        .buttonStyle(.borderless).desktopIcon("Help with " + title, help: explanation)
        .popover(isPresented: $showing) {
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: explanation).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                if explainTrip { TripExplanation() }
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
            }.padding().frame(width: explainTrip ? 480 : 320).desktopDialog()
        }
    }
}

@MainActor
struct DesktopFormNotice: View {
    @ObservedObject var model: DesktopModel
    let form: DesktopForm

    var body: some View {
        HStack {
            switch model.formStatus(form) {
            case .unsaved: Text("Not saved yet")
            case .saving: Text("Saving locally…")
            case .saved: Label("Saved on this Mac", systemImage: "checkmark.circle")
            case .failed:
                Text("Couldn’t save locally. Check storage or copy your edits before leaving.")
                Button("Retry") { model.flushForms() }
            case .stale: Text("This draft belongs to an older selection. Review and copy the text before starting again.")
            case .uncertain: Text("Check the saved request and the workspace. Sending a new request could repeat the change.")
            }
        }.font(.callout).fixedSize(horizontal: false, vertical: true)
    }
}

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

extension DesktopPage {
    var symbol: String {
        switch self {
        case .inbox: return "doc.text"
        case .presets: return "person.2"
        case .ledger: return "square.stack.3d.up"
        case .board: return "rectangle.split.3x1"
        case .overview: return "rectangle.3.offgrid"
        case .tickets: return "checklist"
        case .decisions: return "checkmark.circle"
        case .sessions: return "terminal"
        case .conversations: return "bubble.left.and.bubble.right"
        case .projects: return "folder"
        case .providers: return "cpu"
        case .history: return "clock"
        case .automation: return "calendar"
        case .diagnostics: return "stethoscope"
        }
    }

    var label: String {
        switch self {
        case .inbox: return "task"
        case .ledger: return "Project memory"
        case .presets: return "Team presets"
        case .projects: return "Project settings"
        case .tickets: return "Task settings"
        case .overview: return "Service"
        default: return rawValue.capitalized
        }
    }
}

@MainActor
struct DesktopShell: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void
    @State private var settings = false
    @State private var recoverySheet = false
    @State private var offlinePage: DesktopPage?
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage("workspaceAppearance") private var appearance = "system"
    @AppStorage("workspaceIcon") private var appIcon: AppIcon = .flare

    private var accent: Color {
        if contrast == .increased { return Color(nsColor: .controlAccentColor) }
        return colorScheme == .dark ? Color(red: 0.30, green: 0.80, blue: 0.55)
            : Color(red: 0.06, green: 0.42, blue: 0.27)
    }

    private var offline: Bool { model.readOnly || model.state.isNull || workspace.status?.observed != .running }
    private var visiblePage: DesktopPage { offline ? offlinePage ?? model.page : model.page }

    var body: some View {
        HSplitView {
            navigation.frame(minWidth: 192, idealWidth: 216, maxWidth: 248)
            VStack(spacing: 0) {
                if visiblePage == .overview || offline {
                    HStack {
                        if !offline, model.returnPage != nil {
                            Button { model.goBack() } label: {
                                Label("Back", systemImage: "chevron.left").frame(minHeight: 30).contentShape(Rectangle())
                            }.desktopAction(.navigation).keyboardShortcut("[").padding(.leading, 16)
                        }
                        WorkspaceHeader(model: workspace, send: send)
                        if offline { workspaceLinks.padding(.trailing, 16) }
                    }.disabled(model.busy)
                    Divider()
                }
                if !workspace.notice.isEmpty { notice(workspace.notice) }
                if workspace.notificationsDenied {
                    HStack {
                        Text("macOS blocked notifications. Allow alerts for AgentPane, then check Notifications in Settings.")
                        Spacer()
                        Button("Notification settings") { send(.notificationSettings) }
                    }.padding(10)
                    Divider()
                }
                if let status = workspace.status, status.needsUpdate && status.observed == .running {
                    notice("This app and the installed service differ. When work is idle, choose Stop service in the AgentPane menu, then Update service.")
                }
                if model.readOnly && model.hasOpenWork {
                    HStack {
                        Text(model.draftDetached
                            ? "These edits belong to a previous service session. You can’t submit them here."
                            : "Your edits are read-only until the workspace refreshes.")
                        Spacer()
                        if offlinePage != nil { Button("Show edits") { offlinePage = nil } }
                        Button("Discard unsaved work…") { model.reviewDiscard() }
                    }.padding(10)
                    Divider()
                }
                if model.reconnecting {
                    notice("Reconnecting to the service. This view is read-only until AgentPane checks for changes.")
                } else if let error = model.problem {
                    notice(error.localizedDescription)
                }
                if !model.message.isEmpty {
                    notice(model.message, dismiss: true)
                }
                if let pending = model.pending, !model.busy {
                    recovery(pending)
                }
                if let run = model.preparation, !(run.projectSetup && model.page == .projects && model.projectID == run.projectID) {
                    TaskPreparationBanner(model: model, run: run)
                    Divider()
                }
                pageContent
            }
            .frame(minWidth: 750, maxWidth: .infinity, maxHeight: .infinity)
        }
        .accentColor(accent)
        .disabled(workspace.shutdown != nil)
        .onAppear {
            applyAppearance()
            appIcon.apply()
        }
        .onChange(of: offline) { if !$0 { offlinePage = nil } }
        .onChange(of: workspace.path) { _ in offlinePage = nil }
        .onChange(of: appearance) { _ in applyAppearance() }
        .onChange(of: appIcon) { $0.apply() }
        .sheet(item: Binding(get: { model.confirmation }, set: { if $0 == nil { model.cancelConfirmation() } })) { review in
            confirmation(review).desktopDialog()
        }
    }

    private var pageContent: some View {
        let keepPage = model.hasOpenWork || model.reconnecting
        let overlay = offline && (offlinePage != nil || !keepPage)
        return ZStack {
            VStack(spacing: 0) {
                if model.page != .overview && !model.state.isNull {
                    selection
                    Divider()
                }
                if !offline && model.page != .diagnostics && model.workspaceIndex.restoreHeld {
                    HStack {
                        Text("Work is on hold after a restore. Review the required checks before restarting.")
                        Spacer()
                        Button("Recovery steps") { model.navigate(.diagnostics) }
                    }.padding(10)
                }
                if !overlay || keepPage { content.frame(maxWidth: .infinity, maxHeight: .infinity) }
            }
            .disabled(!model.canTypeInTicket || offline).opacity(overlay ? 0 : 1).accessibilityHidden(overlay)
            .allowsHitTesting(!overlay)
            if overlay {
                if visiblePage == .diagnostics {
                    WorkspaceRecovery(model: workspace, desktop: model, send: send)
                } else {
                    WorkspaceView(model: workspace, desktop: model, send: send, showRecovery: { offlinePage = .diagnostics })
                }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(nsColor: .windowBackgroundColor))
    }

    private func applyAppearance() {
        switch appearance {
        case "dark": NSApp.appearance = NSAppearance(named: .darkAqua)
        case "light": NSApp.appearance = NSAppearance(named: .aqua)
        default: NSApp.appearance = nil
        }
    }

    private var navigation: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                if let image = appIcon.image {
                    Image(nsImage: image).resizable().frame(width: 34, height: 34).accessibilityLabel("AgentPane").help("AgentPane")
                }
                Spacer()
                DesktopHelp("Workspace", "Press ⌘N for a new task, ⌘F to search the board and ⌘R to refresh. ⌘W closes the window and keeps work running. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
            }.padding(.horizontal, 16).frame(height: 52)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 3) {
                    projectFilter(nil)
                    section("Projects")
                    ForEach(model.state["projects"].items, id: \.id) { project in
                        projectFilter(project)
                    }
                    Button { model.addProject() } label: {
                        Label("Add project", systemImage: "plus")
                            .frame(maxWidth: .infinity, alignment: .leading).padding(.leading, 10).frame(height: 35)
                    }.buttonStyle(.plain).disabled(offline || model.addProjectRequest != nil)
                }.padding(11)
            }
            Divider()
            VStack(alignment: .leading, spacing: 2) {
                if !model.visibleProjectID.isEmpty {
                    destination(.projects)
                    destination(.ledger)
                }
                destination(.presets)
                destination(.providers)
                browseMenu
                Button { settings.toggle() } label: {
                    Label("Settings", systemImage: "slider.horizontal.3")
                        .frame(maxWidth: .infinity, alignment: .leading).padding(.leading, 10).frame(height: 35)
                }.buttonStyle(.plain)
                    .popover(isPresented: $settings, arrowEdge: .trailing) { preferences.desktopDialog() }
                HStack(spacing: 8) {
                    Group {
                        if model.busy || (model.showingRefresh && !offline) {
                            ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                        } else {
                            Circle().fill(statusColor).frame(width: 8, height: 8).accessibilityHidden(true)
                        }
                    }.frame(width: 16, height: 16)
                    Button { openDestination(.overview) } label: {
                        Text(verbatim: workspace.serviceLabel).font(.callout.weight(.medium)).fixedSize(horizontal: false, vertical: true)
                    }.buttonStyle(.plain).help("Service status and recovery")
                    Spacer(minLength: 0)
                    Button { send(.refresh) } label: { Image(systemName: "arrow.clockwise").frame(width: 24, height: 26) }
                        .buttonStyle(.plain).desktopIcon("Refresh", help: "Refresh (⌘R)").disabled(workspace.busy)
                }.padding(.horizontal, 10).padding(.bottom, 8)
            }.padding(.horizontal, 11).padding(.top, 6)
        }
        .background(.regularMaterial)
        .disabled(model.busy)
    }

    private var statusColor: Color {
        switch workspace.status?.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }

    private var preferences: some View {
        ScrollView {
            preferenceControls.frame(maxWidth: .infinity, alignment: .leading).padding(16)
        }.frame(width: 372, height: 520)
    }

    private var preferenceControls: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Workspace settings").font(.headline)
            Picker("Appearance", selection: $appearance) {
                Text("System").tag("system")
                Text("Light").tag("light")
                Text("Dark").tag("dark")
            }.pickerStyle(.segmented)
            AppIconPicker(selection: $appIcon)
            Divider()
            Label(workspace.serviceLabel, systemImage: "server.rack")
            Text("Closing this window keeps the service running. Stop service leaves the app open. Quit AgentPane stops both.")
                .font(.callout).foregroundColor(.secondary)
            Text(verbatim: workspace.path).font(.caption).textSelection(.enabled).foregroundColor(.secondary)
            if let status = workspace.status {
                serviceControls(status)
                    .disabled(workspace.busy || workspace.settingUp || model.confirmation != nil)
            }
            Divider()
            Label("Notifications", systemImage: "bell")
            if workspace.notificationsDenied {
                Text("Allow AgentPane alerts in macOS Notifications.").font(.callout)
                Button("Notification settings…") { settings = false; send(.notificationSettings) }
            }
            if !workspace.notificationsDenied || workspace.notificationsEnabled {
                Button(workspace.notificationsEnabled ? "Disable notifications" : "Enable notifications…") {
                    settings = false
                    send(.notifications)
                }.disabled(workspace.path.isEmpty)
            }
            Divider()
            workspaceLinks
        }
    }

    @ViewBuilder private func serviceControls(_ status: ServiceStatus) -> some View {
        if let warning = status.startWarning, workspace.canSetUpAndStart || workspace.canStart {
            Text(warning).font(.callout).foregroundColor(.orange)
        }
        if workspace.canStop {
            Button(workspace.stopTitle) { settings = false; send(.stop) }
        } else if workspace.canSetUpAndStart {
            Button("Set up and start") { settings = false; send(.setupAndStart) }
        } else if workspace.canStart {
            Button("Start service") { settings = false; send(.start) }
        } else if workspace.canInstall && !workspace.installationHeld {
            Button(status.installTitle) { settings = false; send(.install) }
        }
        if status.installed && !status.pending_installation &&
            (!workspace.installationHeld || status.login_enabled || status.login_pending != nil) {
            Button(status.loginActionTitle) { settings = false; send(.login) }
                .help("Starting at login is optional. Changing it leaves current work alone.")
        }
    }

    private func section(_ title: String) -> some View {
        Text(title).font(.callout.weight(.semibold)).foregroundColor(.secondary)
            .padding(.leading, 10).padding(.top, 17).padding(.bottom, 4)
    }

    private var workspaceLinks: some View {
        HStack {
            Button("Overview") { settings = false; openDestination(.overview) }
            Button("Diagnostics") { settings = false; openDestination(.diagnostics) }
                .help("Open recovery steps")
        }
    }

    private var browseMenu: some View {
        let pages: [DesktopPage] = [.sessions, .conversations, .history, .automation, .diagnostics]
        return Menu {
            ForEach(pages, id: \.self) { page in
                Button { openDestination(page) } label: {
                    Label(page.label, systemImage: page.symbol)
                }
                .accessibilityAddTraits(visiblePage == page ? .isSelected : [])
                .disabled(!canOpen(page))
            }
        } label: {
            Label("More", systemImage: "ellipsis.circle")
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .menuStyle(.borderlessButton)
        .accessibilityLabel("More workspace tools")
        .accessibilityValue(Text(pages.contains(visiblePage) ? visiblePage.label : ""))
        .padding(.horizontal, 10).frame(height: 35)
    }

    private func canOpen(_ page: DesktopPage) -> Bool {
        !offline || page == .overview || page == .diagnostics
    }

    private func openDestination(_ page: DesktopPage) {
        guard canOpen(page), !model.busy, workspace.shutdown == nil else { return }
        if offline {
            offlinePage = page
        } else if page != visiblePage {
            if page == .sessions && !model.ticketHasEdits { showSessions() }
            else if page == .projects { model.openProjectSetup() }
            else if page == .ledger {
                model.openOverview(.ledger, revision: model.state["revision"].text, project: model.visibleProjectID)
            } else { model.navigate(page) }
        }
    }

    private func destination(_ page: DesktopPage) -> some View {
        let selected = visiblePage == page
        return Button { openDestination(page) } label: {
            HStack(spacing: 9) {
                Image(systemName: page.symbol).frame(width: 18)
                Text(page == .projects ? "Project setup" : page.label)
                Spacer(minLength: 0)
            }
            .foregroundColor(.primary).font(selected ? .body.weight(.semibold) : .body)
            .padding(.horizontal, 10).frame(height: 35)
            .background(selected ? Color.accentColor.opacity(0.15) : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
        .disabled(!canOpen(page))
    }

    private func showSessions() {
        let scope = model.visibleProjectID
        let tickets = model.workspaceIndex.tickets.filter { scope.isEmpty || $0.project.id == scope }
        let running = tickets.flatMap(\.sessions).filter { $0["status"] == "running" }
        let exact = running.first { $0.id == model.sessionID && $0["task_id"].text == model.taskID }
        let candidates = running.filter { model.taskID.isEmpty || $0["task_id"].text == model.taskID }
        if let session = exact ?? (candidates.count == 1 ? candidates[0] : nil),
           let ticket = tickets.first(where: { $0.id == session["task_id"].text }) {
            model.openOverview(.sessions, revision: model.state["revision"].text, project: ticket.project.id,
                               task: ticket.id, session: session.id)
        } else {
            let current = tickets.first { $0.id == model.taskID }
            model.openOverview(.sessions, revision: model.state["revision"].text,
                               project: current?.project.id ?? scope, task: current?.id ?? "")
        }
    }

    private func projectFilter(_ project: J?) -> some View {
        let id = project?.id ?? ""
        let selected = model.page == .board ? model.workspaceProjectID == id :
            (!id.isEmpty && model.visibleProjectID == id)
        let index = model.workspaceIndex
        let count = index.attentionCounts[id] ?? 0
        return Button { model.filterWorkspace(id) } label: {
            HStack(spacing: 9) {
                if let project { ProjectBadge(project: project) }
                else { Image(systemName: "square.grid.2x2").frame(width: 18) }
                Text(verbatim: project?["display_name"].text ?? "All projects").lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 2)
                if count > 0 {
                    Text("\(count)").font(.caption.bold()).foregroundColor(.orange)
                        .help("Needs your attention")
                } else if index.runningProjects.contains(id) {
                    Circle().fill(Color.accentColor).frame(width: 7, height: 7).accessibilityLabel("In progress")
                }
            }
            .foregroundColor(selected ? .accentColor : .primary).font(selected ? .body.weight(.semibold) : .body)
            .padding(.horizontal, 10).frame(height: 35)
            .background(selected ? Color.accentColor.opacity(0.14) : .clear, in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
            .help(project?["repository_path"].text ?? "Show all projects").disabled(offline)
    }

    private var selection: some View {
        let project = model.state.row("projects", model.visibleProjectID)
        let inTask = model.page == .inbox || model.watchingTask
        let chooseProject = ![.ledger, .presets, .board, .providers, .projects].contains(model.page) &&
            !inTask && !model.composingTask && model.addProjectRequest == nil
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                if model.page == .board {
                    if project.isNull { Text("All projects").fontWeight(.semibold) }
                    else {
                        Button("All projects") { model.filterWorkspace("") }.desktopAction(.navigation)
                        Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        Text(verbatim: project["display_name"].text).fontWeight(.semibold)
                    }
                } else {
                    if model.returnPage != nil {
                        Button { model.goBack() } label: {
                            Label("Back", systemImage: "chevron.left").frame(minHeight: 30).contentShape(Rectangle())
                        }.desktopAction(.navigation).keyboardShortcut("[")
                    }
                    if (inTask || model.page == .ledger) && !project.isNull {
                        Button {
                            model.openOverview(.board, revision: model.state["revision"].text, project: project.id)
                        } label: {
                            Text(verbatim: project["display_name"].text)
                        }.desktopAction(.navigation).help("Open project board")
                        Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        if model.watchingTask {
                            Button { model.openOverview(.inbox, revision: model.state["revision"].text,
                                                        project: project.id, task: model.taskID) } label: {
                                Text(verbatim: model.task["title"].text)
                            }.desktopAction(.navigation)
                            Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        }
                    }
                    Text(verbatim: pageTitle).fontWeight(.semibold).accessibilityAddTraits(.isHeader)
                    if inTask && !model.taskID.isEmpty {
                        Button {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(model.taskID, forType: .string)
                        } label: {
                            Image(systemName: "doc.on.doc").frame(width: 28, height: 28).contentShape(Rectangle())
                        }.buttonStyle(.plain).desktopIcon("Copy task ID", help: "Copy " + model.taskID)
                    }
                }
                Spacer(minLength: 4)
                if model.page == .diagnostics {
                    Button("Workspace recovery…") { recoverySheet = true }
                        .sheet(isPresented: $recoverySheet) {
                            WorkspaceRecovery(model: workspace, desktop: model, send: send)
                                .frame(minWidth: 500, idealWidth: 620, maxWidth: 900, minHeight: 320, idealHeight: 450, maxHeight: 850).desktopDialog()
                            Button("Close") { recoverySheet = false }.keyboardShortcut(.cancelAction).padding()
                        }
                }
                if !project.isNull && ![.projects, .tickets, .providers].contains(model.page) {
                    Button {
                        model.openOverview(.projects, revision: model.state["revision"].text, project: project.id)
                    } label: {
                        Image(systemName: "slider.horizontal.3").frame(width: 32, height: 32).contentShape(Rectangle())
                    }.buttonStyle(.plain).desktopIcon("Project settings")
                }
                if !model.composingTask && model.addProjectRequest == nil && ![.projects, .providers].contains(model.page) &&
                    (project.isNull ? model.state["workflow_execution"].items.contains(where: { $0.canCreateTasks })
                                    : model.state.workflowForProject(project.id).canCreateTasks) {
                    Button { model.newTicket() } label: { Label("New task", systemImage: "plus") }
                        .keyboardShortcut("n").desktopAction(.primary)
                        .disabled(offline || model.newTicketBlock != nil)
                        .help(model.newTicketBlock ?? "New task (⌘N)")
                }
            }.frame(minHeight: 32)
            if chooseProject { scopePickers }
        }.lineLimit(1).truncationMode(.middle)
            .padding(.horizontal, 20).padding(.vertical, 10)
            .background(Color(nsColor: .controlBackgroundColor))
    }

    private var pageTitle: String {
        if model.composingTask { return "New task" }
        if model.page == .projects && model.addProjectRequest != nil { return "Add project" }
        if model.page == .inbox { return model.task["title"].text.isEmpty ? "Task" : model.task["title"].text }
        if model.watchingTask { return "Watch" }
        return model.page.label
    }

    private var scopePickers: some View {
        HStack {
            Picker("Project", selection: model.guardedSelection($model.projectID)) {
                Text(model.page == .history ? "All projects" : "Select project").tag("")
                ForEach(model.state["projects"].items, id: \.id) { project in
                    Text(verbatim: project["display_name"].text).tag(project.id)
                }
            }.frame(maxWidth: 300)
            if [.decisions, .sessions, .conversations, .history, .automation, .diagnostics].contains(model.page) {
                Picker("Task", selection: model.guardedSelection($model.taskID)) {
                    Text(model.page == .history ? "All tasks" : "No task selected").tag("")
                    ForEach(model.state["tasks"].items.filter {
                        model.projectID.isEmpty || $0["project_id"].text == model.projectID
                    }, id: \.id) { task in
                        Text(verbatim: task["title"].text + (task["archived"].flag ? " (archived)" : "")).tag(task.id)
                    }
                }.frame(maxWidth: 360)
            }
        }.disabled(model.ticketHasEdits || !model.promotion.isNull)
    }

    private var content: some View {
        let watching = model.watchingTask
        return ZStack {
            // Keep the same task's tab, scroll view and disclosures mounted behind Watch.
            if model.page == .inbox || watching, let ticket = model.selectedTask {
                InboxDetail(model: model, ticket: ticket)
                    .disabled(watching).opacity(watching ? 0 : 1)
                    .accessibilityHidden(watching).allowsHitTesting(!watching)
            }
            destination
        }
    }

    @ViewBuilder private var destination: some View {
        switch model.page {
        case .inbox:
            if model.selectedTask == nil {
                VStack {
                    Text("This task is no longer on the board.")
                    Button("All projects") { model.filterWorkspace("") }
                    Button("View history") { model.navigate(.history) }
                }
            }
        case .board:
            if model.workspaceProjectID.isEmpty { AllProjects(model: model) }
            else { ProjectBoard(model: model) }
        case .ledger: ProjectLedgerView(model: model)
        case .presets: TeamPresetsView(model: model)
        case .overview: WorkspaceView(model: workspace, desktop: model, send: send)
        case .tickets:
            if model.draftDetached && !model.promotion.isNull {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        Text("Pending conversation import").font(.headline)
                        if !model.promotion["link_only"].flag { Text(verbatim: model.promotion["original_request"].text) }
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
                ScrollView {
                    Text(verbatim: message).font(.callout).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }.frame(height: message.count > 100 || message.contains("\n") ? 48 : 20)
                if dismiss { Button("Dismiss") { model.showError("") }.controlSize(.small) }
            }.padding(10)
            Divider()
        }
    }

    private func recovery(_ record: SavedMutation) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Delivery unknown · " + record.title, systemImage: "exclamationmark.triangle").font(.headline)
            DisclosureGroup("Details") {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if !record.projectID.isEmpty { Text(verbatim: "Project " + record.projectID) }
                        if !record.taskID.isEmpty { Text(verbatim: "Task " + record.taskID) }
                        if !record.operationID.isEmpty { Text(verbatim: record.operationID) }
                        if let id = record.reconciliationID { Text(verbatim: id.uuidString) }
                        if let saved = record.savedAt {
                            Text("Saved on this Mac \(Date(timeIntervalSince1970: TimeInterval(saved)).formatted(date: .abbreviated, time: .shortened))")
                        }
                        Text(verbatim: "Reviewed revision " + record.revision)
                        Text(verbatim: record.detail)
                    }
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 128)
            }
            if offline {
                Text("This action is saved in the original workspace. Reconnect to check it. Nothing is resent automatically.")
            } else if record.identity != model.identity {
                Text("This request belongs to a previous service session. Inspect the current workspace before removing the record.")
            } else if record.reconciliationID != nil {
                Text("Check whether the earlier recovery request finished. The original request stays saved.")
            } else if model.checkedRequest == record.id && model.checkedRevision == model.state["revision"].text {
                Text(verbatim: model.resendBlock ?? "Latest workspace checked. Delivery is unconfirmed. Check the affected item to avoid repeating a change.")
            } else {
                Text("Last confirmed step was saving this request locally. Check its status before trying again.")
            }
            HStack {
                if offline || !model.storageAvailable {
                    Button("Check connection") { send(.refresh) }.disabled(workspace.busy)
                    CopyRecoveryDetails(model: workspace, pending: record)
                } else {
                    Button("Check request status") { model.checkRequestStatus() }
                }
                if !offline && model.canRecover && record.recovery != .conversation {
                    Button(recoveryTitle(record.recovery)) {
                        model.reviewRecovery()
                    }
                }
                Spacer()
                if !offline && model.storageAvailable {
                    Button(record.reconciliationID == nil ? "Remove saved request…" : "Remove saved reconciliation…") {
                        model.reviewRemoval()
                    }
                }
            }.controlSize(.small)
        }
        .font(.callout).padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.1))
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
            if review.authorizesTaskAccess {
                Label("Review the folder, agents and checks below. Only allow commands you trust.", systemImage: "lock.open")
                    .font(.callout).fixedSize(horizontal: false, vertical: true)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(verbatim: review.detail).lineLimit(nil)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    DisclosureGroup("Technical details") {
                        if !review.technicalDetail.isEmpty {
                            Text(verbatim: review.technicalDetail).font(.caption).textSelection(.enabled)
                            CopyReviewText(title: "Copy technical details", text: review.technicalDetail)
                        }
                        Text(verbatim: "Service data folder · " + workspace.path)
                            .font(.caption).foregroundColor(.secondary).textSelection(.enabled)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: review.authorizesTaskAccess ? 420 : 320)
            HStack {
                Spacer()
                Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.cancelAction)
                Button(review.title) {
                    guard model.confirmation?.id == review.id else { return }
                    let discarding = model.readOnly && model.hasOpenWork
                    model.confirm()
                    if discarding && !model.hasOpenWork { send(.refresh) }
                }.desktopAction(review.isDestructive ? .destructive : .primary)
            }
        }
        .padding(22).frame(width: review.authorizesTaskAccess ? 640 : 570)
    }
}
