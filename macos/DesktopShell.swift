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
        background(InitialDialogFocus().frame(width: 0, height: 0)).studioRoot()
    }

    func desktopAction(_ style: DesktopActionStyle) -> some View {
        buttonStyle(StudioAction(style: style))
    }

    func desktopIcon(_ label: String, help: String? = nil) -> some View {
        accessibilityLabel(Text(verbatim: label)).help(Text(verbatim: help ?? label))
    }
}

struct DesktopHelp: View {
    @Environment(\.studio) private var studio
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
            Image(systemName: "questionmark.circle").frame(width: studio.row, height: studio.row).contentShape(Rectangle())
        }
        .buttonStyle(.plain).desktopIcon("Help with " + title, help: explanation)
        .popover(isPresented: $showing) {
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: explanation).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                if explainTrip { ScrollView { TripExplanation() }.frame(maxHeight: 270) }
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
            }.foregroundColor(studio.colors.text).padding().frame(width: explainTrip ? 480 : 320).desktopDialog()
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
        case .projects: return "folder"
        case .providers: return "cpu"
        case .history: return "clock"
        case .automation: return "calendar"
        case .diagnostics: return "stethoscope"
        }
    }

    var label: String {
        switch self {
        case .inbox: return "Task"
        case .sessions: return "Watch"
        case .decisions: return "Needs you"
        case .providers: return "AI tools"
        case .ledger: return "Memory"
        case .presets: return "Saved teams"
        case .projects: return "Project settings"
        case .tickets: return "Task settings"
        case .overview: return "Service status"
        default: return rawValue.capitalized
        }
    }
}

@MainActor
struct DesktopShell: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        StudioWorkspace(model: model, workspace: workspace, send: send).studioRoot()
    }
}

