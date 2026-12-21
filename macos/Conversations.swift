import SwiftUI
import Foundation

private let conversationModel = "gpt-6.1-sol"
private let conversationEffort = "medium"
private let defaultConversationInstructions = "Answer questions about this project. Read files as needed and leave them unchanged."

enum ConversationSupport {
    enum Check { case unchecked, supported, unavailable, unknown }
    static let selection: J = ["provider": "codex", "model": .string(conversationModel),
                               "effort": .string(conversationEffort)]

    static func status(provider: String, version: String, versions: [String]?, reason: String = "",
                       locallyChecked: Bool = false) -> String {
        guard provider == "codex" else { return "Chat currently works with Codex only." }
        guard !version.isEmpty else { return "Version unknown. Check the Codex installation and try again." }
        if !reason.isEmpty { return "Unavailable · " + reason }
        guard let versions else {
            return "Chat support is unknown. Refresh compatibility in AI tools or update AgentPane."
        }
        guard versions.contains(version) else {
            return "This Codex version isn’t listed for Chat. Check compatibility in AI tools."
        }
        let source = locallyChecked ? "Checked on this Mac" : "Supported version"
        return "\(source) · \(conversationModel) at \(conversationEffort) effort · Read-only profile required"
    }

    @MainActor static func issue(_ model: DesktopModel) async throws -> String? {
        let (installation, _) = try await inspectSelection(selection, model: model)
        let status: J
        do {
            status = try await model.compatibility(CompatibilityUpdates.statusRequest)
        } catch DesktopError.unsupported {
            // Older services decide eligibility during their own preflight.
            return nil
        }
        let version = installation["executable_version"].text
        let reason = installation["conversation_unavailable_reason"].text
        let versions = status["conversation_versions"].items.map(\.text)
        if !version.isEmpty && reason.isEmpty && versions.contains(version) { return nil }
        return Self.status(provider: "codex", version: version, versions: versions, reason: reason)
    }
}

private func conversationAccess(_ action: String) -> String {
    let effect: String
    switch action {
    case "start": effect = "Start a new Codex session."
    case "probe": effect = "Start a new Codex session to test this profile."
    case "resume": effect = "Resume the saved Codex session."
    case "submit", "steer": effect = "Send this input to the current Codex session."
    default: return ""
    }
    return effect + " Codex can read project files but can’t edit them. This may use credits for several requests."
}

private func validText(_ text: String, limit: Int = 12 * 1024) -> Bool {
    !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
        !text.utf8.contains(0) && text.utf8.count <= limit
}

private extension J {
    var readable: String { desktopWords(text) }
    var isIdentifier: Bool { validText(text, limit: 128) }
    var isDigest: Bool { text.utf8.count == 64 && text.allSatisfy(\.isHexDigit) }
    var guidancePath: String { self["path"].text }
    var noteRevision: String { self["revision_id"].text }
    var qualified: Bool { self["model"].text == conversationModel && self["effort"].text == conversationEffort }
    var sourcePair: J { ["message_id": self["id"], "content_hash": self["content_hash"]] }

    func hasIDs(_ keys: String...) -> Bool { keys.allSatisfy { self[$0].isIdentifier } }

    func validSummary(project: String) -> Bool {
        guard self["project_id"].text == project, hasIDs("id", "admission_id", "generation", "state"),
              case .bool = self["binding_valid"], case .bool = self["is_probe"] else { return false }
        return ["session_id", "active_turn_id", "reservation_state"].allSatisfy {
            fields[$0] != nil && (self[$0].isNull || self[$0].isIdentifier)
        }
    }
}

private struct ConversationLink: Hashable {
    let id: String
    var generation = ""
    var admission = ""
    var probe: Bool?
}

private enum ConversationPage: Hashable {
    case start, setup, history(ConversationLink)
}

@MainActor
private extension DesktopModel {
    var conversationKey: J {
        [state["incarnation"], state["revision"], .string(projectID), .string(taskID), .string(sessionID),
         target, .bool(busy), .string(pending?.id.uuidString ?? "")]
    }

    var conversationHeld: Bool { readOnly || busy || pending != nil || !storageAvailable || confirmation != nil }

    func conversationRead(_ operation: J, project: String) async throws -> J {
        guard page == .conversations, projectID == project else { throw CancellationError() }
        var request = operation
        request["project_id"] = .string(project)
        let response = try await read("/api/operation", body: ["kind": "conversation", "operation": request])
        try Task.checkCancellation()
        return response["result"]
    }

    func noteRead(_ query: J, project: String) async throws -> J {
        guard page == .conversations, projectID == project else { throw CancellationError() }
        let result = try await read("/api/knowledge/read", body: ["project_id": .string(project), "read": query])
        try Task.checkCancellation()
        return result
    }
}

@MainActor
struct ConversationsView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel

    var body: some View {
        if let identity = model.identity, !model.project.isNull {
            ConversationProject(model: model, project: model.projectID)
                .id([identity.instanceKey, identity.incarnation, model.projectID])
        } else {
            VStack(alignment: .leading, spacing: studio.gap) {
                Label("Ask about your project", systemImage: "bubble.left.and.bubble.right").font(studio.title)
                Text("Choose a project to see its chats or start a new one.").foregroundColor(studio.muted)
                Button("Open Projects") { model.navigate(.projects) }.desktopAction(.primary)
            }.studioCard().padding(studio.inset)
        }
    }
}

private let noteEditorHeight: CGFloat = 302

private struct ConversationCatalog {
    var rows: [String: [J]] = [:]
    var more = Set<String>()
    var source = ""
    var key: J = .null

    var profiles: [J] { rows["profiles"] ?? [] }
    var admissions: [J] { rows["admissions"] ?? [] }
    var active: [J] {
        admissions.filter { admission in
            admission["recorded_state"] == "active" && profiles.contains {
                $0.id == admission["profile_revision_id"].text && $0.qualified
            }
        }
    }
}

