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
            VStack(alignment: .leading, spacing: studio.gap) {
                Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: explanation).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                if explainTrip { ScrollView { TripExplanation() }.frame(maxHeight: 270) }
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
            }.foregroundColor(studio.colors.text).padding(studio.inset).frame(width: explainTrip ? 480 : 320).desktopDialog()
        }
    }
}

@MainActor
struct DesktopFormNotice: View {
    @Environment(\.studio) private var studio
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
        }.font(studio.secondary).fixedSize(horizontal: false, vertical: true)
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
        case .chat: return "bubble.left.and.bubble.right"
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
        // The window owns its minimum size. Wrapped page content must not raise its fitting height.
        GeometryReader { bounds in
            StudioWorkspace(model: model, workspace: workspace, send: send, width: bounds.size.width)
                .frame(width: bounds.size.width, height: bounds.size.height, alignment: .topLeading)
        }.studioRoot().sessionPreferences(model.preferences)
    }
}

@MainActor
private struct StudioWorkspace: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void
    let width: CGFloat
    @Environment(\.studio) private var studio
    @State private var sidebar = false
    @State private var railHidden = false
    @State private var showProjects = false
    @State private var recoverySheet = false
    @State private var afterDismissal: (WorkspaceAction, ServiceStatus)?
    @State private var offlinePage: DesktopPage?
    @State private var offlineSettings: FocusSettingsSection?
    @State private var targetReview: DesktopBinding?
    @State private var noticeHeight: CGFloat = 0
    @MacSetting("workspaceAppearance") private var appearance = "system"

    private var offline: Bool { model.readOnly || model.state.isNull || workspace.observed != .running }
    private var visiblePage: DesktopPage { offline ? offlinePage ?? model.page : model.page }

    // Pages keep the window's minimum content width beside the rail.
    private var railFits: Bool {
        studio.reading != nil && !sidebar && model.workspaceSetup == nil && width - FocusDestinations.railWidth(studio) >= 968
    }

    var body: some View {
        let showsRail = railFits && !railHidden
        VStack(spacing: 0) {
            FocusNavigation(model: model, workspace: workspace, offline: offline, targetReview: $targetReview, showSettings: showSettings,
                            refresh: { send(.refresh) }, sidebar: $sidebar, showsTabs: !showsRail,
                            railHidden: railFits ? $railHidden : nil)
                .disabled(model.workspaceSetup != nil && !offline)
            Divider()
            if !offline && model.canStopTargetReview {
                Button("Stop target comparison or verification") { model.stopTargetReview() }
                    .desktopAction(.secondary).padding(.vertical, 6)
            }
            if !offline && model.busy && targetReview == nil && model.terminalOwner.isEmpty && model.workspaceSetup == nil {
                TargetReviewEntry(model: model, task: model.task)
            }
            notices
            HStack(spacing: 0) {
                if sidebar && model.workspaceSetup == nil {
                    navigation.frame(width: 208)
                    Divider()
                }
                if showsRail {
                    FocusDestinations(model: model, workspace: workspace, offline: offline, layout: .rail)
                        .frame(width: FocusDestinations.railWidth(studio))
                    Divider()
                }
                pageContent
            }
            .onChange(of: model.preparationRoute) { route in
                if targetReview != route { targetReview = nil }
            }
            .onChange(of: offline) { if $0 { targetReview = nil } }
            .onChange(of: model.workspaceSetup != nil) { if $0 { targetReview = nil } }
            .onChange(of: model.terminalOwner) { if !$0.isEmpty { targetReview = nil } }
            .onChange(of: model.task["archived"]) { if $0.flag { targetReview = nil } }
        }
        .environment(\.openTargetReview, { targetReview = model.preparationRoute })
        .background(InitialDialogFocus().frame(width: 0, height: 0))
        .disabled(workspace.shutdown != nil)
        .onAppear { model.preferences.applyMode() }
        .onChange(of: offline) { disconnected in
            guard !disconnected else { return }
            offlinePage = nil
            offlineSettings = nil
            if let key = workspace.openSessionsAfterRefresh {
                workspace.openSessionsAfterRefresh = nil
                if key == model.identity?.instanceKey {
                    model.openOverview(.sessions, revision: model.state["revision"].text, project: "")
                }
            }
        }
        .onChange(of: workspace.path) { _ in
            offlinePage = nil
            offlineSettings = nil
        }
        .onChange(of: appearance) { _ in model.preferences.applyMode() }
        .onChange(of: studio.reading) { _ in model.preferences.applyMode() }
        // A Watch pane confirms its own request in place.
        .sheet(item: Binding(get: { model.confirmation?.pane == nil ? model.confirmation : nil },
                             set: { if $0 == nil, model.confirmation?.pane == nil { model.cancelConfirmation() } })) { review in
            if review.endsTask {
                EndConfirmation(model: model, review: review).desktopDialog()
            } else {
                confirmation(review).desktopDialog()
            }
        }
        .sheet(isPresented: $recoverySheet, onDismiss: finishDismissal) {
            VStack {
                WorkspaceRecovery(model: workspace, desktop: model, send: dismissAndSend)
                Button("Close") { recoverySheet = false }.keyboardShortcut(.cancelAction).padding(studio.inset)
            }
            .frame(minWidth: 500, idealWidth: 620, maxWidth: 900, minHeight: 320, idealHeight: 450, maxHeight: 850)
            .desktopDialog()
        }
        .sheet(item: $workspace.folderReview, onDismiss: presentDeletionReview) { session in
            StartFreshReview(session: session).desktopDialog().interactiveDismissDisabled()
        }
    }

    private func showSettings() {
        if offline {
            offlinePage = .overview
            offlineSettings = .general
        } else {
            model.openSettings(.general)
        }
    }

    private var notices: some View {
        ScrollView {
            VStack(spacing: 0) {
                workspaceNotices
                connectionNotices
                requestNotices
                if !offline && !model.state["chat"].isNull { chatNotices }
                if let run = model.preparation, !(run.projectSetup && model.page == .projects && model.projectID == run.projectID) {
                    TaskPreparationBanner(model: model, run: run)
                    Divider()
                }
            }
            .frame(maxWidth: .infinity)
            // A preference sent from inside the scroll view can leave it at zero height, so the content reports directly.
            .background(GeometryReader { proxy in
                Color.clear
                    .onAppear { noticeHeight = proxy.size.height }
                    .onChange(of: proxy.size.height) { noticeHeight = $0 }
            })
        }
        .frame(height: min(noticeHeight, 178))
    }

    @ViewBuilder private var chatNotices: some View {
        let chat = model.state["chat"]
        let active = chat["rows"].items.filter { $0["state"] != "closed" }
        let limited = active.contains { $0["limited"].flag && ChatTarget($0) != model.chatTarget }
        let shared = nearChatLimit(chat["used_bytes"], chat["total_bytes"])
        let individual = active.contains { nearChatLimit($0["used_bytes"], chat["per_chat_bytes"]) }
        if limited || shared || individual || chat["full"].flag {
            HStack {
                VStack(alignment: .leading) {
                    if limited { Text("An open or unverified chat may change task files and shared Git data.") }
                    if chat["full"].flag {
                        Text("Recording stopped across all chats. Live output can continue.")
                    } else if shared {
                        Text("Recordings use at least 80% of shared storage. Recording stops at the limit.")
                    }
                    if individual { Text("A chat recording is at least 80% full. New output replaces the oldest at the limit.") }
                }
                Spacer()
                if model.page != .overview || model.settingsSection != .chats {
                    Button("Manage recordings") { model.openSettings(.chats) }
                        .disabled(model.busy || !model.terminalOwner.isEmpty || model.confirmation != nil ||
                                  workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil)
                }
            }.padding(studio.gap).background(studio.colors.warningFill)
        }
    }

    @ViewBuilder private var connectionNotices: some View {
        if offline {
            HStack {
                WorkspaceHeader(model: workspace, send: send)
                workspaceLinks.padding(.trailing, studio.inset)
            }.disabled(model.busy)
            Divider()
        }
        if workspace.notificationsDenied {
            HStack {
                Text("Notifications are off in macOS. Allow Argus Prime alerts, then check Settings.")
                Spacer()
                Button("Notification settings") { send(.notificationSettings) }
            }.padding(studio.gap)
            Divider()
        }
        if let status = workspace.status, status.needsUpdate && status.observed == .running {
            notice("This app and the installed service differ. When work is idle, choose Stop service in the Argus Prime menu, then Update service.")
        }
        if model.workspaceIndex.restoreHeld {
            HStack {
                Text("Work is on hold after a restore. Review the required checks before restarting.")
                Spacer()
                Button("Recovery steps") { openDestination(.diagnostics) }
            }.padding(studio.gap).background(studio.colors.warningFill)
        }
        if model.readOnly && model.hasOpenWork {
            HStack {
                Text(model.draftDetached
                    ? "These edits are from an earlier connection. Copy them before leaving."
                    : "Your edits are read-only until the workspace refreshes.")
                Spacer()
                if offlinePage != nil {
                    Button("Show edits") {
                        offlinePage = nil
                        offlineSettings = nil
                    }
                }
                Button("Discard unsaved work…") { model.reviewDiscard() }
            }.padding(studio.gap)
            Divider()
        }
        if model.reconnecting {
            notice("Reconnecting… You can read your work while Argus Prime checks for changes.")
        } else if let error = model.problem {
            notice(error.localizedDescription)
        } else if let problem = workspace.problem {
            notice(problem.localizedDescription)
        }
    }

    @ViewBuilder private var requestNotices: some View {
        if model.hasOlderJournal {
            notice(DesktopError.olderJournal.localizedDescription)
        } else if !offline && (!model.storageAvailable || !model.formsAvailable) {
            notice("Argus Prime can’t verify local requests or drafts. Check storage on this Mac and refresh.")
        }
        if !model.message.isEmpty { notice(model.message, dismiss: true) }
        if let pending = model.pending {
            if model.busy {
                notice("Request in progress · " + pending.title)
                if let stop = model.activeDeliveryStop, !offline {
                    DeliveryStopControls(model: model, stop: stop).padding(.horizontal, studio.inset)
                }
            } else {
                recovery(pending)
            }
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
            }.padding(studio.gap).background(studio.colors.warningFill)
        }
    }

    private func dismissAndSend(_ action: WorkspaceAction) {
        guard case .folders = action, let status = workspace.status else { send(action); return }
        afterDismissal = (action, status)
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
        let reviewing = !offline && targetReview == model.preparationRoute
        return ZStack {
            VStack(spacing: 0) {
                if let draft = model.workspaceSetup {
                    WorkspaceSetupEditor(model: model, draft: draft).id(ObjectIdentifier(draft))
                } else {
                    if !model.state.isNull && model.queueFocus == nil && ![.overview, .providers, .presets, .chat].contains(model.page) {
                        selection
                        Divider()
                    }
                    if !overlay || keepPage { content.frame(maxWidth: .infinity, maxHeight: .infinity) }
                }
            }
            .disabled(!model.canTypeInTicket || offline || reviewing)
            .opacity(overlay || reviewing ? 0 : 1).accessibilityHidden(overlay || reviewing)
            .allowsHitTesting(!overlay && !reviewing)
            if reviewing {
                TargetReviewPage(model: model) { targetReview = nil }
            }
            if overlay {
                if let offlineSettings {
                    FocusSettings(model: model, workspace: workspace, send: send, section: offlineSettings, offline: true,
                                  choose: { self.offlineSettings = $0 }, recovery: { openDestination(.diagnostics) })
                } else if visiblePage == .diagnostics {
                    WorkspaceRecovery(model: workspace, desktop: model, send: send)
                } else {
                    WorkspaceView(model: workspace, desktop: model, send: send, showRecovery: { offlinePage = .diagnostics })
                }
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(studio.colors.canvas)
    }

    private var navigation: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: studio.gap) {
                HStack(spacing: studio.rowGap) {
                    StudioArtwork(artwork: .scope, size: 28)
                    Text("Argus Prime").font(.title3.bold()).foregroundColor(studio.colors.heading)
                }
                Spacer(minLength: 0)
                DesktopHelp("Keyboard shortcuts", "Press ⌘N for a new task, ⌘F to search the board and ⌘R to refresh. ⌘W closes the window and keeps work running. ⌘1 reopens it. Quit stops the app and service.", explainTrip: true)
            }.padding(.horizontal, studio.gap).frame(minHeight: studio.metrics.navigationHeight)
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
                    Button(action: showSettings) {
                        navLabel("Settings", "slider.horizontal.3", selected: visiblePage == .overview)
                    }.buttonStyle(.plain)
                }.padding(.horizontal, studio.gap).padding(.bottom, studio.inset)
            }
            HStack(spacing: studio.gap) {
                if model.busy || (model.showingRefresh && !offline) {
                    ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                } else {
                    Circle().fill(statusColor).frame(width: 8, height: 8).accessibilityHidden(true)
                }
                Button { openDestination(.overview) } label: {
                    Text(verbatim: workspace.serviceLabel).font(studio.secondary.weight(.medium))
                        .fixedSize(horizontal: false, vertical: true).frame(minHeight: studio.row)
                }.buttonStyle(.plain).help("Service status and recovery")
                Spacer(minLength: 0)
                Button { send(.refresh) } label: {
                    Image(systemName: "arrow.clockwise").frame(width: studio.row, height: studio.row)
                }.buttonStyle(.plain).desktopIcon("Refresh", help: "Refresh (⌘R)").disabled(workspace.busy)
            }.padding(.horizontal, studio.inset).padding(.vertical, studio.rowGap)
        }
        .foregroundColor(studio.colors.navText).background(studio.colors.nav)
        .disabled(model.busy)
    }

    @ViewBuilder private var projectSelector: some View {
        Button { showProjects.toggle() } label: {
            HStack(spacing: studio.gap) {
                Image(systemName: "folder").frame(width: 18)
                Text("Projects")
                Spacer()
                Image(systemName: showProjects ? "chevron.down" : "chevron.right").font(.caption)
            }.padding(.horizontal, studio.gap).frame(minHeight: studio.row).contentShape(Rectangle())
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
        HStack(spacing: studio.gap) {
            Image(systemName: icon).frame(width: 18)
            Text(verbatim: title).lineLimit(2).truncationMode(.middle)
            Spacer(minLength: 0)
            if count > 0 {
                Text("\(count)").font(.caption.bold()).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(studio.colors.heading.opacity(0.12), in: Capsule()).help("Needs your attention")
            }
        }
        .foregroundColor(selected || studio.increased ? studio.colors.heading : studio.colors.navText)
        .font(studio.body.weight(selected ? .semibold : .regular))
        .padding(.horizontal, studio.gap).frame(minHeight: studio.row)
        .background(selected ? studio.colors.active : .clear, in: RoundedRectangle(cornerRadius: studio.radius))
        .contentShape(Rectangle()).accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var statusColor: Color {
        switch workspace.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }

    private func section(_ title: String) -> some View {
        Text(title.uppercased()).font(.caption.bold()).tracking(1.3).foregroundColor(studio.colors.navText)
            .padding(.leading, studio.gap).padding(.top, studio.inset).padding(.bottom, studio.rowGap)
    }

    private var workspaceLinks: some View {
        HStack {
            Button("Overview") { openDestination(.overview) }
            Button("Diagnostics") { openDestination(.diagnostics) }
                .help("Open recovery steps")
        }
    }

    private func canOpen(_ page: DesktopPage) -> Bool {
        !offline || page == .overview || page == .diagnostics
    }

    private func openDestination(_ page: DesktopPage) {
        guard canOpen(page), !model.busy, workspace.shutdown == nil else { return }
        if offline {
            offlineSettings = nil
            offlinePage = page
        } else if page == .overview {
            model.openSettings(.service)
        } else if page == .sessions && !model.ticketHasEdits {
            showSessions()
        } else if page != visiblePage || (page == .inbox && model.queueFocus != nil) {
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

    private var selection: some View {
        let project = model.state.row("projects", model.visibleProjectID)
        let inTask = model.page == .inbox || model.watchingTask
        let chooseProject = ![.ledger, .presets, .board, .providers, .projects].contains(model.page) &&
            !inTask && !model.composingTask && model.addProjectRequest == nil
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                TaskSections(model: model)
                    .disabled(workspace.busy || workspace.folderReview != nil || workspace.pendingDeletionReview != nil)
                Divider().frame(height: 18)
                if model.page == .board {
                    if project.isNull { Text(model.ticketFilters.needsAttention ? "Needs you" : "All projects").fontWeight(.semibold) }
                    else {
                        Button("All projects") { model.filterWorkspace("", section: model.ticketFilters.taskList) }.desktopAction(.navigation)
                        Image(systemName: "chevron.right").font(.caption).foregroundColor(.secondary)
                        Text(verbatim: project["display_name"].text).fontWeight(.semibold)
                    }
                } else {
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
                    Text(verbatim: pageTitle).font(studio.heading(studio.body.weight(.semibold))).accessibilityAddTraits(.isHeader)
                    if inTask && !model.taskID.isEmpty {
                        Button {
                            model.preferences.copy(model.taskID)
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
                    }.buttonStyle(.plain).desktopIcon("Project settings").disabled(!model.terminalOwner.isEmpty)
                }
                if model.page == .ledger {
                    Button("Project and task notes") {
                        model.openOverview(.automation, revision: model.state["revision"].text, project: model.projectID)
                    }.disabled(project.isNull)
                } else if model.page == .automation && !project.isNull {
                    Button("Memory ledger") {
                        model.openOverview(.ledger, revision: model.state["revision"].text, project: project.id)
                    }
                } else if model.page == .board && !project.isNull && !model.canCreateHere && !project["archived"].flag {
                    Button("Finish setup") { model.openProjectSetup() }.desktopAction(.secondary)
                }
            }.frame(minHeight: studio.row).disabled(model.editingIdeaID != nil)
            if chooseProject { scopePickers }
        }.lineLimit(1).truncationMode(.middle)
            .padding(.horizontal, studio.inset).padding(.vertical, studio.rowGap)
            .background(studio.colors.canvas)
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
        }.disabled(model.ticketHasEdits || model.busy || model.readOnly || model.confirmation != nil ||
                   !model.terminalOwner.isEmpty || ChangesWindow.editing != nil || workspace.busy ||
                   workspace.folderReview != nil || workspace.pendingDeletionReview != nil)
    }

    private var content: some View {
        let watching = model.watchingTask
        return ZStack {
            // Keep the same task's tab, scroll view and disclosures mounted behind Watch.
            if (model.page == .inbox && model.queueFocus == nil) || watching, let ticket = model.selectedTask {
                InboxDetail(model: model, ticket: ticket)
                    .disabled(watching).opacity(watching ? 0 : 1)
                    .accessibilityHidden(watching).allowsHitTesting(!watching)
            }
            destination
        }
    }

    private var selectedAgentCheck: J? {
        let task = model.task
        guard !task.isNull, !model.project.isNull, task["project_id"].text == model.project.id, !task["archived"].flag,
              model.state.agentCheckTaskIDs.contains(task.id) else { return nil }
        return task
    }

    private func viewAgentCheck(_ check: J) -> some View {
        let origin = model.binding
        return Button("View agent check") {
            guard model.binding == origin, selectedAgentCheck == check else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            model.openOverview(.decisions, revision: origin.revision, project: origin.project, task: origin.task)
        }.desktopAction(.primary)
            .disabled(model.busy || model.readOnly || model.confirmation != nil || !model.terminalOwner.isEmpty ||
                      ChangesWindow.editing != nil || workspace.busy || workspace.folderReview != nil ||
                      workspace.pendingDeletionReview != nil)
    }

    @ViewBuilder private var destination: some View {
        switch model.page {
        case .inbox where model.queueFocus != nil:
            FocusQueue(model: model, connected: !offline && workspace.problem == nil &&
                       workspace.installationIssue == nil && workspace.folderRecovery.isEmpty)
        case .inbox:
            if model.selectedTask == nil {
                VStack {
                    if let check = selectedAgentCheck {
                        Text("This is an agent check for project setup. Agent checks don’t appear on the board.")
                        viewAgentCheck(check)
                    } else {
                        Text("This task is no longer on the board.")
                    }
                    Button("All projects") { model.filterWorkspace("") }
                    Button("View history") { model.navigate(.history) }
                }
            }
        case .board:
            if model.ticketFilters.taskList == .ideas ||
                (model.workspaceProjectID.isEmpty && model.ticketFilters.taskList == .board) { AllProjects(model: model) }
            else { ProjectBoard(model: model) }
        case .ledger: ProjectLedgerView(model: model)
        case .chat: ChatView(model: model, workspace: workspace)
        case .overview, .presets, .providers:
            let section: FocusSettingsSection = model.page == .presets ? .teams : model.page == .providers ? .tools : model.settingsSection
            FocusSettings(model: model, workspace: workspace, send: send, section: section, offline: false,
                          choose: model.openSettings, recovery: { recoverySheet = true })
        case .tickets: TicketsView.init(model: model)
        case .decisions: DecisionsView.init(model: model)
        case .sessions: SessionsView.init(model: model)
        case .projects: ProjectsView.init(model: model)
        case .history: HistoryView.init(model: model)
        case .automation: AutomationView.init(model: model)
        case .diagnostics: DiagnosticsView.init(model: model)
        }
    }

    private func notice(_ message: String, dismiss: Bool = false) -> some View {
        VStack(spacing: 0) {
            HStack(alignment: .top, spacing: studio.gap) {
                Image(systemName: "info.circle").foregroundColor(studio.colors.warning)
                Text(verbatim: message).font(studio.secondary).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if dismiss { Button("Dismiss") { model.showError("") }.desktopAction(.navigation) }
            }.padding(studio.gap).background(studio.colors.warningFill)
            Divider()
        }
    }

    private func recovery(_ record: SavedMutation) -> some View {
        let checked = model.checkedRequest == record.id && model.checkedRevision == model.state["revision"].text
        let restart = model.pending == record ? model.pendingRestart : nil
        return VStack(alignment: .leading, spacing: 6) {
            Label("Request unconfirmed · " + record.title, systemImage: "exclamationmark.triangle").font(.headline)
            StudioDisclosure("Details") {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        if restart == nil {
                            if !record.projectID.isEmpty { Text(verbatim: "Project " + record.projectID) }
                            if !record.taskID.isEmpty { Text(verbatim: "Task " + record.taskID) }
                        }
                        if !record.operationID.isEmpty { Text(verbatim: record.operationID) }
                        if let saved = record.savedAt {
                            Text("Saved on this Mac \(Date(timeIntervalSince1970: TimeInterval(saved)).formatted(date: .abbreviated, time: .shortened))")
                        }
                        Text(verbatim: "Reviewed revision " + record.revision)
                        if let target = record.deliveryInspectionTarget {
                            Text(verbatim: "Attempt · " + target["attempt_id"].text + "\nSnapshot · " + target["snapshot_id"].text)
                        }
                        if let request = record.request, request.resumesReviewCommit, let body = request.body {
                            Text(verbatim: "Task · " + record.taskID + "\nProposal · " + body["preview"].text)
                        }
                        Text(verbatim: record.inspectionDetail)
                    }
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 128)
            }
            if offline {
                Text("This action is saved in the original workspace. Reconnect to check it. Nothing is resent automatically.")
            } else if let restart {
                Text(restart.historical
                     ? "This request belongs to an earlier connection. Check request status reads historical results only."
                     : "Check request status reads the saved resume request without sending it again. Work may already have started.")
            } else if record.identity != model.identity {
                Text("This request belongs to a previous service session. Inspect the current workspace before removing the record.")
            } else if record.request?.isTargetReview == true {
                Text("Choose Inspect task, then Check request status for this target review. A stop request can still leave a result. This request cannot be resent.")
            } else if record.deliveryInspectionTarget != nil {
                Text("Inspect the operation in Changes. Check request status before removing this record. It cannot be resent.")
            } else if record.request?.kind == "set_delivery_repository" {
                Text("Check request status. Inspect the saved pull request repository in Projects before removing this record.")
            } else if record.request?.setsCapacity == true {
                Text("Check request status and review Task limits in Settings. The saved request cannot be resent.")
            } else if record.request?.cleansWorkspace == true {
                Text("Check request status and inspect task storage before removing this record. Cleanup cannot be resent.")
            } else if record.request?.resumesReviewCommit == true {
                Text(checked ? "Workspace checked. Inspect Local review commits before removing this record. The request is still unconfirmed." :
                     "Check request status, then inspect Local review commits on the task. A local commit alone doesn’t confirm this request.")
            } else if checked {
                Text(verbatim: model.resendBlock ?? "Latest workspace checked. Delivery is unconfirmed. Check the affected item to avoid repeating a change.")
            } else {
                Text("Last confirmed step was saving this request locally. Check its status before trying again.")
            }
            HStack {
                if offline || !model.storageAvailable {
                    Button("Check connection") { send(.refresh) }.disabled(workspace.busy)
                    CopyRecoveryDetails(model: workspace, pending: record)
                } else {
                    Button("Check request status") {
                        guard model.pending == record else { return }
                        model.checkRequestStatus()
                    }.accessibilityLabel(Text(verbatim: restart.map {
                        let sessions = $0.sessionIDs.count == 1 ? "1 session" : "\($0.sessionIDs.count) sessions"
                        return "Check request status for \(sessions) without resending"
                    } ?? "Check request status"))
                    if restart == nil, record.recovery == .inspect, record.identity == model.identity,
                       !record.taskID.isEmpty, !record.projectID.isEmpty,
                       model.state.row("tasks", record.taskID)["project_id"].text == record.projectID {
                        Button("Inspect task") {
                            model.openOverview(.inbox, revision: model.state["revision"].text,
                                               project: record.projectID, task: record.taskID)
                        }
                    }
                    if record.request?.kind == "replace_reviewer", record.identity == model.identity,
                       model.page != .decisions || model.taskID != record.taskID || model.projectID != record.projectID {
                        Button("Open Decisions") {
                            model.openOverview(.decisions, revision: model.state["revision"].text,
                                               project: record.projectID, task: record.taskID)
                        }
                    }
                }
                if restart == nil && !offline && model.canRecover {
                    Button(recoveryTitle(record.recovery)) {
                        model.reviewRecovery()
                    }
                }
                Spacer()
                if !offline && model.storageAvailable {
                    Button("Remove saved request…") {
                        guard model.pending == record else { return }
                        model.reviewRemoval()
                    }.accessibilityHint(restart == nil ? "" : "Removes the local record only. Work can still continue.")
                    .disabled(!checked && (record.request?.setsCapacity == true || record.request?.cleansWorkspace == true ||
                        record.request?.resumesReviewCommit == true || record.request?.isTargetReview == true ||
                        record.deliveryInspectionTarget != nil || record.request?.kind == "set_delivery_repository"))
                }
            }.controlSize(.small)
            if let restart {
                Text("Removing the saved request can’t cancel work or prove the service never received it.")
                StudioDisclosure("Session results · \(restart.unresolvedIDs.count) unconfirmed") {
                    RestartRequestResults(status: restart, state: model.state)
                }.id(record.id)
            }
        }
        .font(studio.secondary).padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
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
        VStack(alignment: .leading, spacing: studio.gap) {
            Text(verbatim: review.presentation?.heading ?? review.title).font(studio.title)
                .fixedSize(horizontal: false, vertical: true)
            if let usage = review.presentation?.usage {
                StudioBadge(usage, .pending)
            }
            if review.authorizesTaskAccess {
                Label("Review the folder, agents and checks below. Only allow commands you trust.", systemImage: "lock.open")
                    .font(studio.secondary).fixedSize(horizontal: false, vertical: true)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if review.presentation?.explainTrip == true {
                        TripExplanation()
                    }
                    Text(verbatim: review.detail).lineLimit(nil)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    if let hint = review.presentation {
                        ForEach(hint.points.indices, id: \.self) { index in
                            let point = hint.points[index]
                            Divider()
                            HStack(alignment: .top, spacing: studio.gap) {
                                Image(systemName: point.symbol).foregroundColor(studio.colors.accent)
                                    .frame(width: studio.row, height: studio.row)
                                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                                VStack(alignment: .leading, spacing: studio.rowGap) {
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
                    if review.reviewsDelivery && !review.technicalDetail.isEmpty {
                        Text(verbatim: review.technicalDetail).font(.caption.monospaced()).textSelection(.enabled)
                        CopyReviewText(title: "Copy technical details", text: review.technicalDetail)
                    } else if !review.technicalDetail.isEmpty {
                        StudioDisclosure("Technical details") {
                            Text(verbatim: review.technicalDetail).font(studio.secondary).textSelection(.enabled)
                            CopyReviewText(title: "Copy technical details", text: review.technicalDetail)
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: review.presentation == nil ? 300 : 248)
            Divider()
            HStack {
                if review.requiresExplicitConfirmation {
                    Button(review.authorizesReviewerReplacement ? "Wait" : "Cancel") { model.cancelConfirmation() }.keyboardShortcut(.defaultAction)
                        .onExitCommand { model.cancelConfirmation() }.desktopAction(.secondary)
                } else {
                    Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.cancelAction).desktopAction(.secondary)
                }
                Spacer()
                Button(review.presentation?.button ?? review.title) {
                    guard model.confirmation?.id == review.id else { return }
                    let discarding = model.readOnly && model.hasOpenWork
                    model.confirm()
                    if discarding && !model.hasOpenWork { send(.refresh) }
                }.desktopAction(review.isDestructive ? .destructive : .primary)
            }
        }
        .padding(studio.inset).frame(width: review.authorizesTaskAccess ? 640 : 570)
    }
}
