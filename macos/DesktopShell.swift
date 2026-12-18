import SwiftUI

enum DesktopActionStyle {
    case primary, secondary, navigation, destructive
}

extension View {
    @ViewBuilder func desktopAction(_ style: DesktopActionStyle) -> some View {
        switch style {
        case .primary: buttonStyle(.borderedProminent)
        case .secondary: buttonStyle(.bordered)
        case .navigation: buttonStyle(.link)
        case .destructive: buttonStyle(.bordered).foregroundColor(.red)
        }
    }

    func desktopIcon(_ label: String, help: String? = nil) -> some View {
        accessibilityLabel(Text(verbatim: label)).help(Text(verbatim: help ?? label))
    }
}

struct DesktopHelp: View {
    private let title, explanation: String
    @State private var showing = false

    init(_ title: String, _ explanation: String) {
        self.title = title
        self.explanation = explanation
    }

    var body: some View {
        Button { showing.toggle() } label: {
            Image(systemName: "questionmark.circle").frame(width: 18, height: 18)
        }
        .buttonStyle(.borderless).desktopIcon("Help with " + title, help: explanation)
        .popover(isPresented: $showing) {
            VStack(alignment: .leading, spacing: 10) {
                Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: explanation).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction)
            }.padding().frame(width: 320)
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
            case .saved: Label("Saved locally", systemImage: "checkmark.circle")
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