@MainActor
private struct ConversationProject: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let project: String
    @State private var page = ConversationPage.start
    @State private var codexSupport = ConversationSupport.Check.unchecked
    @State private var catalog = ConversationCatalog()
    @State private var pages: [String: Int] = [:]
    @State private var reload = 0
    @State private var failure = ""
    @State private var filter = ""
    @State private var admissionID = ""
    @State private var drafts: [String: String] = [:]
    @State private var instructions = defaultConversationInstructions
    @State private var showInstructions = true
    @State private var configID = ""
    @State private var saved: SavedMutation?
    @State private var receipt: J = .null
    @State private var recorded: ConversationLink?
    @State private var writingNote: J = .null
    @State private var checkingVersion = false
    @State private var sideQuestion = false
    @State private var noticeHeight: CGFloat = 0

    private var key: J { ["context": model.conversationKey, "reload": .int(Int64(reload))] }
    private var current: Bool { catalog.key == key && !model.busy }
    private var destination: ConversationPage {
        let target = model.target
        if target.isNull { return page }
        return .history(ConversationLink(id: target["conversation_id"].text, generation: target["generation"].text))
    }
    private var selectedID: String {
        if case .history(let link) = destination { return link.id }
        return ""
    }
    private var configurations: [J] {
        let rows = model.state["workflow_execution"].items.filter { $0["project_id"].text == project }
        return rows.count == 1 ? rows[0]["configurations"].items : []
    }
    private var currentAdmissions: [J] {
        guard let config = configurations.first, config["id"].isIdentifier else { return [] }
        return catalog.active.filter { admission in
            catalog.profiles.contains {
                $0["id"] == admission["profile_revision_id"] && $0["execution_config_revision_id"] == config["id"]
            }
        }
    }
    private var conversations: [J] {
        (catalog.rows["list"] ?? []).filter {
            filter.isEmpty || label($0).localizedCaseInsensitiveContains(filter) || $0.id.localizedCaseInsensitiveContains(filter)
        }.sorted { $0["updated_at"].text > $1["updated_at"].text }
    }

    private var notices: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !failure.isEmpty { Text(verbatim: failure).foregroundColor(studio.colors.bad) }
            if checkingVersion { ProgressView("Checking Codex compatibility…").controlSize(.small) }
            if destination == .setup || (destination == .start && currentAdmissions.isEmpty) {
                ConversationInspection(model: model, support: $codexSupport)
            }
            if !model.target.isNull {
                HStack {
                    Text("You opened this request from Needs you. These actions apply only to this request.")
                    Button("Leave request") { open(.start) }
                }
            }
            recovery
            Divider()
        }
        .fixedSize(horizontal: false, vertical: true)
        .background {
            GeometryReader { bounds in
                Color.clear
                    .onAppear { noticeHeight = bounds.size.height }
                    .onChange(of: bounds.size.height) { noticeHeight = $0 }
            }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Ask about your project").font(studio.title)
                    Text("Chat uses Codex. It can read project files but can’t edit them.")
                        .foregroundColor(studio.muted)
                }
                Spacer()
                Button("Set up chat") { open(.setup) }.desktopAction(.secondary)
                Button("Project setup") { model.openProjectSetup() }.desktopAction(.navigation)
                Button("AI tools") { model.openProviders(.overview) }.desktopAction(.navigation)
            }
            GeometryReader { bounds in
                let minimumPaneHeight: CGFloat = 340 + (writingNote.isNull ? 0 : noteEditorHeight)
                let remainingHeight = bounds.size.height - noticeHeight - studio.gap
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        notices
                        HSplitView {
                            sidebar.studioCard().frame(minWidth: 204, idealWidth: 244, maxWidth: 320).padding(.trailing, studio.gap)
                            content.frame(maxWidth: .infinity, maxHeight: .infinity).padding(.leading, studio.gap)
                        }
                        .frame(height: max(minimumPaneHeight, remainingHeight))
                    }
                }
            }
        }
        .padding(studio.inset)
        .disabled(checkingVersion)
        .protectEdits(model, name: "conversation", when: instructions != defaultConversationInstructions || !drafts.isEmpty)
        .task(id: key) { await load(key) }
        .onChange(of: model.pending?.id) { _ in rememberRequest() }
        .onAppear {
            if let draft = model.watchQuestion {
                model.watchQuestion = nil
                if draft.identity == model.identity, draft.project == project, draft.task == model.taskID,
                   model.target.isNull, drafts[""] == nil {
                    drafts[""] = draft.text
                    sideQuestion = true
                    page = .start
                }
            }
            rememberRequest()
        }
        .task(id: [key, J.string(saved?.id.uuidString ?? "")]) { await inspectSavedRequest() }
    }

    private func label(_ item: J) -> String {
        let name = item["is_probe"].flag ? "Chat test" : "Conversation"
        return "\(name) · \(item["state"].readable)\n\(item["created_at"].localTime) · \(item.id.prefix(8))"
    }

    private var sidebar: some View {
        VStack(alignment: .leading) {
            Text("Conversations").font(.title3.bold())
            Button { open(.start) } label: {
                Label("New conversation", systemImage: "plus").frame(maxWidth: .infinity)
            }.desktopAction(.primary)
            Button { reload += 1; model.refresh() } label: {
                Label("Refresh history", systemImage: "arrow.clockwise")
            }.desktopAction(.navigation)
            TextField("Filter by date, status or ID", text: $filter).desktopFind()
            if !current && failure.isEmpty { ProgressView("Loading conversations…").controlSize(.small) }
            if current && conversations.isEmpty {
                Text(filter.isEmpty ? "No saved conversations." : "No matches in loaded conversations.")
                    .foregroundColor(studio.muted)
            }
            List(selection: Binding<String?>(get: { selectedID.isEmpty ? nil : selectedID }, set: { id in
                guard current, let item = conversations.first(where: { $0.id == id }) else { return }
                open(.history(ConversationLink(id: item.id, generation: item["generation"].text,
                                               admission: item["admission_id"].text, probe: item["is_probe"].flag)))
            })) {
                ForEach(conversations, id: \.id) { item in
                    Label {
                        Text(verbatim: label(item)).font(.callout).fixedSize(horizontal: false, vertical: true)
                    } icon: {
                        Image(systemName: item["is_probe"].flag ? "checkmark.circle" : "bubble.left")
                    }.frame(minHeight: studio.row).tag(item.id).help(item.id)
                }
            }.accessibilityLabel("Saved conversations").disabled(!current)
            more("list", "Load more conversations")
            if current && !catalog.source.isEmpty {
                Button("Open linked chat") { open(.history(ConversationLink(id: catalog.source, probe: false))) }
                    .help("Read the conversation linked to the selected task.")
            }
        }
    }

    @ViewBuilder private var content: some View {
        switch destination {
        case .start:
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Label("Codex", systemImage: "bubble.left").font(.title3.bold())
                        Text(verbatim: model.project["display_name"].text).foregroundColor(studio.muted)
                        Spacer()
                        StudioBadge("Read only")
                    }
                    if sideQuestion {
                        Text("Question from Watch · Your task won’t receive this message. Chat can’t see its terminal output or separate workspace.")
                    }
                    if current && currentAdmissions.isEmpty {
                        starter
                    } else if !current && failure.isEmpty {
                        Text("Checking saved conversations and profiles…").foregroundColor(studio.muted)
                    }
                    if currentAdmissions.count > 1 || (!currentAdmissions.isEmpty && admissionID.isEmpty) {
                        Picker("Chat profile", selection: $admissionID) {
                            Text("Choose a profile").tag("")
                            ForEach(currentAdmissions, id: \.id) { item in
                                let profile = item["profile_revision_id"].text
                                Text(verbatim: "\(conversationModel) · medium · \(profile.prefix(8)) · \(item.id.prefix(8))").tag(item.id)
                            }
                        }.disabled(!current)
                    }
                    if let admission = currentAdmissions.first(where: { $0.id == admissionID }),
                       let profile = catalog.profiles.first(where: { $0.id == admission["profile_revision_id"].text }) {
                        profileInfo(profile)
                        ConversationComposer(model: model, project: project, binding: admission, action: "start",
                                             input: draft(""), ready: current, send: sendFromSelection)
                            .id(admission.id)
                    } else if current {
                        if !currentAdmissions.isEmpty {
                            Text("Choose a chat profile to begin.")
                        }
                        if let draft = drafts[""] { Text(verbatim: draft).textSelection(.enabled) }
                    }
                    profilePaging
                }.studioCard().padding(1)
            }
        case .setup:
            ScrollView { setup.studioCard().padding(1) }
        case .history(let link):
            ConversationThread(model: model, project: project, link: link, key: key, receipt: receipt,
                               input: draft(link.id), writingNote: $writingNote, send: sendFromSelection)
                .id(link)
        }
    }

    private var sendFromSelection: (J, String, String) -> Void {
        let screen = destination, origin = key
        return { operation, title, detail in
            guard origin == key, screen == destination else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            submit(operation, title, detail)
        }
    }

    private func draft(_ id: String) -> Binding<String> {
        Binding(get: { drafts[id] ?? "" }, set: { drafts[id] = $0.isEmpty ? nil : $0 })
    }

    private func open(_ page: ConversationPage) {
        guard model.page == .conversations, model.projectID == project, !model.busy else { return }
        guard writingNote.isNull else {
            model.showError("Save or cancel your note before switching conversations.")
            return
        }
        if !model.target.isNull { model.navigate(.conversations) }
        guard model.target.isNull else { return }
        recorded = nil
        self.page = page
    }

    @ViewBuilder private func more(_ kind: String, _ title: String) -> some View {
        if catalog.more.contains(kind) {
            Button(title) { pages[kind, default: 1] += 1; reload += 1 }.disabled(!current)
        }
    }

    private var profilePaging: some View {
        HStack {
            more("profiles", "Load more profiles")
            more("admissions", "Load more access records")
        }
    }

    private func load(_ origin: J) async {
        guard !model.busy else { return }
        failure = ""
        do {
            let firstLoad = catalog.key.isNull
            if firstLoad {
                _ = try await model.conversationRead(["action": "workspace_identity"], project: project)
            }
            var result = ConversationCatalog()
            for kind in ["list", "profiles", "admissions"] {
                var cursor = J.null
                var seen = Set<String>()
                for _ in 0..<(pages[kind] ?? 1) {
                    let page = try await model.conversationRead(["action": .string(kind), "cursor": cursor], project: project)
                    let rows = page["items"].items
                    for row in rows {
                        guard row["id"].isIdentifier, seen.insert(row.id).inserted else { throw DesktopError.invalid }
                        switch kind {
                        case "list":
                            guard row.validSummary(project: project) else { throw DesktopError.invalid }
                        case "profiles":
                            guard row["project_id"].text == project,
                                  row.hasIDs("model", "effort", "execution_config_revision_id", "profile_hash", "instructions_hash"),
                                  case .string = row["instructions"] else { throw DesktopError.invalid }
                        default:
                            guard row.hasIDs("profile_revision_id", "recorded_state") else { throw DesktopError.invalid }
                        }
                    }
                    result.rows[kind, default: []] += rows
                    cursor = page["next_cursor"]
                    if cursor.isNull { break }
                    guard cursor.isIdentifier, cursor.text == rows.last?.id else { throw DesktopError.invalid }
                }
                if !cursor.isNull { result.more.insert(kind) }
            }
            if !model.taskID.isEmpty {
                do {
                    let sources = try await model.conversationRead(["action": "task_sources", "task_id": .string(model.taskID)], project: project)
                    if !sources["conversation_source"].isNull {
                        let bundle = sources["conversation_source"]["bundle"]
                        guard bundle["project_id"].text == project, bundle["conversation_id"].isIdentifier else {
                            throw DesktopError.invalid
                        }
                        result.source = bundle["conversation_id"].text
                    }
                } catch is CancellationError {
                    return
                } catch {
                    guard origin == key, !Task.isCancelled else { return }
                    failure = "Could not verify this task’s conversation source. Refresh history to try again."
                }
            }
            guard origin == key, !Task.isCancelled else { return }
            result.key = origin
            catalog = result
            if !currentAdmissions.contains(where: { $0.id == admissionID }) { admissionID = "" }
            if firstLoad, !model.conversationHeld, drafts[""] == nil, currentAdmissions.count == 1,
               !catalog.more.contains("profiles"), !catalog.more.contains("admissions") {
                admissionID = currentAdmissions[0].id
            }
        } catch is CancellationError {
        } catch {
            guard origin == key, !Task.isCancelled else { return }
            catalog = ConversationCatalog()
            failure = "Could not load the conversation list. " + error.localizedDescription
        }
    }

    private func rememberRequest() {
        guard let request = model.pending, request.identity == model.identity, saved?.id != request.id,
              request.projectID == project, request.recovery == .conversation, let op = request.request?.body?["operation"] else { return }
        let action = op["action"] == "with_knowledge" ? op["operation"] : op
        let id = action["conversation_id"].text
        if ["start", "submit", "steer"].contains(action["action"].text), drafts[id] == nil {
            drafts[id] = action["input"].text
            if action["action"] == "start", admissionID.isEmpty { admissionID = action["admission_id"].text }
        } else if action["action"] == "create_profile", instructions == defaultConversationInstructions, configID.isEmpty {
            instructions = action["input"]["instructions"].text
            showInstructions = instructions != defaultConversationInstructions
            configID = action["input"]["execution_config_revision_id"].text
        }
        saved = request
        receipt = .null
        recorded = nil
    }

    @ViewBuilder private var recovery: some View {
        if let recorded, model.pending == nil {
            Button("Open confirmed conversation") { open(.history(recorded)) }.desktopAction(.secondary)
        } else if let saved, model.pending?.id == saved.id {
            VStack(alignment: .leading, spacing: 4) {
                if model.pending?.reconciliationID != nil {
                    Text("Check reconciliation status above. The original request remains saved.")
                } else {
                    Text("Your original request is saved. Choose Check request status before sending another message.")
                }
                if receipt["found"].flag {
                    HStack {
                        Text(verbatim: "Recorded delivery · " + receipt["delivery_state"].readable)
                        if receipt.hasIDs("conversation_id", "generation") {
                            Button("Open recorded conversation") {
                                open(.history(ConversationLink(id: receipt["conversation_id"].text,
                                                               generation: receipt["generation"].text,
                                                               admission: receipt["admission_id"].text)))
                            }
                        }
                    }
                    if receipt["retained_uncertainty_session_id"].isIdentifier && receipt["delivery_state"] == "unknown" {
                        Text("We don’t know if the message arrived. Open the recorded conversation before sending anything again.")
                    }
                } else if !receipt.isNull {
                    Text("No matching receipt was found. Delivery remains unknown.")
                    if let title = model.conversationRepairTitle(receipt: receipt) {
                        Button(title + "…") { model.reviewConversationRepair(receipt: receipt) }
                    }
                }
                Button("Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.navigation)
            }
            .font(.callout).padding(studio.gap)
            .background(studio.colors.warningFill, in: RoundedRectangle(cornerRadius: 10))
        }
    }

    private func inspectSavedRequest() async {
        guard !model.busy, let saved, saved.projectID == project, saved.identity == model.identity,
              let request = saved.request, let operation = request.body?["operation"], let hash = saved.conversationHash else { return }
        let action = operation["action"] == "with_knowledge" ? operation["operation"] : operation
        if model.pending == nil, model.separatedRequestID == saved.id {
            clearDraft(action)
            self.saved = nil
            receipt = .null
            return
        }
        do {
            guard try request.conversationHash() == hash, request.operationID == saved.operationID else { throw DesktopError.storage }
            let value = try await model.conversationRead([
                "action": "receipt", "operation_id": .string(saved.operationID),
                "original_request": operation, "request_hash": .string(hash)
            ], project: project)
            guard self.saved?.id == saved.id, !model.busy else { return }
            if value["found"].flag {
                let refusal = value["delivery_state"] == "failed" && value["state"] == "refused"
                guard value["kind"] == action["action"] || (refusal && value["kind"] == operation["action"]),
                      refusal || action["conversation_id"].isNull || value["conversation_id"] == action["conversation_id"],
                      refusal || action["expected_generation"].isNull || value["generation"] == action["expected_generation"],
                      value["admission_id"].isNull || action["admission_id"].isNull || value["admission_id"] == action["admission_id"]
                else { throw DesktopError.invalid }
            }
            receipt = value
            // A later status check has no submit callback. Only a settled receipt can clear that exact draft.
            if model.pending == nil {
                if value["found"].flag && (value["delivery_state"] == "completed" ||
                    (value["delivery_state"] == "bound" && ["start", "submit", "steer", "probe"].contains(action["action"].text))) {
                    clearDraft(action)
                    if value.hasIDs("conversation_id", "generation") {
                        recorded = ConversationLink(id: value["conversation_id"].text, generation: value["generation"].text,
                                                    admission: value["admission_id"].text)
                    }
                }
                self.saved = nil
            }
        } catch is CancellationError {
        } catch {
            guard self.saved?.id == saved.id, !Task.isCancelled else { return }
            receipt = .null
            model.showError("Could not check the saved conversation request. Keep it and refresh before continuing.")
        }
    }

    private func clearDraft(_ action: J) {
        let id = action["conversation_id"].text
        if let text = drafts[id], text.utf8.elementsEqual(action["input"].text.utf8) { drafts[id] = nil }
        if action["action"] == "create_profile", configID == action["input"]["execution_config_revision_id"].text,
           instructions.utf8.elementsEqual(action["input"]["instructions"].text.utf8) { instructions = defaultConversationInstructions }
    }

    private func submit(_ operation: J, _ title: String, _ detail: String) {
        guard !checkingVersion else { return }
        // Testing, starting and resuming use the installation saved at preparation.
        // The service rechecks those exact files even if the CLI shortcut moved.
        guard operation["action"] == "prepare" else {
            review(operation, title, detail)
            return
        }
        let origin = key, screen = destination
        checkingVersion = true
        Task {
            defer { checkingVersion = false }
            do {
                let issue = try await ConversationSupport.issue(model)
                guard model.page == .conversations, project == model.projectID else { return }
                guard origin == key, screen == destination else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                if let issue { model.showError(issue); return }
                review(operation, title, detail)
            } catch {
                guard model.page == .conversations, model.projectID == project else { return }
                model.showError("Couldn’t check Codex compatibility. Check AI tools and try again. No model request was sent.")
            }
        }
    }

    private func review(_ operation: J, _ title: String, _ detail: String) {
        guard model.page == .conversations, model.projectID == project, !model.conversationHeld else { return }
        let action = operation["action"] == "with_knowledge" ? operation["operation"] : operation
        guard action["conversation_id"].isNull || action["conversation_id"].text == selectedID,
              action["action"] != "start" || (destination == .start && action["admission_id"].text == admissionID &&
                  current && currentAdmissions.contains(where: { $0.id == admissionID }))
        else { model.showError(DesktopError.stale.localizedDescription); return }
        let body: J = ["kind": "conversation", "operation": operation]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        do {
            let bounded = operation["action"] == "with_knowledge" ? body : operation
            guard try encoder.encode(bounded).count <= 16 * 1024 else {
                model.showError("The message and notes are too large to send together. Shorten the message or remove notes.")
                return
            }
        } catch {
            model.showError(DesktopError.invalid.localizedDescription)
            return
        }
        let projectInfo = model.project["display_name"].text + "\n" + model.project["repository_path"].text
        let access = conversationAccess(action["action"].text)
        let review = [access, projectInfo, detail].filter { !$0.isEmpty }.joined(separator: "\n\n")
        model.submit("/api/operation", body: body, confirm: title, detail: review) { response in
            guard model.projectID == project else { return }
            saved = nil
            clearDraft(action)
            if action["action"] == "start" { sideQuestion = false }
            reload += 1
            let result = response["result"]
            if ["start", "probe", "resume"].contains(action["action"].text), result.hasIDs("conversation_id", "generation") {
                let admission = action["action"] == "resume" ? "" : action["admission_id"].text
                page = .history(ConversationLink(id: result["conversation_id"].text, generation: result["generation"].text,
                                                 admission: admission, probe: action["action"] == "probe"))
            } else if action["action"] == "activate" {
                admissionID = result["admission_id"].text
                page = .start
            }
        }
    }

    @ViewBuilder private var starter: some View {
        let saved = catalog.profiles.contains { $0.qualified && $0["execution_config_revision_id"].text == configurations.first?.id }
        if saved {
            Text("Review your saved settings and test result to enable chat.")
            Button("Continue chat setup") { open(.setup) }.desktopAction(.primary)
        } else if codexSupport == .unchecked {
            Text("Checking whether this Codex installation can prepare a read-only profile…")
        } else if codexSupport == .unavailable {
            Text("Check Codex support for conversations in AI tools. Task access is separate.")
            Button("Open AI tools") { model.openProviders(.overview) }.desktopAction(.navigation)
        } else if configurations.isEmpty {
            initialSettings
        } else if catalog.more.contains("profiles") || catalog.more.contains("admissions") {
            Text("No active profile in these results. Load the remaining records below before creating another profile.")
        } else {
            Text("Check your connection for free. Before enabling chat, you’ll run one test that can use credits.")
            Button("Set up chat") { open(.setup) }.desktopAction(.primary)
        }
    }

    @ViewBuilder private var initialSettings: some View {
        if let execution = WriterScope.validatedExecution(model.state, projectID: project),
           execution["configurations"].items.isEmpty {
            Text("First, save settings for this project. Chat can read your files without changing them.")
            Text("This also sets defaults for future Single agent tasks. You’ll still need to verify task access in Project setup.")
                .font(.callout).foregroundColor(studio.muted)
            Button("Save project settings…") {
                let configuration: J = ["testing_coverage": "moderate", "documentation_policy": .string(writerDefaultDocumentationPolicy),
                                        "guidance_paths": [], "checks": []]
                let command: J = ["kind": "save_execution_configuration", "project_id": .string(project),
                                  "operation_id": .string(UUID().uuidString), "expected_revision": 0, "configuration": configuration]
                let detail = "Save settings for conversations and future Single agent tasks. Use moderate test coverage, no extra instructions and no check commands. " +
                    writerDefaultDocumentationPolicy + "\n\n" + model.project["repository_path"].text +
                    "\nStarting commit " + model.project["base_revision"].text + "\n\nThis starts no agent and grants no file access."
                model.submit("/api/operation", body: ["kind": "workflow", "command": command],
                             confirm: "Save project settings", detail: detail) { response in
                    guard model.projectID == project else { return }
                    configID = response["result"]["entity_id"].text
                    page = .setup
                    reload += 1
                }
            }.desktopAction(.primary).disabled(!current || model.conversationHeld)
        } else {
            Text("Couldn’t confirm the project settings. Refresh history before continuing.").foregroundColor(studio.colors.bad)
        }
    }

    private var setup: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Label("Set up chat", systemImage: "lock.shield").font(.title2.bold())
                DesktopHelp("Read-only chat", "Sign in through the Codex CLI. The profile uses \(conversationModel) at \(conversationEffort) effort. It grants no permission to edit files. AgentPane checks access again before starting each conversation.")
            }
            Text("Save settings → Check connection → Send test → Review reply → Enable chat")
                .foregroundColor(studio.muted)
            if codexSupport == .unavailable {
                Text("Check AI tools before preparing a new profile. A previously prepared profile uses its original Codex installation.").foregroundColor(studio.colors.warning)
            }
            let profiles = catalog.profiles.filter { $0.qualified && $0["execution_config_revision_id"].text == configurations.first?.id }
            if profiles.isEmpty {
                profileEditor
            } else {
                ForEach(profiles, id: \.id) { profile in
                    chatSetup(profile)
                    Divider()
                }
                StudioDisclosure("Save another chat profile") { profileEditor }
            }
            if profiles.count < catalog.profiles.count {
                StudioDisclosure("Previous settings and tests") {
                    ForEach(catalog.profiles.filter { !profiles.contains($0) }, id: \.id) { profile in
                        profileInfo(profile)
                        ForEach(admissions(for: profile), id: \.id) { item in
                            admissionInfo(item, profile: profile)
                        }
                    }
                }
            }
            profilePaging
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var profileEditor: some View {
        if configurations.isEmpty {
            initialSettings
            if instructions != defaultConversationInstructions { Text(verbatim: instructions).textSelection(.enabled) }
        } else {
            Picker("Project settings", selection: $configID) {
                Text("Choose saved settings").tag("")
                ForEach(configurations, id: \.id) { item in
                    Text(verbatim: "Revision \(item["revision"].number ?? 0) · \(item["approved_at"].localTime)").tag(item.id)
                }
            }.onAppear {
                if configID.isEmpty, model.pending == nil { configID = configurations.first?.id ?? "" }
            }
            if let config = configurations.first(where: { $0.id == configID }) {
                let settings = config["configuration"]
                StudioDisclosure("Review saved settings") {
                    VStack(alignment: .leading) {
                        Text(verbatim: "Base commit · " + settings["base_revision"].text)
                        Text(verbatim: "Testing · " + settings["testing_coverage"].text)
                        Text(verbatim: "Documentation · " + settings["documentation_policy"].text)
                        ForEach(settings["guidance"].items, id: \.guidancePath) { file in
                            Text(verbatim: file["path"].text + " · " + file["sha256"].text)
                        }
                        Text(verbatim: "Configuration hash · " + config["content_hash"].text)
                    }.font(.callout).textSelection(.enabled)
                }
                StudioDisclosure("Instructions for Codex", isExpanded: $showInstructions) {
                    TextEditor(text: $instructions).frame(height: 90).accessibilityLabel("Profile instructions")
                    Text("\(instructions.utf8.count) / 12288 bytes").font(.caption).foregroundColor(studio.muted)
                }
                if config.id != configurations.first?.id {
                    Text("Choose the latest settings for new chats. You can still save this profile with the older settings.")
                } else if !validText(instructions) {
                    Text("Enter instructions of up to 12,288 bytes. Keep credentials out of this field.").font(.callout)
                }
                Button("Save conversation profile…") {
                    let input: J = ["operation_id": .string(UUID().uuidString), "project_id": .string(project),
                                    "execution_config_revision_id": .string(configID), "model": .string(conversationModel),
                                    "effort": .string(conversationEffort), "instructions": .string(instructions)]
                    let warning = config.id == configurations.first?.id ? "" :
                        "This older configuration can’t be prepared for new conversations.\n"
                    submit(["action": "create_profile", "input": input], "Save conversation profile",
                           warning + "Save \(conversationModel) at \(conversationEffort) effort for configuration \(configID).\n\n" + instructions)
                }.desktopAction(.primary)
                    .disabled(!current || model.conversationHeld || !validText(instructions) ||
                              !config["id"].isIdentifier)
            } else if !configID.isEmpty {
                Text("This configuration is unavailable. Review your instructions before selecting another revision.")
                Text(verbatim: instructions).textSelection(.enabled)
            }
        }
    }

    private func admissions(for profile: J) -> [J] {
        catalog.admissions.filter { $0["profile_revision_id"].text == profile.id }
    }

    @ViewBuilder private func chatSetup(_ profile: J) -> some View {
        let checks = admissions(for: profile)
        profileInfo(profile)
        ForEach(checks, id: \.id) { item in
            admissionInfo(item, profile: profile)
        }
        if codexSupport == .unavailable {
            Button("Open AI tools") { model.openProviders(.overview) }.desktopAction(.navigation)
        } else if checks.contains(where: { $0["recorded_state"].oneOf("prepared", "proven", "probing", "active") }) {
            StudioDisclosure("Check a different Codex installation") { checkConnection(profile) }
        } else {
            checkConnection(profile)
        }
    }

    private func checkConnection(_ profile: J) -> some View {
        Button("Check connection for free…") {
            submit(["action": "prepare", "operation_id": .string(UUID().uuidString), "profile_revision_id": profile["id"]],
                   "Check connection", "Check these settings locally. This uses no credits and grants no permission to start.\n\nProfile \(profile.id)\n" + profile["instructions"].text)
        }.desktopAction(.primary).disabled(!current || model.conversationHeld || codexSupport == .unchecked)
    }

    private func profileInfo(_ profile: J) -> some View {
        StudioDisclosure(profile["model"].text + " · " + profile["effort"].text + " · Profile details") {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: "Profile · " + profile.id)
                Text(verbatim: "Configuration · " + profile["execution_config_revision_id"].text)
                Text(verbatim: profile["instructions"].text)
                Text(verbatim: "Profile hash · " + profile["profile_hash"].text).font(.caption)
            }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func admissionInfo(_ item: J, profile: J) -> some View {
        let probe = item["probe_invocation_id"]
        let evidence = item["evidence_hash"]
        let latest = profile["execution_config_revision_id"].text == configurations.first?.id
        return VStack(alignment: .leading, spacing: 5) {
            switch item["recorded_state"].text {
            case "prepared": StudioBadge("Connection checked", .success)
            case "probing": StudioBadge("Waiting for the test reply", .pending)
            case "proven": StudioBadge("Test passed", .success)
            case "active":
                if latest && profile.qualified {
                    Button("Start a conversation") {
                        admissionID = item.id
                        open(.start)
                    }.desktopAction(.primary).disabled(!current)
                } else {
                    Text("Enabled for an earlier configuration.")
                }
            case "invalidated": Text("The test needs to be repeated. Check your connection first.").foregroundColor(studio.colors.warning)
            default: Text(verbatim: "Chat access · \(item["recorded_state"].readable)")
            }
            StudioDisclosure("Verification details") {
                Text(verbatim: "Admission \(item.id)").textSelection(.enabled)
                if evidence.isDigest {
                    Text(verbatim: "Evidence hash · " + evidence.text).font(.caption).textSelection(.enabled)
                }
            }
            if probe.isIdentifier {
                Button("Review test reply") {
                    open(.history(ConversationLink(id: probe.text, admission: item.id, probe: true)))
                }.disabled(!current)
            }
            if latest && profile.qualified && item["recorded_state"] == "prepared" {
                Text(verbatim: conversationAccess("probe")).fixedSize(horizontal: false, vertical: true)
                Button("Send test message…") {
                    submit(["action": "probe", "operation_id": .string(UUID().uuidString), "admission_id": item["id"]],
                           "Test conversation profile", "Ask Codex to describe this repository.\n\(profile["model"].text) · \(profile["effort"].text) effort\nProfile \(profile.id)\nAdmission \(item.id)")
                }.desktopAction(.primary).disabled(!current || model.conversationHeld)
            }
            if latest && profile.qualified && item["recorded_state"] == "proven" && evidence.isDigest && probe.isIdentifier {
                Text("Review the saved test reply before enabling chat. This step uses no credits.").font(.callout)
                Button("Enable chat…") {
                    submit(["action": "activate", "operation_id": .string(UUID().uuidString),
                            "admission_id": item["id"], "evidence_hash": evidence],
                           "Enable chat", "Use this read-only profile for new conversations after reviewing the test reply.\nProfile \(profile.id)\nAdmission \(item.id)\nTest \(probe.text)\nEvidence \(evidence.text)")
                }.desktopAction(.primary).disabled(!current || model.conversationHeld)
            }
        }.padding(.leading, 14)
    }
}