@MainActor
private struct StudioWorkspace: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void
    @Environment(\.studio) private var studio
    @AppStorage("workspacePalette") private var palette: StudioPalette = .studio
    @AppStorage("workspaceSpacing") private var spacing = "comfortable"
    @State private var settings = false
    @State private var showProjects = false
    @State private var recoverySheet = false
    @State private var afterDismissal: (WorkspaceAction, ServiceStatus)?
    @State private var offlinePage: DesktopPage?
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage("workspaceAppearance") private var appearance = "system"
    @AppStorage("workspaceIcon") private var appIcon: AppIcon = .flare

    private var offline: Bool { model.readOnly || model.state.isNull || workspace.status?.observed != .running }
    private var visiblePage: DesktopPage { offline ? offlinePage ?? model.page : model.page }

    var body: some View {
        HSplitView {
            navigation.frame(minWidth: 192, idealWidth: 216, maxWidth: 248)
            VStack(spacing: 0) {
                if visiblePage == .overview || offline {
                    HStack {
                        if !offline, model.returnPage != nil { backButton.padding(.leading, 16) }
                        WorkspaceHeader(model: workspace, send: send)
                        if offline { workspaceLinks.padding(.trailing, 16) }
                    }.disabled(model.busy)
                    Divider()
                }
                workspaceNotices
                if workspace.notificationsDenied {
                    HStack {
                        Text("Notifications are off in macOS. Allow AgentPane alerts, then check Settings.")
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
                            ? "These edits are from an earlier connection. Copy them before leaving."
                            : "Your edits are read-only until the workspace refreshes.")
                        Spacer()
                        if offlinePage != nil { Button("Show edits") { offlinePage = nil } }
                        Button("Discard unsaved work…") { model.reviewDiscard() }
                    }.padding(10)
                    Divider()
                }
                if model.reconnecting {
                    notice("Reconnecting… You can read your work while AgentPane checks for changes.")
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
        .background(InitialDialogFocus().frame(width: 0, height: 0))
        .disabled(workspace.shutdown != nil)
        .onAppear {
            applyAppearance()
            appIcon.apply()
        }
        .onChange(of: offline) { disconnected in
            guard !disconnected else { return }
            offlinePage = nil
            if let key = workspace.openSessionsAfterRefresh {
                workspace.openSessionsAfterRefresh = nil
                if key == model.identity?.instanceKey {
                    model.openOverview(.sessions, revision: model.state["revision"].text, project: "")
                }
            }
        }
        .onChange(of: workspace.path) { _ in offlinePage = nil }
        .onChange(of: appearance) { _ in applyAppearance() }
        .onChange(of: appIcon) { $0.apply() }
        .sheet(item: Binding(get: { model.confirmation }, set: { if $0 == nil { model.cancelConfirmation() } })) { review in
            confirmation(review).desktopDialog()
        }
        .sheet(isPresented: $recoverySheet, onDismiss: finishDismissal) {
            VStack {
                WorkspaceRecovery(model: workspace, desktop: model, send: dismissAndSend)
                Button("Close") { recoverySheet = false }.keyboardShortcut(.cancelAction).padding()
            }
            .frame(minWidth: 500, idealWidth: 620, maxWidth: 900, minHeight: 320, idealHeight: 450, maxHeight: 850)
            .desktopDialog()
        }
        .sheet(item: $workspace.folderReview, onDismiss: presentDeletionReview) { session in
            StartFreshReview(session: session).desktopDialog().interactiveDismissDisabled()
        }
    }

    private func presentDeletionReview() {
        guard let next = workspace.pendingDeletionReview else { return }
        workspace.pendingDeletionReview = nil
        next.session.page = .ready(next.report)
        workspace.folderReview = next.session
    }

    @ViewBuilder private var workspaceNotices: some View {
        if !workspace.notice.isEmpty { notice(workspace.notice) }
        if !workspace.folderRecovery.isEmpty {
            HStack {
                Text(verbatim: workspace.folderRecovery)
                Spacer()
                Button("Check recovery…") { send(.folders(.recovery)) }
                    .disabled(workspace.busy || model.workspaceSwitchBlock != nil || workspace.status == nil)
            }.padding(10).background(studio.colors.warningFill)
        }
    }

    private func dismissAndSend(_ action: WorkspaceAction) {
        guard case .folders = action, let status = workspace.status else { send(action); return }
        afterDismissal = (action, status)
        settings = false
        recoverySheet = false
    }

    private func finishDismissal() {
        guard let (action, shown) = afterDismissal else { return }
        afterDismissal = nil
        guard shown == workspace.status else {
            model.showError("The service changed. Review the current folder and try again.")
            return
        }
        send(action)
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
            .background(studio.colors.canvas)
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
            HStack(spacing: 8) {
                if let image = appIcon.image {
                    Image(nsImage: image).resizable().frame(width: 28, height: 28)
                }
                Text("AgentPane").font(.title3.bold()).foregroundColor(studio.colors.heading)
                Spacer(minLength: 0)
                DesktopHelp("Keyboard shortcuts", "Press ⌘N for a new task, ⌘F to search the board and ⌘R to refresh. ⌘W closes the window and keeps work running. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
            }.padding(.horizontal, 14).frame(height: 64)
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    projectFilter(nil)
                    let all = visiblePage == .board && model.workspaceProjectID.isEmpty
                    Button { model.filterWorkspace("", needsAttention: true) } label: {
                        navLabel("Needs you", "tray", selected: all && model.ticketFilters.needsAttention,
                                 count: model.workspaceIndex.attentionCounts[""] ?? 0)
                    }.buttonStyle(.plain).disabled(offline)
                    projectSelector
                    section(model.visibleProjectID.isEmpty ? "Workspace" : "This project")
                    projectRoutes
                    section("Manage")
                    destination(.presets)
                    destination(.providers)
                    Button { settings = true } label: {
                        navLabel("Settings", "slider.horizontal.3", selected: settings)
                    }.buttonStyle(.plain)
                }.padding(.horizontal, 10).padding(.bottom, 12)
            }
            HStack(spacing: 8) {
                if model.busy || (model.showingRefresh && !offline) {
                    ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                } else {
                    Circle().fill(statusColor).frame(width: 8, height: 8).accessibilityHidden(true)
                }
                Button { openDestination(.overview) } label: {
                    Text(verbatim: workspace.serviceLabel).font(.callout.weight(.medium))
                        .fixedSize(horizontal: false, vertical: true).frame(minHeight: studio.row)
                }.buttonStyle(.plain).help("Service status and recovery")
                Spacer(minLength: 0)
                Button { send(.refresh) } label: {
                    Image(systemName: "arrow.clockwise").frame(width: studio.row, height: studio.row)
                }.buttonStyle(.plain).desktopIcon("Refresh", help: "Refresh (⌘R)").disabled(workspace.busy)
            }.padding(.horizontal, 16).padding(.vertical, 8)
        }
        .foregroundColor(studio.colors.navText).background(studio.colors.nav)
        .disabled(model.busy)
        .sheet(isPresented: $settings, onDismiss: finishDismissal) { preferences.desktopDialog() }
    }

    @ViewBuilder private var projectSelector: some View {
        Button { showProjects.toggle() } label: {
            HStack(spacing: 10) {
                Image(systemName: "folder").frame(width: 18)
                Text("Projects")
                Spacer()
                Image(systemName: showProjects ? "chevron.down" : "chevron.right").font(.caption)
            }.padding(.horizontal, 10).frame(minHeight: studio.row).contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityValue(showProjects ? "Expanded" : "Collapsed")
        if showProjects {
            ForEach(model.state["projects"].items, id: \.id) { project in
                projectFilter(project)
            }
            Button { model.addProject() } label: {
                navLabel("Add project", "plus")
            }.buttonStyle(.plain).disabled(offline || model.addProjectRequest != nil)
        } else if let project = model.state["projects"].items.first(where: { $0.id == model.visibleProjectID }) {
            projectFilter(project)
        }
    }

    @ViewBuilder private var projectRoutes: some View {
        if !model.visibleProjectID.isEmpty {
            destination(.board)
            if model.selectedTask != nil && model.visibleProjectID == model.projectID {
                destination(.inbox)
            }
        }
        destination(.sessions)
        if !model.visibleProjectID.isEmpty { destination(.ledger) }
        destination(.automation)
        destination(.history)
        if !model.visibleProjectID.isEmpty { destination(.projects) }
    }

    private func navLabel(_ title: String, _ icon: String, selected: Bool = false, count: Int = 0) -> some View {
        HStack(spacing: 10) {
            Image(systemName: icon).frame(width: 18)
            Text(verbatim: title).lineLimit(2).truncationMode(.middle)
            Spacer(minLength: 0)
            if count > 0 {
                Text("\(count)").font(.caption.bold()).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(studio.colors.heading.opacity(0.12), in: Capsule()).help("Needs your attention")
            }
        }
        .foregroundColor(selected || studio.increased ? studio.colors.heading : studio.colors.navText)
        .font(selected ? .body.weight(.semibold) : .body)
        .padding(.horizontal, 10).frame(minHeight: studio.row)
        .background(selected ? studio.colors.active : .clear, in: RoundedRectangle(cornerRadius: 9))
        .contentShape(Rectangle()).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var statusColor: Color {
        switch workspace.status?.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }

    private var preferences: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Settings").font(studio.title)
                Spacer()
                Button("Done") { settings = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: studio.inset) {
                    Text("Preferences for this Mac. Change how a project works in Project settings.")
                        .foregroundColor(studio.muted)
                    WorkspaceFolderControls(workspace: workspace, desktop: model, send: dismissAndSend).studioCard()
                    VStack(alignment: .leading, spacing: studio.gap) {
                        HStack {
                            Text("Appearance").font(.title2.bold())
                            Spacer()
                            Picker("Appearance", selection: $appearance) {
                                Text("System").tag("system")
                                Text("Light").tag("light")
                                Text("Dark").tag("dark")
                            }.labelsHidden().pickerStyle(.segmented).frame(width: 244)
                        }
                        HStack(spacing: 12) {
                            ForEach(StudioPalette.allCases, id: \.self) { option in
                                paletteButton(option)
                            }
                        }
                    }.studioCard()
                    HStack(alignment: .top, spacing: studio.gap) {
                        preferenceControls.studioCard()
                        manage.studioCard()
                    }
                    AppIconPicker(selection: $appIcon).studioCard()
                }.padding(2)
            }
        }.padding(20).frame(width: 716, height: 450)
    }

    private func paletteButton(_ option: StudioPalette) -> some View {
        let colors = option.colors(dark: colorScheme == .dark)
        let selected = option == palette
        return Button { palette = option } label: {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    colors.nav.frame(width: 40)
                    VStack(spacing: 6) {
                        HStack {
                            colors.text.frame(width: 40, height: 4)
                            Spacer()
                            colors.accent.frame(width: 32, height: 12).cornerRadius(3)
                        }
                        HStack {
                            colors.soft.cornerRadius(4)
                            colors.paper.cornerRadius(4).overlay(RoundedRectangle(cornerRadius: 4).stroke(colors.stroke))
                        }
                    }.padding(8)
                }.frame(height: 70).background(colors.canvas).cornerRadius(6)
                HStack {
                    Text(option.rawValue).font(.headline)
                    Spacer()
                    if selected { Image(systemName: "checkmark").foregroundColor(studio.colors.accent) }
                }.padding(.horizontal, 4)
            }.padding(8).overlay(RoundedRectangle(cornerRadius: 10)
                .stroke(selected ? studio.colors.accent : studio.border, lineWidth: selected ? 2 : 1))
            .contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var preferenceControls: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Spacing").font(.headline)
            Picker("Spacing", selection: $spacing) {
                Text("Comfortable").tag("comfortable")
                Text("Compact").tag("compact")
            }.labelsHidden().pickerStyle(.segmented)
            Divider()
            Label("Notifications", systemImage: "bell").font(.headline)
            if workspace.notificationsDenied {
                Text("Allow AgentPane alerts in macOS Notifications.").font(.callout)
                Button("Notification settings…") { settings = false; send(.notificationSettings) }
            }
            if !workspace.notificationsDenied || workspace.notificationsEnabled {
                Button(workspace.notificationsEnabled ? "Disable notifications" : "Enable notifications…") {
                    settings = false
                    send(.notifications)
                }.desktopAction(.secondary).disabled(workspace.path.isEmpty)
            }
        }
    }

    private var manage: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Manage").font(.headline)
            ForEach([DesktopPage.projects, .providers, .overview, .diagnostics], id: \.self) { page in
                Button {
                    settings = false
                    openDestination(page)
                } label: {
                    HStack {
                        Image(systemName: page.symbol).foregroundColor(studio.colors.accent)
                            .frame(width: 32, height: 32).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
                        Text(page.label).fontWeight(.medium)
                        Spacer()
                        Image(systemName: "chevron.right")
                    }.frame(minHeight: studio.row).contentShape(Rectangle())
                }.buttonStyle(.plain).disabled(!canOpen(page) || (page == .projects && model.visibleProjectID.isEmpty))
            }
            Divider()
            Text(verbatim: workspace.serviceLabel).font(.headline)
            Text("Closing this window keeps work running. Stop service leaves the app open. Quit stops both.")
                .font(.callout).foregroundColor(studio.muted)
            Text(verbatim: workspace.path).font(.caption).textSelection(.enabled).foregroundColor(studio.muted)
            if let status = workspace.status {
                serviceControls(status)
                    .disabled(workspace.busy || workspace.settingUp || model.confirmation != nil)
            }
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
        Text(title.uppercased()).font(.caption.bold()).tracking(1.3).foregroundColor(studio.colors.navText)
            .padding(.leading, 10).padding(.top, 17).padding(.bottom, 4)
    }

    private var workspaceLinks: some View {
        HStack {
            Button("Overview") { settings = false; openDestination(.overview) }
            Button("Diagnostics") { settings = false; openDestination(.diagnostics) }
                .help("Open recovery steps")
        }
    }

    private func canOpen(_ page: DesktopPage) -> Bool {
        !offline || page == .overview || page == .diagnostics
    }

    private func openDestination(_ page: DesktopPage) {
        guard canOpen(page), !model.busy, workspace.shutdown == nil else { return }
        if offline {
            offlinePage = page
        } else if page == .sessions && !model.ticketHasEdits {
            showSessions()
        } else if page != visiblePage {
            if page == .board { model.filterWorkspace(model.visibleProjectID) }
            else if page == .inbox && model.watchingTask { model.goBack() }
            else if page == .inbox, let ticket = model.selectedTask {
                model.openOverview(.inbox, revision: model.state["revision"].text, project: ticket.project.id, task: ticket.id)
            } else if page == .projects { model.openProjectSetup() }
            else if page == .ledger {
                model.openOverview(.ledger, revision: model.state["revision"].text, project: model.visibleProjectID)
            } else if model.page == .board && model.visibleProjectID.isEmpty && !model.projectID.isEmpty {
                model.openOverview(page, revision: model.state["revision"].text, project: "")
            } else { model.navigate(page) }
        }
    }

    private func destination(_ page: DesktopPage) -> some View {
        Button { openDestination(page) } label: {
            navLabel(page == .inbox ? model.task["title"].text : page.label, page.symbol, selected: visiblePage == page)
        }.buttonStyle(.plain).disabled(!canOpen(page))
    }

    private func showSessions() {
        let onSessions = model.page == .sessions
        guard model.confirmation == nil, !onSessions || model.target.isNull else { return }
        guard !model.watchInvalidated else {
            model.showError("This session changed. Its output is read-only. Choose a current session to watch.")
            return
        }
        let project = model.visibleProjectID
        let revision = model.state["revision"].text
        let session: J
        if !model.sessionID.isEmpty {
            session = model.state.row("active_sessions", model.sessionID)
        } else {
            let ticket = model.workspaceIndex.tickets.first {
                !project.isEmpty && $0.project.id == project && $0.id == model.taskID
            }
            let running = ticket?.sessions.filter { $0["status"] == "running" && $0["task_id"].text == model.taskID } ?? []
            guard running.count == 1, let only = running.first else {
                if !onSessions {
                    model.openOverview(.sessions, revision: revision, project: project, task: ticket?.id ?? "")
                }
                return
            }
            session = only
        }
        let agent = SessionScope(model).agent(session)
        let watch = model.preparationWatch(session, projectID: project)
        guard agent.live, agent.project.id == project, agent.ownerTaskID == model.taskID,
              model.requestedWatch == nil || model.requestedWatch == watch else {
            let selected = model.sessionID
            let task = model.taskID
            guard !selected.isEmpty, model.target.isNull, model.requestedWatch == nil,
                  model.projectID == project, session.isNull || (agent.project.id == project && agent.ownerTaskID == task) else {
                model.showError("This session can’t be verified for the current selection. Refresh and check the project and task.")
                return
            }
            if !onSessions {
                // Keep the recording selected even when it has no active session row.
                model.navigate(.sessions)
                guard model.page == .sessions, model.projectID == project, model.taskID == task,
                      model.sessionID == selected, model.target.isNull, model.terminalOwner.isEmpty,
                      !model.watchInvalidated, model.requestedWatch == nil, !offline else { return }
                model.sessionTab = 1
            }
            model.showError("Live Watch is unavailable for this session. Saved output is read-only. Choose All agents to select another session.")
            return
        }
        if onSessions && model.sessionID == session.id {
            guard model.sessionTab != 0, model.canDiscardEdits() else { return }
        } else {
            model.openOverview(.sessions, revision: revision, project: project, task: agent.ownerTaskID, session: session.id)
        }
        let live = model.state.row("active_sessions", session.id)
        guard live == session, model.preparationWatch(live, projectID: project) == watch,
              model.page == .sessions, model.projectID == project, model.taskID == agent.ownerTaskID,
              model.sessionID == session.id, model.target.isNull, model.terminalOwner.isEmpty,
              !model.watchInvalidated, !offline, model.state["revision"].text == revision else { return }
        model.sessionTab = 0
        model.requestedWatch = watch
    }

    private func projectFilter(_ project: J?) -> some View {
        let id = project?.id ?? ""
        let selected = id.isEmpty ? visiblePage == .board && model.workspaceProjectID.isEmpty &&
            !model.ticketFilters.needsAttention : id == model.visibleProjectID
        let icon = project == nil ? "house" : model.workspaceIndex.runningProjects.contains(id) ? "play.circle" : "folder"
        return Button { model.filterWorkspace(id) } label: {
            navLabel(project?["display_name"].text ?? "Home", icon,
                     selected: selected, count: id.isEmpty ? 0 : model.workspaceIndex.attentionCounts[id] ?? 0)
        }.buttonStyle(.plain).help(project?["repository_path"].text ?? "Show all projects").disabled(offline)
    }

    private var backButton: some View {
        Button { model.goBack() } label: {
            Label("Back", systemImage: "arrow.left")
        }.desktopAction(.navigation).keyboardShortcut("[")
            .accessibilityLabel(model.backLabel).help(model.backLabel)
    }

    private var selection: some View {
        let project = model.state.row("projects", model.visibleProjectID)
        let inTask = model.page == .inbox || model.watchingTask
        let chooseProject = ![.ledger, .presets, .board, .providers, .projects].contains(model.page) &&
            !inTask && !model.composingTask && model.addProjectRequest == nil
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                if model.page == .board {
                    if project.isNull { Text(model.ticketFilters.needsAttention ? "Needs you" : "All projects").fontWeight(.semibold) }
                    else {
                        Button("All projects") { model.filterWorkspace("") }.desktopAction(.navigation)
                        Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        Text(verbatim: project["display_name"].text).fontWeight(.semibold)
                    }
                } else {
                    if model.returnPage != nil { backButton }
                    if !chooseProject && !project.isNull && model.addProjectRequest == nil && !model.composingTask {
                        Button {
                            model.openOverview(.board, revision: model.state["revision"].text, project: project.id)
                        } label: {
                            Text(verbatim: project["display_name"].text)
                        }.desktopAction(.navigation).help("Open project board")
                        Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        if model.watchingTask {
                            Button { model.goBack() } label: {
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
                            Image(systemName: "doc.on.doc").frame(width: studio.row, height: studio.row).contentShape(Rectangle())
                        }.buttonStyle(.plain).desktopIcon("Copy task ID", help: "Copy " + model.taskID)
                    }
                }
                Spacer(minLength: 4)
                if model.page == .diagnostics {
                    Button("Workspace recovery…") { recoverySheet = true }
                }
                if !project.isNull && ![.projects, .tickets, .providers].contains(model.page) {
                    Button {
                        model.openOverview(.projects, revision: model.state["revision"].text, project: project.id)
                    } label: {
                        Image(systemName: "slider.horizontal.3").frame(width: studio.row, height: studio.row).contentShape(Rectangle())
                    }.buttonStyle(.plain).desktopIcon("Project settings")
                }
                if !offline && !model.composingTask && model.addProjectRequest == nil {
                    StudioBadge("Online", .success).fixedSize()
                    taskAction(project).fixedSize()
                }
            }.frame(minHeight: 32)
            if chooseProject { scopePickers }
        }.lineLimit(1).truncationMode(.middle)
            .padding(.horizontal, 20).padding(.vertical, 10)
            .background(studio.colors.canvas)
    }

    @ViewBuilder private func taskAction(_ project: J) -> some View {
        if model.canCreateHere {
            Button { model.newTicket() } label: { Label("New task", systemImage: "plus") }
                .keyboardShortcut("n").desktopAction(.primary)
                .disabled(model.newTicketBlock != nil)
                .help(model.newTicketBlock ?? "New task (⌘N)")
        } else if !project.isNull && !project["archived"].flag && model.page != .projects {
            Button { model.openProjectSetup() } label: { Label("Finish setup", systemImage: "slider.horizontal.3") }
                .keyboardShortcut("n").desktopAction(.primary)
        }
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
                Text(model.page == .history ? "All projects" : "Choose a project").tag("")
                ForEach(model.state["projects"].items, id: \.id) { project in
                    Text(verbatim: project["display_name"].text).tag(project.id)
                }
            }.frame(maxWidth: 300)
            if [.decisions, .sessions, .history, .automation, .diagnostics].contains(model.page) {
                Picker("Task", selection: model.guardedSelection($model.taskID)) {
                    Text(model.page == .history ? "All tasks" : "No task selected").tag("")
                    ForEach(model.state["tasks"].items.filter {
                        model.projectID.isEmpty || $0["project_id"].text == model.projectID
                    }, id: \.id) { task in
                        Text(verbatim: task["title"].text + (task["archived"].flag ? " (archived)" : "")).tag(task.id)
                    }
                }.frame(maxWidth: 360)
            }
        }.disabled(model.ticketHasEdits)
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
        case .tickets: TicketsView.init(model: model)
        case .decisions: DecisionsView.init(model: model)
        case .sessions: SessionsView.init(model: model)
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
                Image(systemName: "info.circle").foregroundColor(studio.colors.warning)
                ScrollView {
                    Text(verbatim: message).font(.callout).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }.frame(height: message.count > 100 || message.contains("\n") ? 48 : 20)
                if dismiss { Button("Dismiss") { model.showError("") }.desktopAction(.navigation) }
            }.padding(10).background(studio.colors.warningFill)
            Divider()
        }
    }

    private func recovery(_ record: SavedMutation) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Request unconfirmed · " + record.title, systemImage: "exclamationmark.triangle").font(.headline)
            StudioDisclosure("Details") {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if !record.projectID.isEmpty { Text(verbatim: "Project " + record.projectID) }
                        if !record.taskID.isEmpty { Text(verbatim: "Task " + record.taskID) }
                        if !record.operationID.isEmpty { Text(verbatim: record.operationID) }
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
                if !offline && model.canRecover {
                    Button(recoveryTitle(record.recovery)) {
                        model.reviewRecovery()
                    }
                }
                Spacer()
                if !offline && model.storageAvailable {
                    Button("Remove saved request…") {
                        model.reviewRemoval()
                    }
                }
            }.controlSize(.small)
        }
        .font(.callout).padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(studio.colors.warningFill)
    }

    private func recoveryTitle(_ recovery: DesktopRecovery) -> String {
        switch recovery {
        case .provider: return "Reconcile provider checks…"
        case .resend: return "Resend saved request…"
        case .inspect: return "Review"
        }
    }

    private func confirmation(_ review: DesktopConfirmation) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(verbatim: review.presentation?.heading ?? review.title).font(.title2.bold())
                .fixedSize(horizontal: false, vertical: true)
            if let usage = review.presentation?.usage {
                StudioBadge(usage, .pending)
            }
            if review.authorizesTaskAccess {
                Label("Review the folder, agents and checks below. Only allow commands you trust.", systemImage: "lock.open")
                    .font(.callout).fixedSize(horizontal: false, vertical: true)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if review.presentation?.explainTrip == true {
                        TripExplanation()
                    }
                    Text(verbatim: review.detail).lineLimit(nil)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    if let hint = review.presentation {
                        ForEach(hint.points.indices, id: \.self) { index in
                            let point = hint.points[index]
                            Divider()
                            HStack(alignment: .top, spacing: 12) {
                                Image(systemName: point.symbol).foregroundColor(studio.colors.accent)
                                    .frame(width: studio.row, height: studio.row)
                                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 10))
                                VStack(alignment: .leading, spacing: 4) {
                                    Text(verbatim: point.title).font(.headline)
                                    Text(verbatim: point.detail).foregroundColor(studio.muted)
                                }.fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                            }
                        }
                    }
                    if let roster = review.presentation?.roster, !roster.isEmpty {
                        StudioDisclosure("Roles and assignments") {
                            Text(verbatim: roster).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    if !review.technicalDetail.isEmpty {
                        StudioDisclosure("Technical details") {
                            Text(verbatim: review.technicalDetail).font(.caption).textSelection(.enabled)
                            CopyReviewText(title: "Copy technical details", text: review.technicalDetail)
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: review.presentation == nil ? 300 : 248)
            Divider()
            HStack {
                Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.cancelAction).desktopAction(.secondary)
                Spacer()
                Button(review.presentation?.button ?? review.title) {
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
