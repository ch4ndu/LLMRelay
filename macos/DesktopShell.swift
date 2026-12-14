import SwiftUI

private extension DesktopPage {
    var symbol: String {
        switch self {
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
}

@MainActor
struct DesktopShell: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(model: workspace, send: send).disabled(model.busy)
            if !workspace.notice.isEmpty {
                Text(verbatim: workspace.notice)
                    .font(.callout).lineLimit(3).help(workspace.notice)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16).padding(.bottom, 10)
            }
            Divider()
            if model.readOnly && model.hasDraft {
                HStack {
                    Text(model.draftDetached
                        ? "This draft belongs to a previous service session. It cannot be submitted here."
                        : "Your draft is read-only until the workspace refreshes.")
                    Spacer()
                    Button("Discard draft…") { model.reviewDiscard() }
                }.padding(10)
                Divider()
            }
            HSplitView {
                navigation.frame(minWidth: 148, idealWidth: 172, maxWidth: 238)
                VStack(spacing: 0) {
                    if let error = model.problem {
                        notice(error.localizedDescription)
                    }
                    if !model.message.isEmpty {
                        notice(model.message, dismiss: true)
                    }
                    if let pending = model.pending {
                        recovery(pending)
                    }
                    if model.page != .overview && !model.state.isNull {
                        selection
                        Divider()
                    }
                    content.frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .frame(minWidth: 750, maxWidth: .infinity, maxHeight: .infinity)
            }
            .disabled(model.busy || model.readOnly)
        }
        .sheet(item: Binding(get: { model.confirmation }, set: { if $0 == nil { model.cancelConfirmation() } })) { review in
            confirmation(review)
        }
    }

    private var navigation: some View {
        VStack(alignment: .leading, spacing: 8) {
            List(selection: Binding<DesktopPage?>(get: { model.page }, set: { page in
                if let page, page != model.page { model.navigate(page) }
            })) {
                ForEach(DesktopPage.allCases, id: \.self) { page in
                    Label(page.rawValue.capitalized, systemImage: page.symbol)
                        .tag(page)
                        .disabled(page != .overview && model.state.isNull)
                }
            }
            .listStyle(.sidebar)
            if model.busy || (model.refreshing && model.state.isNull) {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text(model.busy ? "Working…" : "Refreshing…").font(.callout)
                }.padding(12)
            }
        }
    }

    private var selection: some View {
        HStack(spacing: 12) {
            Text(model.page.rawValue.capitalized).font(.title2.bold())
            Spacer(minLength: 4)
            Picker("Project", selection: $model.projectID) {
                Text("All projects").tag("")
                ForEach(model.state["projects"].items, id: \.id) { project in
                    Text(verbatim: project["display_name"].text).tag(project.id)
                }
            }.frame(maxWidth: 300)
            Picker("Task", selection: $model.taskID) {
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
        switch model.page {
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
            Text(verbatim: workspace.path).font(.caption).foregroundColor(.secondary).textSelection(.enabled)
            ScrollView {
                Text(verbatim: review.detail).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 330)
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