private struct ConversationEntry: Identifiable {
    let id: Int64
    let heading: String
    let text: String
    var message: J = .null
    var manifestID = ""

    init?(event: J) {
        let payload = event["payload"]
        guard let sequence = event["sequence"].number else { return nil }
        id = sequence
        switch event["kind"].text {
        case "tool_activity":
            heading = "Tool summary"
            var summary = [payload["type"].readable, payload["phase"].readable].filter { !$0.isEmpty }
            if let code = payload["exit_code"].number { summary.append("Exit \(code)") }
            if payload["native_permission_error"].flag { summary.append("Permission denied") }
            text = summary.joined(separator: " · ")
        case "turn_completed":
            heading = "Turn outcome"
            text = payload["status"].readable
        case "error":
            heading = "Conversation error"
            text = "Check the recorded outcome before continuing."
        default: return nil
        }
    }

    init(message: J, manifest: String?) {
        self.message = message
        id = message["first_sequence"].number ?? 0
        heading = message["source"]["kind"] == "user" ? "You" : "Assistant"
        text = message["text"].text
        manifestID = manifest ?? ""
    }
}

private struct ConversationHistory {
    var key: J = .null
    var detail: J = .null
    var messages: [J] = []
    var summaries: [ConversationEntry] = []
    var manifests: [String: String] = [:]
    var through: Int64 = 0