    var label: String { self == .projects ? "Project settings" : rawValue.capitalized }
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
                        WorkspaceHeader(model: workspace, send: send)
                        if offline { workspaceLinks.padding(.trailing, 16) }
                    }.disabled(model.busy)
                    Divider()
                }
                if !workspace.notice.isEmpty { notice(workspace.notice) }
                if workspace.notificationsDenied {
                    HStack {
                        Text("macOS blocked notifications. Allow alerts for LLMRelay, then enable notifications in the menu.")
                        Spacer()
                        Button("Notification settings") { send(.notificationSettings) }
                    }.padding(10)
                    Divider()
                }
                if let status = workspace.status, status.needsUpdate && status.observed == .running {
                    notice("This app and the installed service differ. When work is idle, choose Stop service in the LLMRelay menu, then Update service.")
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
                if let error = model.problem {
                    notice(error.localizedDescription)
                }
                if !model.message.isEmpty {
                    notice(model.message, dismiss: true)
                }
                if let pending = model.pending, !model.busy {
                    recovery(pending)
                }
                if (visiblePage == .providers || visiblePage == .decisions) && !model.ticketHasEdits {
                    ParkedTicketAction(model: model)
                }
                pageContent
            }
            .frame(minWidth: 750, maxWidth: .infinity, maxHeight: .infinity)
        }
        .accentColor(accent)
        .disabled(workspace.shutdown != nil)
        .onAppear { applyAppearance() }
        .onChange(of: offline) { if !$0 { offlinePage = nil } }
        .onChange(of: appearance) { _ in applyAppearance() }
        .sheet(item: Binding(get: { model.confirmation }, set: { if $0 == nil { model.cancelConfirmation() } })) { review in
            confirmation(review)
        }
    }

    private var pageContent: some View {
        let overlay = offline && (offlinePage != nil || !model.hasOpenWork)
        return ZStack {
            VStack(spacing: 0) {
                if ![.overview, .inbox, .board].contains(model.page) && !model.state.isNull {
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
                if !overlay || model.hasOpenWork { content.frame(maxWidth: .infinity, maxHeight: .infinity) }
            }
            .disabled(model.busy || offline).opacity(overlay ? 0 : 1).accessibilityHidden(overlay)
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
        let index = model.workspaceIndex
        let count = model.workspaceTickets.filter { $0.lane == .attention }.count + index.notices.count
        return VStack(alignment: .leading, spacing: 0) {
            HStack {
                Image(systemName: "chevron.forward.2").foregroundColor(.accentColor).accessibilityHidden(true)
                Text("LLMRelay").font(.title3.bold())
                Spacer()
                DesktopHelp("Workspace", "Press ⌘N for a new ticket, ⌘F to search a list and ⌘R to refresh. ⌘W closes this window. ⌘1 reopens it. Quitting stops the local service and can interrupt active work.")
            }.padding(.horizontal, 16).frame(height: 48)
            Button { model.newTicket() } label: {
                Label("New ticket", systemImage: "plus").frame(maxWidth: .infinity)
            }.keyboardShortcut("n").desktopAction(.secondary).padding(.horizontal, 14)
                .disabled(offline || model.newTicketBlock != nil)
            if let reason = (offline ? "Connect to the service first." : model.newTicketBlock) {
                Text(verbatim: reason).font(.caption).foregroundColor(.secondary)
                    .fixedSize(horizontal: false, vertical: true).padding(.horizontal, 16).padding(.top, 4)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 3) {
                    Group {
                        section("Workspace")
                        destination(.inbox, count: count)
                        destination(.board)
                        destination(.conversations)
                    }
                    section("Projects")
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
                            .desktopIcon("Project settings for " + project["display_name"].text, help: project["repository_path"].text)
                            .disabled(offline)
                        }
                    }
                    Button { model.addProject() } label: {
                        Label("Add project…", systemImage: "folder.badge.plus")
                            .frame(maxWidth: .infinity, alignment: .leading).padding(.leading, 10).frame(height: 32)
                    }.buttonStyle(.plain).disabled(offline || model.addProjectRequest != nil)
                    Group {
                        section("Tools")
                        destination(.sessions, count: index.runningSessions)
                        destination(.automation)
                        destination(.history)
                        browseMenu
                    }
                }.padding(.horizontal, 11).padding(.bottom, 14)
            }
            Divider()
            VStack(alignment: .leading, spacing: 2) {
                destination(.providers)
                Button { settings.toggle() } label: {
                    Label("Settings", systemImage: "slider.horizontal.3")
                        .frame(maxWidth: .infinity, alignment: .leading).padding(.leading, 10).frame(height: 32)
                }.buttonStyle(.plain)
                    .popover(isPresented: $settings, arrowEdge: .trailing) { preferences }
                HStack(spacing: 8) {
                    if model.busy || (model.refreshing && !offline) {
                        ProgressView().controlSize(.small).accessibilityLabel(model.busy ? "Working" : "Refreshing")
                    } else {
                        Circle().fill(statusColor).frame(width: 8, height: 8).accessibilityHidden(true)
                    }
                    Text(verbatim: workspace.serviceLabel).font(.callout.weight(.medium)).fixedSize(horizontal: false, vertical: true)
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
        VStack(alignment: .leading, spacing: 12) {
            Text("Workspace settings").font(.headline)
            Picker("Appearance", selection: $appearance) {
                Text("System").tag("system")
                Text("Light").tag("light")
                Text("Dark").tag("dark")
            }.pickerStyle(.segmented)
            Divider()
            Label(workspace.serviceLabel, systemImage: "server.rack")
            Text("Closing the window leaves the service running. Quit LLMRelay to stop it.")
                .font(.callout).foregroundColor(.secondary)
            Text(verbatim: workspace.path).font(.caption).textSelection(.enabled).foregroundColor(.secondary)
            if let status = workspace.status, status.installed && !status.pending_installation {
                Text("Starting at login is optional. Changing it leaves current work alone.").font(.callout)
                Button(status.loginActionTitle) { settings = false; send(.login) }.disabled(workspace.busy)
            }
            workspaceLinks
            Button("Open dashboard") { settings = false; send(.dashboard) }
                .disabled(workspace.status?.online != true || workspace.busy)
        }.padding(18).frame(width: 340)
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
        let pages: [DesktopPage] = [.tickets, .decisions, .overview, .diagnostics]
        return Menu {
            ForEach(pages, id: \.self) { page in
                Button { openDestination(page) } label: {
                    Label(page.label, systemImage: page.symbol)
                }
                .accessibilityAddTraits(visiblePage == page ? .isSelected : [])
                .disabled(!canOpen(page))
            }
        } label: {
            Label("Browse", systemImage: "ellipsis.circle")
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .menuStyle(.borderlessButton)
        .accessibilityLabel("Browse")
        .accessibilityValue(Text(pages.contains(visiblePage) ? visiblePage.label : ""))
        .padding(.horizontal, 10).frame(height: 34)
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
            else { model.navigate(page) }
        }
    }

    private func destination(_ page: DesktopPage, count: Int = 0) -> some View {
        let selected = visiblePage == page
        return Button { openDestination(page) } label: {
            HStack(spacing: 9) {
                Image(systemName: page.symbol).frame(width: 18)
                Text(page.label)
                Spacer(minLength: 0)
                if count > 0 {
                    Text("\(count)").font(.caption.weight(.semibold)).monospacedDigit()
                        .foregroundColor(.primary)
                        .padding(.horizontal, 6).frame(height: 18)
                        .background(Color.secondary.opacity(0.12), in: Capsule())
                }
            }
            .foregroundColor(.primary).font(selected ? .body.weight(.semibold) : .body)
            .padding(.horizontal, 10).frame(height: 34)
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
            .help(project?["repository_path"].text ?? "Show all projects").disabled(offline)
    }

    private var selection: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                if let previous = model.returnPage {
                    Button { model.goBack() } label: {
                        Label("Back to " + previous.label, systemImage: "chevron.left")
                    }.desktopAction(.navigation).keyboardShortcut("[")
                }
                Text(model.page.label).font(.title2.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                if model.page == .diagnostics {
                    Button("Workspace recovery…") { recoverySheet = true }
                        .sheet(isPresented: $recoverySheet) {
                            WorkspaceRecovery(model: workspace, desktop: model, send: send)
                                .frame(width: 570, height: 430)
                            Button("Close") { recoverySheet = false }.keyboardShortcut(.cancelAction).padding()
                        }
                }
            }
            HStack {
                Picker("Project", selection: model.guardedSelection($model.projectID)) {
                    Text(model.page == .history ? "All projects" : "Select project").tag("")
                    ForEach(model.state["projects"].items, id: \.id) { project in
                        Text(verbatim: project["display_name"].text).tag(project.id)
                    }
                }.frame(maxWidth: 300)
                if [.decisions, .sessions, .conversations, .history, .automation, .diagnostics].contains(model.page) {
                    Picker("Ticket", selection: model.guardedSelection($model.taskID)) {
                        Text(model.page == .history ? "All tickets" : "No ticket selected").tag("")
                        ForEach(model.state["tasks"].items.filter {
                            model.projectID.isEmpty || $0["project_id"].text == model.projectID
                        }, id: \.id) { task in
                            Text(verbatim: task["title"].text + (task["archived"].flag ? " (archived)" : "")).tag(task.id)
                        }
                    }.frame(maxWidth: 360)
                }
            }.disabled(model.ticketHasEdits || !model.promotion.isNull)
        }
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
                        if !record.taskID.isEmpty { Text(verbatim: "Ticket " + record.taskID) }
                        if !record.operationID.isEmpty { Text(verbatim: record.operationID) }
                        if let id = record.reconciliationID { Text(verbatim: id.uuidString) }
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
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(verbatim: review.detail).textSelection(.enabled)
                    DisclosureGroup("Technical details") {
                        if !review.technicalDetail.isEmpty {
                            Text(verbatim: review.technicalDetail).font(.caption).textSelection(.enabled)
                            CopyReviewText(title: "Copy technical details", text: review.technicalDetail)
                        }
                        Text(verbatim: "Service data folder · " + workspace.path)
                            .font(.caption).foregroundColor(.secondary).textSelection(.enabled)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 330)
            HStack {
                Spacer()
                Button("Cancel") { model.cancelConfirmation() }.keyboardShortcut(.cancelAction)
                Button(review.title) {
                    guard model.confirmation?.id == review.id else { return }
                    let discarding = model.readOnly && model.hasOpenWork
                    model.confirm()
                    if discarding && !model.hasOpenWork { send(.refresh) }
                }.desktopAction(.primary)
            }
        }
        .padding(22).frame(width: 520)
    }
}