    var entries: [ConversationEntry] = []
    var conversation: J { detail["conversation"] }

    func matches(_ target: J) -> Bool {
        guard !target.isNull else { return true }
        return target["kind"] == "conversation" && target["project_id"] == conversation["project_id"]
            && target["conversation_id"] == conversation["id"] && target["generation"] == conversation["generation"]
            && target["turn_id"] == conversation["active_turn_id"]
            && target["operation_id"] == detail["unresolved_operation_id"]
            && (target["request_id"].isNull || detail["requests"].items.contains {
                $0["generation"] == target["generation"] && $0["request_id"] == target["request_id"]
            })
    }

    mutating func append(_ page: J, project: String, link: ConversationLink, until end: Int64) throws {
        let item = page["conversation"], admission = page["admission"], profile = page["profile"]
        guard item.validSummary(project: project), item.id == link.id,
              link.generation.isEmpty || item["generation"].text == link.generation,
              link.admission.isEmpty || item["admission_id"].text == link.admission,
              link.probe == nil || item["is_probe"].flag == link.probe,
              item["admission_id"].text == admission.id, profile["project_id"].text == project,
              admission.hasIDs("profile_revision_id", "recorded_state"), admission["profile_revision_id"].text == profile.id,
              conversation.isNull || (item["generation"] == conversation["generation"] &&
                  item["admission_id"] == conversation["admission_id"] && page["profile"] == detail["profile"]),
              page.fields["unresolved_operation_id"] != nil,
              page["unresolved_operation"].flag == page["unresolved_operation_id"].isIdentifier,
              page["requests"].items.allSatisfy({ $0.hasIDs("generation", "method", "state") &&
                  validText($0["request_id"].text, limit: 256) })
        else { throw DesktopError.stale }
        detail = page
        for event in page["events"].items {
            guard through < end else { break }
            guard event["sequence"].number == through + 1 else { throw DesktopError.invalid }
            through += 1
            if let entry = ConversationEntry(event: event) { summaries.append(entry) }
            if event["kind"] == "user_message", event["payload"]["knowledge_manifest_id"].isIdentifier,
               event["operation_id"].isIdentifier {
                manifests[event["operation_id"].text] = event["payload"]["knowledge_manifest_id"].text
            }
        }
        guard through == end || (page["has_more"].flag && !page["events"].items.isEmpty &&
            page["next_after"].number == through) else { throw DesktopError.stale }
    }

    mutating func accept(_ projection: J, link: ConversationLink) throws {
        var seen = Set<String>()
        for message in projection["messages"].items {
            let source = message["source"]
            guard source["conversation_id"].text == link.id, message["id"].isDigest,
                  message["content_hash"].isDigest, seen.insert(message.id).inserted,
                  let start = message["first_sequence"].number, let end = message["last_sequence"].number,
                  start > 0, start <= end, end <= through,
                  source["kind"] == "user" ? source["operation_id"].isIdentifier :
                    (source["kind"] == "assistant" && (!message["selectable"].flag || source.hasIDs("turn_id", "item_id")))
            else { throw DesktopError.invalid }
        }
        messages = projection["messages"].items
        let records = messages.map { ConversationEntry(message: $0, manifest: manifests[$0["source"]["operation_id"].text]) }
        entries = (records + summaries).sorted { $0.id < $1.id }
    }
}

@MainActor
private struct ConversationThread: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let project: String
    let link: ConversationLink
    let key: J
    let receipt: J
    @Binding var input: String
    @Binding var writingNote: J
    let send: (J, String, String) -> Void
    @State private var history = ConversationHistory()
    @State private var failure = ""
    @State private var search = ""
    @State private var selected: [String: String] = [:]
    @State private var linkOnly = false
    @State private var useFirstSelectedMessage = false

    private var canCreateTasks: Bool { model.state.canAddTask(to: project) }
    private var projectArchived: Bool { model.state.row("projects", project)["archived"].flag }

    private var conversation: J { history.conversation }
    private var ready: Bool {
        history.key == key && key["context"] == model.conversationKey && !conversation.isNull &&
            failure.isEmpty && history.matches(model.target) && !model.busy
    }
    private var actionable: Bool {
        ready && !conversation["is_probe"].flag && conversation["binding_valid"].flag &&
            !history.detail["unresolved_operation"].flag && history.detail["admission"]["recorded_state"] == "active"
    }
    private var idle: Bool {
        actionable && conversation["state"] == "idle" && conversation["active_turn_id"].isNull
    }
    private var live: Bool { conversation["reservation_state"] == "running" && conversation["session_id"].isIdentifier }
    private var running: Bool {
        actionable && live && conversation["state"] == "running" && conversation["active_turn_id"].isIdentifier
    }
    private var canReconcile: Bool {
        ready && conversation["session_id"].isIdentifier && conversation["reservation_state"] != "running" &&
            ["recovery_required", "history_only", "idle", "stopping"].contains(conversation["state"].text)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !writingNote.isNull {
                ScrollView {
                    ConversationNoteDraft(model: model, project: project, message: writingNote,
                                          enabled: ready && history.messages.contains(writingNote)) { writingNote = .null }
                }.frame(maxHeight: noteEditorHeight).layoutPriority(1)
            }
            if !failure.isEmpty {
                Text(verbatim: failure).foregroundColor(studio.colors.bad)
                Text("Refresh history or select a conversation again. No replacement was opened.")
            } else if conversation.isNull || !history.matches(model.target) {
                ProgressView("Loading recorded messages…")
            } else {
                HStack {
                    Text(conversation["is_probe"].flag ? "Chat test" : "Conversation").font(.title2.bold())
                    StudioBadge(conversation["state"].readable)
                    Spacer()
                    if !ready { ProgressView().controlSize(.small) }
                }
                controls
                timeline
            }
        }
        .task(id: key) { await load(key) }
    }

    private func load(_ origin: J) async {
        guard !model.busy else { return }
        failure = ""
        do {
            guard validText(link.id, limit: 128), model.target.isNull || model.state["attention"].items.contains(where: {
                $0["target"] == model.target
            }) else { throw DesktopError.stale }
            let projection = try await model.conversationRead(["action": "messages", "conversation_id": .string(link.id)], project: project)
            var next = history
            guard let end = projection["through_sequence"].number, end >= next.through, end <= 4096 else { throw DesktopError.stale }
            // The message watermark bounds paging even while a provider is still writing.
            repeat {
                let page = try await model.conversationRead(["action": "detail", "conversation_id": .string(link.id),
                                                             "after": .int(next.through)], project: project)
                try next.append(page, project: project, link: link, until: end)
            } while next.through < end
            try next.accept(projection, link: link)
            guard !Task.isCancelled, origin["context"] == model.conversationKey else { return }
            guard next.matches(model.target) else { throw DesktopError.stale }
            next.key = origin
            history = next
        } catch is CancellationError {
        } catch {
            if !Task.isCancelled { failure = error.localizedDescription }
        }
    }

    private var controls: some View {
        VStack(alignment: .leading, spacing: 5) {
            if conversation["is_probe"].flag && history.detail["admission"]["recorded_state"] == "proven" {
                Text("Test passed. Review the reply below, then open Set up chat and choose Enable chat.")
            } else if !conversation["binding_valid"].flag || conversation["state"] == "history_only" {
                Text("History only. Start a new conversation with a verified profile.")
            } else if history.detail["unresolved_operation"].flag || conversation["state"] == "recovery_required" {
                Text("Check request status, then refresh history. Checking whether Codex stopped won’t tell you if your message arrived.")
            } else if history.detail["admission"]["recorded_state"] != "active" && !conversation["is_probe"].flag {
                Text("This profile is no longer active. Open Set up chat.")
            }
            if idle && conversation["reservation_state"] == "released" {
                Text(verbatim: conversationAccess("resume")).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                if running {
                    Button("Stop reply…") {
                        control("interrupt_turn", "Stop reply", "Stop this reply and keep the session reserved for follow-up.")
                    }.desktopAction(.secondary)
                }
                if idle && live {
                    Button("Disconnect Codex…") {
                        control("disconnect_idle", "Disconnect Codex", "Stop the idle agent. Ready tasks may start when the slot opens if this project starts queued tasks automatically.")
                    }
                }
                if idle && conversation["reservation_state"] == "released" {
                    Button("Resume conversation…") {
                        control("resume", "Resume conversation", "The service checks history and profile access again. This adds no message or notes.")
                    }.desktopAction(.primary)
                }
                if canReconcile && model.pending == nil {
                    Button("Check whether Codex stopped…") {
                        control("reconcile", "Check whether Codex stopped", "Verify process exit before releasing capacity. This will not resend input.")
                    }
                }
            }.disabled(model.conversationHeld)
            if canReconcile, let title = model.conversationRepairTitle(receipt: receipt, current: conversation) {
                Button(title + "…") {
                    guard canReconcile else { return }
                    model.reviewConversationRepair(receipt: receipt, current: conversation)
                }
            }
            if canReconcile || history.detail["unresolved_operation"].flag || conversation["state"] == "recovery_required" {
                recoveryLinks
            }
        }
    }

    private var recoveryLinks: some View {
        let records = model.state["recovery"].items.filter {
            conversation["session_id"].isIdentifier && $0["session_id"] == conversation["session_id"] &&
                $0["state"] == "attention_required"
        }
        return HStack {
            ForEach(records, id: \.id) { record in
                if let item = model.state["attention"].items.first(where: {
                    let target = $0["target"]
                    return target["kind"] == "recovery_record" && target["project_id"].text == project &&
                        target["recovery_id"].text == record.id && target["attempt_id"] == record["attempt_id"]
                }) {
                    Button("Review recovery in Needs you") { model.navigate(.decisions, target: item["target"]) }
                        .disabled(!ready)
                }
            }
            Button("Open Diagnostics") { model.navigate(.diagnostics) }
        }
    }

    private func control(_ action: String, _ title: String, _ effect: String) {
        guard ready, !model.conversationHeld else { return }
        var op: J = ["action": .string(action), "operation_id": .string(UUID().uuidString), "conversation_id": .string(link.id)]
        if action == "interrupt_turn" || action == "disconnect_idle" {
            op["expected_session_id"] = conversation["session_id"]
            op["expected_generation"] = conversation["generation"]
        }
        if action == "interrupt_turn" { op["expected_turn_id"] = conversation["active_turn_id"] }
        let session = conversation["session_id"].text
        let turn = conversation["active_turn_id"].text
        send(op, title, effect + "\nConversation \(link.id)\nSession \(session)\nGeneration \(conversation["generation"].text)" +
             (turn.isEmpty ? "" : "\nTurn " + turn))
    }

    private var timeline: some View {
        let entries = history.entries.filter {
            search.isEmpty || $0.heading.localizedCaseInsensitiveContains(search) || $0.text.localizedCaseInsensitiveContains(search)
        }
        return ScrollViewReader { proxy in
            TextField("Search messages and tool summaries", text: $search).desktopFind(priority: 1)
            HStack {
                Button("First") { proxy.scrollTo("first", anchor: .top) }
                Button("Latest") { proxy.scrollTo("latest", anchor: .bottom) }
                if !search.isEmpty { Text("\(entries.count) matches") }
                Spacer()
                if !conversation["is_probe"].flag {
                    if !projectArchived {
                        Button("Task sources (\(selected.count))") { proxy.scrollTo("sources", anchor: .top) }
                    }
                    Button("Message") { proxy.scrollTo("compose", anchor: .bottom) }
                }
            }.controlSize(.small)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    sessionInfo.studioCard().id("first")
                    if entries.isEmpty { Text(search.isEmpty ? "No recorded messages yet." : "No matches.") }
                    ForEach(entries) { entry in
                        row(entry)
                    }
                    Divider().id("latest")
                    if !conversation["is_probe"].flag {
                        if canCreateTasks {
                            promotion.studioCard().id("sources")
                        } else if projectArchived {
                            Text("This project is archived. You can’t create tasks from this conversation.")
                                .foregroundColor(studio.muted)
                        } else {
                            VStack(alignment: .leading, spacing: 8) {
                                Text("Finish project setup to create tasks from this conversation.")
                                Button("Finish setup") { model.openProjectSetup() }
                            }.id("sources")
                        }
                        ConversationComposer(model: model, project: project, binding: conversation,
                                             action: conversation["state"] == "running" ? "steer" : "submit",
                                             input: $input, ready: running || (idle && live), send: send)
                            .studioCard().id("compose")
                    }
                }.padding(.trailing, 8)
            }.accessibilityLabel("Recorded conversation history")
        }
    }

    private var sessionInfo: some View {
        let profile = history.detail["profile"]
        let requests = history.detail["requests"].items
        return VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: "\(profile["model"].text) · \(profile["effort"].text) · \(conversation["created_at"].localTime)")
            Text("History may be incomplete. It includes tool summaries only.").foregroundColor(studio.muted)
            StudioDisclosure("Retained session and profile") {
                VStack(alignment: .leading) {
                    Text(verbatim: "Conversation " + link.id)
                    Text(verbatim: "Generation " + conversation["generation"].text)
                    Text(verbatim: "Session \(conversation["session_id"].text) · \(conversation["reservation_state"].readable)")
                    if conversation["active_turn_id"].isIdentifier { Text(verbatim: "Turn " + conversation["active_turn_id"].text) }
                    if history.detail["unresolved_operation"].flag {
                        Text(verbatim: "Unresolved request " + history.detail["unresolved_operation_id"].text)
                    }
                    Text(verbatim: "Admission \(conversation["admission_id"].text) · \(history.detail["admission"]["recorded_state"].readable)")
                    Text(verbatim: "Profile \(profile.id)\n" + profile["instructions"].text)
                }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            if !requests.isEmpty {
                StudioDisclosure("Denied or unsupported requests (\(requests.count))") {
                    Text("Recorded requests grant no permission. Answer text questions with a follow-up.")
                    ForEach(requests.indices, id: \.self) { index in
                        let request = requests[index]
                        Text(verbatim: "\(request["method"].text) · \(request["state"].readable)")
                    }
                }
            }
        }.font(.callout)
    }

    private func row(_ entry: ConversationEntry) -> some View {
        let message = entry.message
        let mine = message["source"]["kind"] == "user"
        return VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: entry.heading).font(.headline)
            Text(verbatim: entry.text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            ReportLinks(model: model, source: nil, text: entry.text)
            if !message.isNull && !message["selectable"].flag {
                Text("This message is incomplete or unconfirmed. You can’t attach it to a task.").font(.caption)
            } else if message["selectable"].flag {
                HStack {
                    if !conversation["is_probe"].flag && canCreateTasks {
                        Toggle("Task source", isOn: Binding(get: { selected[message.id] == message["content_hash"].text }, set: { value in
                            selected[message.id] = value ? message["content_hash"].text : nil
                            linkOnly = false
                            useFirstSelectedMessage = false
                        })).accessibilityLabel("Include message \(entry.id) from \(entry.heading) as a task source")
                    }
                    Button("Draft a note") { writingNote = message }.desktopAction(.navigation)
                        .disabled(!writingNote.isNull || model.conversationHeld)
                        .accessibilityLabel("Draft a note from message \(entry.id)")
                }.disabled(!ready)
                StudioDisclosure("Source details") {
                    Text(verbatim: "Message \(message.id)\nContent hash \(message["content_hash"].text)\n\(message["coverage"].readable)")
                        .font(.caption).textSelection(.enabled)
                }
            }
            if !entry.manifestID.isEmpty {
                ConversationManifest(model: model, project: project, message: message, id: entry.manifestID)
            }
        }
        .padding(studio.gap)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(mine ? studio.colors.soft : studio.colors.paper, in: RoundedRectangle(cornerRadius: 12))
        .padding(mine ? .leading : .trailing, studio.inset)
    }

    private var promotion: some View {
        let sources = history.messages.filter { $0["selectable"].flag && selected[$0.id] == $0["content_hash"].text }
        let bytes = sources.reduce(0) { $0 + $1["text"].text.utf8.count }
        let changed = sources.count != selected.count
        let exceeds = sources.count > 16 || bytes > 24576
        let firstUserMessage = sources.first { $0["source"]["kind"] == "user" }
        return VStack(alignment: .leading, spacing: 6) {
            Text("Create task from conversation").font(.headline)
            Text("The task links to this chat. Selected messages are references. You can copy the first message you wrote in the selection into the task request.")
            if changed {
                Text("A selected message changed or is unavailable. Clear the selection and review current messages.").foregroundColor(studio.colors.bad)
            } else if sources.isEmpty {
                Toggle("Link this conversation without excerpts", isOn: $linkOnly)
                if linkOnly { Text("The task starts blank. No message text is copied.").foregroundColor(studio.muted) }
            } else {
                Text("\(sources.count) / 16 messages · \(bytes) / 24576 bytes")
                if exceeds { Text("Remove messages to stay within both limits.").foregroundColor(studio.colors.bad) }
                StudioDisclosure("Review selected excerpts") {
                    ForEach(sources, id: \.id) { message in
                        VStack(alignment: .leading) {
                            Text(message["source"]["kind"] == "user" ? "You" : "Assistant").font(.headline)
                            Text(verbatim: message["text"].text).textSelection(.enabled)
                            ReportLinks(model: model, source: nil, text: message["text"].text)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                if let firstUserMessage {
                    Toggle("Use my first selected message as the task request", isOn: $useFirstSelectedMessage)
                    if useFirstSelectedMessage {
                        Text(verbatim: firstUserMessage["text"].text).textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            HStack {
                Button("Review task draft…") {
                    guard canCreateTasks, ready, !changed, !exceeds, !sources.isEmpty || linkOnly else { return }
                    let request: J = useFirstSelectedMessage ? firstUserMessage?["text"] ?? "" : ""
                    var draft: J = ["project_id": .string(project),
                                    "source": ["conversation_id": .string(link.id), "messages": .array(sources.map(\.sourcePair))],
                                    "previews": .array(sources), "original_request": request]
                    if sources.isEmpty { draft["link_only"] = true }
                    model.promote(draft)
                }.desktopAction(.secondary).disabled(!ready || changed || exceeds || (sources.isEmpty && !linkOnly))
                Button("Clear selection") { selected.removeAll(); linkOnly = false; useFirstSelectedMessage = false }
            }
        }
    }
}

private struct ConversationNote: Identifiable {
    let revision: J
    let observation: J
    let version: J
    var acknowledged = false

    var id: String { revision["entry_id"].text }
    var warning: Bool { ["needs_revalidation", "source_unavailable"].contains(observation["state"].text) }
    var restored: Bool { !observation["restore_operation_id"].isNull }
    var selector: J {
        ["entry_id": revision["entry_id"], "revision_id": revision["id"], "expected_entry_version": version,
         "observation_fingerprint": observation["fingerprint"], "acknowledged_warning": .bool(acknowledged)]
    }
}

private struct ConversationAttachment {
    let request: J
    let preview: J
    let summary: String

    var operation: J { request["consumer"]["operation"] }
    var mutation: J {
        ["action": "with_knowledge", "operation_id": operation["operation_id"], "operation": operation,
         "project_id": request["project_id"], "expected_consumer_version": request["expected_consumer_version"],
         "selection": request["selection"], "preview_fingerprint": preview["fingerprint"]]
    }

    init(request: J, preview: J) throws {
        let block = preview["block"].text
        let items = preview["items"].items
        guard preview["requires_consumer_validation"] == false, preview["fingerprint"].isDigest,
              preview["block_hash"].text == desktopDigest(block), preview["block_limit"] == 8192,
              let size = preview["block_serialized_bytes"].number, (1...8192).contains(size),
              !items.isEmpty, items.count <= 16, items.map({ $0["selection"] }) == request["selection"].items,
              preview["selected_count"].number == Int64(items.count),
              let content = try? JSONDecoder().decode(J.self, from: Data(block.utf8)),
              !content["warning"].text.isEmpty else { throw DesktopError.invalid }
        let entries = content["entries"].items
        guard !entries.isEmpty, preview["included_count"].number == Int64(entries.count),
              preview["omitted_count"].number == Int64(items.count - entries.count) else { throw DesktopError.invalid }
        var lines = ["\(entries.count) included · \(items.count - entries.count) omitted · \(size) / 8192 bytes", content["warning"].text]
        var index = 0
        for item in items {
            let selection = item["selection"]
            let revision = selection["revision_id"].text
            switch item["disposition"].text {
            case "included":
                guard index < entries.count else { throw DesktopError.invalid }
                let entry = entries[index]
                guard entry["revision_id"] == selection["revision_id"], entry["entry_id"] == selection["entry_id"],
                      entry["warning"] == item["warning"], entry["freshness"] == item["freshness"],
                      !entry["title"].text.isEmpty, !entry["statement"].text.isEmpty else { throw DesktopError.invalid }
                lines.append("Included · \(entry["title"].text) · \(revision)\n" + entry["statement"].text)
                index += 1
            case "omitted_byte_limit": lines.append("Not included because it didn’t fit · " + revision)
            default: throw DesktopError.invalid
            }
            if !item["warning"].text.isEmpty { lines.append(item["warning"].text) }
        }
        guard index == entries.count else { throw DesktopError.invalid }
        self.request = request
        self.preview = preview
        summary = lines.joined(separator: "\n\n")
    }
}

@MainActor
private struct ConversationComposer: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let project: String
    let binding: J
    let action: String
    @Binding var input: String
    let ready: Bool
    let send: (J, String, String) -> Void
    @State private var notes: [ConversationNote] = []
    @State private var query = ""
    @State private var hits: [J] = []
    @State private var after: J = .null
    @State private var searched = false
    @State private var attachment: ConversationAttachment?
    @State private var confirmed = false
    @State private var failure = ""
    @State private var work: Task<Void, Never>?

    private var title: String {
        switch action {
        case "start": return "Start conversation"
        case "steer": return "Guide current reply"
        default: return "Send follow-up"
        }
    }
    private var canSend: Bool {
        ready && !model.conversationHeld && work == nil && validText(input) &&
            notes.allSatisfy { !$0.restored && (!$0.warning || $0.acknowledged) }
    }
    private var context: J { [model.conversationKey, binding, .string(action), .bool(ready)] }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(action == "start" ? "Your question" : action == "steer" ? "Guide this reply" : "Your message").font(.headline)
            TextEditor(text: Binding(get: { input }, set: { invalidate(); input = $0 }))
                .frame(height: 100).padding(6)
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(studio.border))
                .accessibilityLabel("Conversation message")
                .disabled(model.pending?.recovery == .conversation)
            Text("\(input.utf8.count) / 12288 bytes · Answer text questions with a follow-up.").font(.caption)
            StudioDisclosure("Project notes (\(notes.count) / 16)") {
                noteSearch
                ForEach(notes) { note in selectedNote(note) }
            }.disabled(work != nil || model.conversationHeld || !ready)
            if !notes.isEmpty {
                Button("Preview notes for this message") { preview() }.disabled(!canSend)
                if let attachment {
                    Text(verbatim: attachment.summary).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    Toggle("I reviewed which note versions will be sent and which will be left out.", isOn: $confirmed)
                }
            }
            if !failure.isEmpty { Text(verbatim: failure).foregroundColor(studio.colors.bad) }
            if work != nil { ProgressView("Checking notes…").controlSize(.small) }
            if ready {
                Text(verbatim: conversationAccess(action)).font(.callout).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button(title + "…") { review() }
                    .desktopAction(.primary)
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(!canSend || (!notes.isEmpty && (attachment == nil || !confirmed)))
                if !ready && action != "start" { Text("Wait for the reply to start or resume this chat if available.").font(.caption) }
            }
        }
        .onChange(of: context) { _ in invalidate() }
        .onChange(of: model.pending?.id) { _ in
            guard let request = model.pending, request.projectID == project, request.recovery == .conversation,
                  let wrapper = request.request?.body?["operation"], wrapper["action"] == "with_knowledge" else { return }
            let operation = wrapper["operation"]
            if (action == "start" ? operation["admission_id"] : operation["conversation_id"]) == binding["id"] {
                notes = []
            }
        }
        .onDisappear { invalidate() }
    }

    private var noteSearch: some View {
        VStack(alignment: .leading) {
            Text("Choose approved project notes for this message. They don’t grant access.")
            HStack {
                TextField("Search approved notes", text: $query).desktopFind()
                    .onChange(of: query) { _ in hits = []; after = .null; searched = false }
                Button("Search") { findNotes(after: .null) }.disabled(query.utf8.count > 512)
            }
            if searched && hits.isEmpty { Text("No approved notes found.") }
            ForEach(hits, id: \.noteRevision) { hit in
                HStack {
                    Text(verbatim: hit["title"].text).lineLimit(2)
                    Spacer()
                    Button("Add") { add(hit) }
                        .accessibilityLabel("Add " + hit["title"].text)
                        .disabled(notes.count == 16 || notes.contains(where: { $0.id == hit["entry"].id }))
                }
            }
            if after.isIdentifier { Button("Load more notes") { findNotes(after: after) } }
        }
    }

    private func selectedNote(_ note: ConversationNote) -> some View {
        let name = note.revision["title"].text
        let fact = note.observation
        return VStack(alignment: .leading, spacing: 5) {
            Divider()
            Text(verbatim: name).font(.headline)
            Text(verbatim: note.revision["statement"].text).textSelection(.enabled)
            Text(verbatim: "Revision \(note.revision.id) · \(fact["state"].readable) · \(fact["checked_at"].localTime)").font(.caption)
            StudioDisclosure("Source identities") {
                ForEach(note.revision["sources"].items.indices, id: \.self) { index in
                    let source = note.revision["sources"].items[index]
                    Text(verbatim: "\(source["selector"]["kind"].readable) · \(source["identity_hash"].text)\nContent \(source["content_hash"].text)")
                        .font(.caption).textSelection(.enabled)
                }
            }
            if note.restored {
                Text("Check this restored note again in Memory before attaching it.")
            } else if note.warning {
                Text(verbatim: fact["sources"].items.map { $0["reason"].text }.joined(separator: "\n"))
                if let omitted = fact["sources_omitted"].number { Text("Details omitted for \(omitted) sources.") }
                Toggle("I understand this note may be out of date.", isOn: Binding(get: { note.acknowledged }, set: { value in
                    guard let index = notes.firstIndex(where: { $0.id == note.id }) else { return }
                    invalidate()
                    notes[index].acknowledged = value
                }))
            }
            HStack {
                Button("Remove") { invalidate(); notes.removeAll { $0.id == note.id } }.accessibilityLabel("Remove " + name)
                Button("Move up") {
                    guard let index = notes.firstIndex(where: { $0.id == note.id }), index > 0 else { return }
                    invalidate()
                    notes.swapAt(index, index - 1)
                }.disabled(notes.first?.id == note.id).accessibilityLabel("Move up " + name)
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func invalidate() {
        work?.cancel()
        work = nil
        attachment = nil
        confirmed = false
        failure = ""
    }

    private func check(_ operation: @escaping @MainActor () async throws -> Void) {
        guard work == nil else { return }
        failure = ""
        work = Task { @MainActor in
            defer { if !Task.isCancelled { work = nil } }
            do {
                try Task.checkCancellation()
                try await operation()
            } catch {
                guard !Task.isCancelled else { return }
                attachment = nil
                confirmed = false
                failure = "Refresh history and check the selected revisions before previewing again. " + error.localizedDescription
            }
        }
    }

    private func findNotes(after cursor: J) {
        let text = query
        check {
            let search: J = ["query": .string(text), "include_drafts": false, "include_archived": false,
                             "after_entry_id": cursor, "limit": 50]
            let result = try await model.noteRead(["kind": "search", "search": search], project: project)
            guard text == query else { return }
            var rows: [J] = cursor.isNull ? [] : hits
            var ids = Set(rows.map { $0["entry"].id })
            guard case .array(let matches) = result, matches.count <= 50 else { throw DesktopError.invalid }
            for hit in matches {
                let entry = hit["entry"]
                guard entry["project_id"].text == project, entry["id"].isIdentifier, entry["archived_at"].isNull,
                      ids.insert(entry.id).inserted, hit["revision_id"].isIdentifier, entry["approved_revision_id"] == hit["revision_id"],
                      (entry["version"].number ?? 0) > 0, !hit["title"].text.isEmpty else { throw DesktopError.invalid }
                rows.append(hit)
            }
            hits = rows
            after = matches.count == 50 ? matches.last?["entry"]["id"] ?? .null : .null
            searched = true
        }
    }

    private func add(_ hit: J) {
        invalidate()
        check {
            let entry = hit["entry"]
            let revisionID = hit["revision_id"]
            var read: J = ["kind": "revision", "entry_id": entry["id"], "revision_id": revisionID]
            let revision = try await model.noteRead(read, project: project)
            read["kind"] = "freshness"
            let fact = try await model.noteRead(read, project: project)
            guard revision["entry_id"] == entry["id"], revision["id"] == revisionID, revision["title"] == hit["title"],
                  fact["revision_id"] == revisionID, fact["fingerprint"].isIdentifier, revision["content_hash"].isDigest,
                  ["verified", "needs_revalidation", "source_unavailable", "user_assertion"].contains(fact["state"].text),
                  !notes.contains(where: { $0.id == entry.id }), notes.count < 16 else { throw DesktopError.stale }
            notes.append(ConversationNote(revision: revision, observation: fact, version: entry["version"]))
        }
    }

    private func message(id: J) -> J {
        var operation: J = ["action": .string(action), "operation_id": id, "input": .string(input)]
        if action == "start" { operation["admission_id"] = binding["id"] }
        else { operation["conversation_id"] = binding["id"] }
        if action == "steer" { operation["expected_turn_id"] = binding["active_turn_id"] }
        return operation
    }

    private func consumerVersion() async throws -> J {
        if action == "start" { return 0 }
        let value = try await model.noteRead(["kind": "conversation_consumer", "conversation_id": binding["id"]], project: project)
        guard value["conversation_id"] == binding["id"], value["generation"] == binding["generation"],
              value["active_turn_id"] == binding["active_turn_id"], value["state"] == binding["state"],
              value["binding_valid"].flag, (value["expected_consumer_version"].number ?? -1) >= 0
        else { throw DesktopError.stale }
        return value["expected_consumer_version"]
    }

    private func preview() {
        guard canSend, !notes.isEmpty else { return }
        let origin = context
        let operation = message(id: attachment?.operation["operation_id"] ?? .string(UUID().uuidString))
        invalidate()
        check {
            let version = try await consumerVersion()
            let consumer: J = ["kind": "conversation", "operation_kind": .string(action),
                               "conversation_id": operation["conversation_id"], "operation": operation]
            let request: J = ["project_id": .string(project), "consumer": consumer, "user_text": operation["input"],
                              "expected_consumer_version": version, "selection": .array(notes.map(\.selector))]
            let value = try await model.read("/api/knowledge/preview", body: request)
            try Task.checkCancellation()
            guard context == origin, request["selection"].items == notes.map(\.selector),
                  input.utf8.elementsEqual(operation["input"].text.utf8) else { throw DesktopError.stale }
            let reviewed = try ConversationAttachment(request: request, preview: value)
            for (item, note) in zip(value["items"].items, notes) {
                guard item["content_hash"] == note.revision["content_hash"], item["freshness"] == note.observation["state"]
                else { throw DesktopError.stale }
            }
            attachment = reviewed
        }
    }

    private func review() {
        guard canSend else { return }
        let origin = context
        let target = action == "start" ? "Admission \(binding.id)" :
            "Conversation \(binding.id)\nGeneration \(binding["generation"].text)" +
            (action == "steer" ? "\nTurn " + binding["active_turn_id"].text : "")
        let detail = target + "\n\n" + input
        if notes.isEmpty {
            send(message(id: .string(UUID().uuidString)), title, detail)
        } else if let attachment, confirmed {
            check {
                let version = try await consumerVersion()
                try Task.checkCancellation()
                guard context == origin, version == attachment.request["expected_consumer_version"],
                      attachment.operation == message(id: attachment.operation["operation_id"]),
                      input.utf8.elementsEqual(attachment.operation["input"].text.utf8),
                      attachment.request["selection"].items == notes.map(\.selector),
                      self.attachment?.preview == attachment.preview, confirmed else { throw DesktopError.stale }
                send(attachment.mutation, title, detail + "\n\n" + attachment.summary)
            }
        }
    }
}

@MainActor
private struct ConversationManifest: View {
    @ObservedObject var model: DesktopModel
    let project: String
    let message: J
    let id: String
    @State private var expanded = false
    @State private var summary = ""

    var body: some View {
        StudioDisclosure("Attached project notes", isExpanded: $expanded) {
            VStack(alignment: .leading) {
                Text(message["selectable"].flag ? "These notes were delivered. We can’t tell whether Codex used them." :
                        "Reserved input. Check the original request to confirm delivery.")
                if summary.isEmpty { ProgressView("Reading notes…") }
                else { Text(verbatim: summary).textSelection(.enabled) }
            }
        }
        .task(id: [J.bool(expanded), .string(id), model.conversationKey]) {
            guard expanded else { return }
            do {
                let manifest = try await model.noteRead(["kind": "manifest", "manifest_id": .string(id)], project: project)
                let request = manifest["request"], binding = manifest["binding"], source = message["source"]
                let consumer = request["consumer"], operation = consumer["operation"]
                guard manifest.id == id, manifest["project_id"].text == project, request["project_id"].text == project,
                      binding["kind"] == "conversation_operation", source["kind"] == "user",
                      binding["operation_id"] == source["operation_id"], binding["operation_id"] == operation["operation_id"],
                      consumer["kind"] == "conversation", consumer["operation_kind"] == operation["action"],
                      operation["action"] == "start" || operation["conversation_id"] == source["conversation_id"]
                else { throw DesktopError.invalid }
                summary = try ConversationAttachment(request: request, preview: manifest["preview"]).summary
            } catch is CancellationError {
            } catch {
                if !Task.isCancelled { summary = "Could not verify the attached notes. Refresh history and try again." }
            }
        }
    }
}

@MainActor
private struct ConversationNoteDraft: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let project: String
    let message: J
    let enabled: Bool
    let close: () -> Void
    @State private var title = ""
    @State private var statement = ""
    @State private var category = "note"
    @State private var tags = ""
    @State private var discarding = false

    private var dirty: Bool { !title.isEmpty || !statement.isEmpty || category != "note" || !tags.isEmpty }

    private var labels: [String] {
        tags.split(separator: ",").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Draft a project note from this message", systemImage: "note.text").font(.headline)
            if !enabled { Text("Wait for the exact source to refresh. Copy your edits if it is unavailable.") }
            TextField("Note title", text: $title).accessibilityLabel("Note title")
            Text("Statement · \(statement.utf8.count) / 8192 bytes")
            TextEditor(text: $statement).frame(height: 80).accessibilityLabel("Knowledge statement")
            TextField("Category", text: $category).accessibilityLabel("Category")
            TextField("Tags separated by commas", text: $tags).accessibilityLabel("Tags separated by commas")
            HStack {
                Button("Cancel") {
                    if dirty { discarding = true } else { close() }
                }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                Button("Save note draft…") { save() }
                    .desktopAction(.primary)
                    .disabled(!enabled || model.conversationHeld || !validText(title, limit: 256) ||
                        !validText(statement, limit: 8192) || !validText(category, limit: 64) ||
                        labels.count > 16 || !labels.allSatisfy { validText($0, limit: 64) })
            }
        }
        .textFieldStyle(.roundedBorder)
        .padding(studio.gap)
        .background(studio.colors.paper, in: RoundedRectangle(cornerRadius: 12))
        .protectEdits(model, name: "note", when: dirty)
        .alert("Discard this note?", isPresented: $discarding) {
            Button("Keep editing", role: .cancel) {}
            Button("Discard changes", role: .destructive, action: close)
        }
    }

    private func save() {
        guard enabled, model.projectID == project, message["selectable"].flag else { return }
        let source: J = ["conversation_id": message["source"]["conversation_id"], "messages": [message.sourcePair]]
        let note: J = ["title": .string(title), "statement": .string(statement), "category": .string(category),
                       "tags": .array(labels.map(J.string)), "sources": [["kind": "conversation", "source": source]]]
        let mutation: J = ["kind": "draft", "entry_id": .null, "expected_version": .null, "body": note]
        let request: J = ["operation_id": .string(UUID().uuidString), "project_id": .string(project), "mutation": mutation]
        model.submit("/api/knowledge/command", body: ["kind": "mutate", "request": request], confirm: "Save note draft",
                     detail: "Save an unapproved draft in \(model.project["display_name"].text). Review it in Memory before agents can use it.\n\(title) · \(category)\n\(labels.joined(separator: ", "))\n\(statement)\n\nSource message \(message.id)\n\(message["text"].text)") { _ in
            close()
        }
    }
}
