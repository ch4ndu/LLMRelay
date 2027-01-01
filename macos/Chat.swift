import SwiftUI

@MainActor
extension DesktopModel {
    func chatBlock(typing: Bool = false) -> String? {
        if chatClient == nil { return "Reconnect to check Chat." }
        if !storageAvailable || !formsAvailable { return "Check local storage before continuing." }
        if pending != nil { return "Check the saved request first." }
        if !typing && !terminalOwner.isEmpty { return "Disconnect the terminal first." }
        if workspaceIndex.restoreHeld { return "Review the restore hold in Diagnostics first." }
        if editingIdeaID != nil || ticketHasEdits || ChangesWindow.editing != nil || addProjectRequest != nil ||
            workspaceSetup != nil || preparation != nil || preparingCreation != nil {
            return "Finish open edits or preparation first."
        }
        return nil
    }

    func chatContextMatches(_ request: DesktopRequest) -> Bool {
        guard request.chatCommand, let body = request.body, chatBlock() == nil else { return false }
        if request.kind == "limits" { return page == .overview && settingsSection == .chats }
        guard page == .chat else { return false }
        if request.kind == "open" {
            return state["chat"]["available"].flag && chatTarget == nil &&
                (body["project_id"].isNull || body["project_id"].text == projectID)
        }
        guard let chatTarget else { return false }
        return chatTarget.id == body["chat_id"].text && chatTarget.epoch == body["epoch"].text && !hasOpenWork
    }

    func showChats(project: String, target: ChatTarget? = nil) {
        guard state["chat"].showsChat, !busy, terminalOwner.isEmpty, confirmation == nil else { return }
        if let target, target.row(in: state).isNull { showError(DesktopError.stale.localizedDescription); return }
        if page == .chat, projectID == project {
            guard chatTarget != target, canDiscardEdits() else { return }
        } else {
            openOverview(.chat, revision: binding.revision, project: project)
            guard page == .chat, projectID == project else { return }
        }
        chatTarget = target
    }

    func submitChat(_ command: J, title: String, detail: String, technicalDetail: String = "",
                    preview: J? = nil, success: ((J) -> Void)? = nil) {
        var body = command
        body["operation_id"] = .string(UUID().uuidString)
        let request = DesktopRequest(path: "/api/chat/command", body: body)
        guard !busy, confirmation == nil, chatContextMatches(request), request.chatReview(in: state) != nil else {
            showError(chatBlock() ?? DesktopError.stale.localizedDescription)
            return
        }
        submit(request.path, body: body, confirm: title, detail: detail, technicalDetail: technicalDetail,
               chatPreview: preview, onSuccess: success)
    }

    func changeChat(_ kind: String, row: J) {
        let target = ChatTarget(row)
        guard chatTarget == target, target.row(in: state).matches(row, "version", "state", "paused", "folder", "title")
        else { showError(DesktopError.stale.localizedDescription); return }
        var command = target.request(kind)
        command["expected_version"] = row["version"]
        let title: String
        var effect: String
        var lookup = ""
        switch kind {
        case "close":
            title = row["state"] == "held" ? "Retry close" : "Close chat"
            effect = "Stop Claude and end this conversation. Keep the recording. The folder stays reserved until exit is verified."
        case "pause":
            title = "Pause recording"
            effect = "Claude keeps running. New output will be missing from this recording until you resume."
        case "resume":
            title = "Resume recording"
            effect = "Save new terminal output, including any text Claude displays. Missing output stays missing. This does not start a session."
        case "delete_recording":
            guard row["state"] == "closed", target.row(in: state) == row else { showError(DesktopError.stale.localizedDescription); return }
            title = "Delete recording"
            effect = "Permanently remove \(chatBytes(row["used_bytes"])) of saved output from Argus Prime."
            if row.planThread.validPlanThread {
                lookup = row.planThread.planStatusCommand
                effect += "\n\nSaved plans and decisions remain. Without a linked Idea or task, this removes the last link to them in the app." +
                    "\nBefore deleting, open Technical details and choose Copy technical details. Keep the read-only command for this workspace." +
                    " It shows the latest plan. Add --version N for version N. For a custom workspace, insert --data-dir PATH after workflow."
            }
        default: return
        }
        submitChat(command, title: title, detail: [row["title"].text, row["folder"].text, effect, "Chat · " + row.id].joined(separator: "\n\n"),
                   technicalDetail: lookup)
    }
}

@MainActor
struct ChatView: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    @Environment(\.studio) private var studio
    @State private var search = ""
    @State private var inspecting = false

    private var chat: J { model.state["chat"] }
    private var rows: [J] {
        chat["rows"].items.filter {
            (model.projectID.isEmpty || $0["project_id"].text == model.projectID) &&
                (search.isEmpty || $0["title"].text.localizedCaseInsensitiveContains(search))
        }
    }

    var body: some View {
        let blocked = workspace.busy || workspace.shutdown != nil || workspace.folderReview != nil ||
            workspace.pendingDeletionReview != nil || model.confirmation != nil
        let covered = inspecting && model.terminalOwner.isEmpty
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: studio.gap) {
                if chat["available"].flag {
                    Button {
                        inspecting = false
                        model.showChats(project: model.projectID)
                    } label: {
                        Label("New chat", systemImage: "plus")
                    }.desktopAction(.primary).disabled(!model.terminalOwner.isEmpty || model.pending != nil)
                }
                Button { inspecting.toggle() } label: {
                    Label(covered ? "Close inspection" : "Inspect workspace", systemImage: "folder.badge.questionmark")
                }.desktopAction(.secondary).disabled(!model.terminalOwner.isEmpty)
                    .help(model.terminalOwner.isEmpty ? "Review this project’s checkouts without opening a chat" :
                        "Disconnect the terminal first")
                TextField("Find a chat", text: $search).desktopFind()
                Text("\(chat.chatActiveCount) of \(chat["open_limit"].number ?? 0) open across all folders")
                    .font(studio.secondary).foregroundColor(studio.muted)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                        if rows.isEmpty {
                            Text(search.isEmpty ? "No chats in this view." : "No matching chats.")
                            if !model.projectID.isEmpty {
                                Button("All projects") { model.showChats(project: "") }
                            }
                        }
                        ForEach(rows, id: \.id) { row in
                            let target = ChatTarget(row)
                            let selected = model.chatTarget == target
                            let project = model.state.row("projects", row["project_id"].text)
                            Button {
                                inspecting = false
                                model.showChats(project: model.projectID, target: target)
                            } label: {
                                VStack(alignment: .leading, spacing: studio.rowGap) {
                                    Text(verbatim: row["title"].text).fontWeight(.semibold).lineLimit(2)
                                    Text(verbatim: (project["display_name"].present ? project["display_name"].text : row["folder"].text))
                                        .lineLimit(1).truncationMode(.middle)
                                    Text(verbatim: row.chatProfile.chatModelLabel + " · " + row.chatStatus).font(studio.secondary).foregroundColor(studio.muted)
                                }.padding(studio.gap).frame(maxWidth: .infinity, alignment: .leading)
                                    .background(selected ? studio.colors.soft : Color.clear, in: RoundedRectangle(cornerRadius: studio.radius))
                                    .contentShape(Rectangle())
                            }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
                                .disabled(!model.terminalOwner.isEmpty)
                        }
                    }
                }
                Button("Manage recordings") { model.openSettings(.chats) }.disabled(!model.terminalOwner.isEmpty)
            }.padding(studio.inset).frame(width: 222).background(studio.colors.paper)
            Divider()
            VStack(alignment: .leading, spacing: studio.gap) {
                if let target = model.chatTarget, !target.row(in: model.state).isNull {
                    GeometryReader { area in
                        ChatDetail(model: model, row: target.row(in: model.state), terminalHeight: max(160, area.size.height - 400))
                            .id(target)
                    }
                } else if chat["available"].flag {
                    NewChat(model: model).id(model.projectID)
                } else {
                    if !rows.isEmpty { Text("Select a chat to review its status or saved output.").font(.headline) }
                    ChatWarning(chat.chatUnavailableReason)
                    Button("Refresh") { model.refresh() }
                }
            }.padding(studio.inset).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .disabled(covered).accessibilityHidden(covered)
                // Cover the open chat instead of resizing it. A resize would reach its live terminal.
                .overlay(alignment: .topTrailing) {
                    if covered {
                        WorkspaceInspection(model: model, review: model.chatWorkspace) { inspecting = false }
                            .frame(maxWidth: 520, maxHeight: .infinity).background(studio.colors.paper)
                            .overlay(alignment: .leading) { Divider() }
                    }
                }
        }.disabled(blocked)
            .onChange(of: model.terminalOwner.isEmpty) { if !$0 { inspecting = false } }
            .onChange(of: blocked) { if $0 { model.chatKeyboard?.handBack() } }
            .onDisappear { model.chatKeyboard?.handBack() }
    }
}

@MainActor
private struct WorkspaceInspection: View {
    private struct Check: Equatable {
        let origin: ChatWorkspaceReview.Origin
        let request: UUID
    }

    @ObservedObject var model: DesktopModel
    @ObservedObject var review: ChatWorkspaceReview
    let close: () -> Void
    @Environment(\.studio) private var studio
    @State private var request = UUID()

    private var chat: J { model.state["chat"] }

    var body: some View {
        let context = review.context(in: model)
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Text("Inspect workspace").font(studio.title).accessibilityAddTraits(.isHeader)
                    Spacer()
                    Button("Close", action: close)
                }
                Text("This review stays on this Mac. It doesn’t open a chat, send a message or change files.")
                    .font(studio.secondary).foregroundColor(studio.muted)
                pendingRequest
                provider
                if model.projectID.isEmpty {
                    Text("No project selected").font(.headline)
                    Text("There’s no checkout to check, so this review covers scratch work only and creates nothing. New chat can still use a folder you choose.")
                } else if let context, let scope = context.origin.scope {
                    status(context, scope: scope)
                } else {
                    ChatWarning(model.chatClient == nil ? "Reconnect to check this workspace." :
                        "The selected project is unavailable. Choose an active project.")
                }
                note
            }.padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
        }.task(id: Check(origin: review.origin(in: model), request: request)) { await review.check(model) }
            .onDisappear { review.clearStatus() }
    }

    @ViewBuilder private var pendingRequest: some View {
        if let pending = model.pending {
            let closing = pending.request?.closesChat == true
            Text(verbatim: "Request unconfirmed · " + pending.title).font(.headline)
            Text(closing ? "A recorded close request doesn’t confirm that Claude exited." :
                "This check reads the latest workspace. It may not confirm the saved request.")
            Button(closing ? "Check request status" : "Check latest workspace") {
                guard model.pending == pending else { return }
                model.checkRequestStatus()
            }.disabled(model.chatClient == nil || !model.storageAvailable)
                .accessibilityHint(closing ? "Looks up this close request without sending it again" :
                    "Reads the latest workspace without sending the saved request again")
        }
    }

    @ViewBuilder private var provider: some View {
        Text("Claude Code").font(.headline)
        Text(verbatim: chat["available"].flag ?
            "Text-only Chat is available. That doesn’t approve this workspace or show that it’s ready." : chat.chatUnavailableReason)
        Text("You manage the Claude CLI and its sign-in. This review doesn’t check your account.")
            .font(studio.secondary).foregroundColor(studio.muted)
    }

    @ViewBuilder private func status(_ context: ChatWorkspaceReview.Context, scope: ChatWorkspaceReview.Scope) -> some View {
        let selection = context.origin.selection
        HStack {
            Text(verbatim: model.project["display_name"].text).font(.headline)
            Spacer()
            Button("Check again") { request = UUID() }.disabled(review.checking)
        }
        if let (reply, date) = review.reply(for: context) {
            Text("Checked at \(date.formatted(date: .omitted, time: .standard)). Later changes in Git appear only after another check.")
                .font(studio.secondary).foregroundColor(studio.muted)
            Text("Changes not checked").fontWeight(.semibold)
            Text(holdLabel(reply["chat_hold"], "Chat hold"))
            Text(holdLabel(reply["task_hold"], "Active task claim"))
            Text("Delivery and configuration weren’t checked. These results don’t clear the workspace for use.")
                .font(studio.secondary).foregroundColor(studio.muted)
            checkouts(reply, selected: selection.checkout, scope: scope)
            proposal(reply, selected: selection.branch, scope: scope)
        } else {
            if review.checking {
                Text("Checking workspace…")
            } else {
                ChatWarning(review.failure ?? "No current check. The workspace may have changed. Choose Check again.")
            }
            if !selection.checkout.isNull { unverified("Checkout", selection.checkout["path"].text) }
            if !selection.branch.isNull { unverified("Starting branch", selection.branch["name"].text) }
            if selection != ChatWorkspaceReview.Selection() {
                Button("Clear selections") {
                    review.select(checkout: .null, for: scope)
                    review.select(branch: .null, for: scope)
                }
            }
        }
    }

    private func unverified(_ kind: String, _ name: String) -> some View {
        Text(verbatim: "\(kind) · \(name) · Unverified").foregroundColor(studio.colors.warning)
    }

    private func holdLabel(_ hold: J, _ kind: String) -> String {
        switch hold {
        case .bool(true): return kind + " · Found for this project or repository"
        case .bool(false): return kind + " · None found for this project or repository"
        default: return kind + " · Unknown for this project or repository"
        }
    }

    @ViewBuilder private func incomplete(_ issue: J, _ name: String) -> some View {
        switch issue.text {
        case "limited": ChatWarning("The \(name) list is incomplete because it reached a limit.")
        case "changed": ChatWarning("The \(name) list changed during the check. Check again.")
        case "unavailable": ChatWarning("The \(name) list couldn’t be fully read.")
        default: EmptyView()
        }
    }

    @ViewBuilder private func checkouts(_ reply: J, selected: J, scope: ChatWorkspaceReview.Scope) -> some View {
        let rows = reply["checkouts"].items
        Text("Existing checkouts").font(.headline)
        incomplete(reply["checkout_issue"], "checkout")
        if rows.isEmpty { Text("No checkouts were returned.") }
        ForEach(rows, id: \.id) { row in
            let chosen = row.sameChatRow(selected)
            Button { review.select(checkout: row, for: scope) } label: {
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: row["path"].text).fontWeight(.semibold)
                    Text(verbatim: (row["branch"].isNull ? "Detached" : row["branch"].text) + " · " + row["head"].text)
                    Text(provenance(row)).foregroundColor(studio.muted)
                }.font(studio.secondary).padding(studio.gap).frame(maxWidth: .infinity, alignment: .leading)
                    .background(chosen ? studio.colors.soft : Color.clear, in: RoundedRectangle(cornerRadius: studio.radius))
                    .contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityAddTraits(chosen ? .isSelected : [])
        }
        if selected.isNull {
            Text("Choose a checkout to review it.").foregroundColor(studio.muted)
        } else {
            Text(verbatim: "Selected checkout · " + selected["path"].text)
            if let reason = ChatWorkspaceReview.hold(selected, key: "id", in: rows, issue: reply["checkout_issue"]) {
                ChatWarning(reason)
            }
            Button("Clear checkout") { review.select(checkout: .null, for: scope) }
        }
    }

    private func provenance(_ row: J) -> String {
        let place = row["current"].flag ? "Registered project folder" : "Other checkout of this repository"
        switch row["managed"] {
        case .bool(true): return place + " · Recorded as an Argus Prime workspace"
        case .bool(false): return place + " · Not recorded as an Argus Prime workspace"
        default: return place + " · Origin unknown"
        }
    }

    @ViewBuilder private func proposal(_ reply: J, selected: J, scope: ChatWorkspaceReview.Scope) -> some View {
        let rows = reply["branches"].items, base = reply["default_branch"]
        Text("Proposed new checkout").font(.headline)
        Text("This is a description only. The destination and preparation are pending. Nothing is created.")
        incomplete(reply["branch_issue"], "branch")
        Text(verbatim: "Default branch · " + (base.isNull ? "Unknown" : base.text))
        if rows.isEmpty {
            Text("No local branches were returned.")
        } else {
            Picker("Starting branch", selection: Binding(
                get: { rows.firstIndex { $0.sameChatRow(selected) } ?? -1 },
                set: { review.select(branch: rows.indices.contains($0) ? rows[$0] : .null, for: scope) }
            )) {
                Text("No current selection").tag(-1)
                ForEach(rows.indices, id: \.self) { Text(verbatim: rows[$0]["name"].text).tag($0) }
            }
        }
        if !selected.isNull {
            let matches = reply["checkouts"].items.filter { $0["branch"].sameChatBytes(selected["name"]) }
            Text(verbatim: "Selected branch · " + selected["name"].text)
            Text(verbatim: "Selected commit · " + selected["head"].text)
            if let reason = ChatWorkspaceReview.hold(selected, key: "name", in: rows, issue: reply["branch_issue"]) {
                ChatWarning(reason)
                Button("Clear branch") { review.select(branch: .null, for: scope) }
            }
            ForEach(matches, id: \.id) { Text(verbatim: "Already checked out · " + $0["path"].text) }
            if matches.isEmpty {
                Text(reply["checkout_issue"].isNull ? "This branch isn’t checked out in a listed checkout." :
                    "Unknown whether this branch is checked out. The checkout list is incomplete.")
            }
        }
        Text("A new checkout would start from the commit only. It would leave out uncommitted, untracked and ignored files, and any local setup.")
            .font(studio.secondary).foregroundColor(studio.muted)
    }

    @ViewBuilder private var note: some View {
        Text("Unsent note").font(.headline)
        if let scope = review.scope(in: model) {
            TextEditor(text: Binding(get: { review.note(for: scope) }, set: { review.setNote($0, for: scope) }))
                .frame(minHeight: 88, maxHeight: 160).accessibilityLabel("Unsent workspace note")
            Text("Kept in memory for this project selection until Argus Prime quits. It’s never sent or copied to a chat.")
                .font(studio.secondary).foregroundColor(studio.muted)
        } else {
            Text("Reconnect to edit this project’s note. Its text is kept until Argus Prime quits.")
        }
    }
}

private func chatMode(_ profile: J) -> String {
    "Claude Code · " + profile["model"].text + " · " + profile["effort"].text.capitalized + " effort"
}
private let chatProjectWarning = "Claude Code may still reach task files and shared Git data. Close any chat that uses this project before you publish, update or merge a pull request."

@MainActor
private struct NewChat: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @State private var title = ""
    @State private var selection = J.originalChatProfile.chatModelLabel
    private var profile: J { chat.chatProfiles.first { $0.chatModelLabel == selection } ?? .null }
    @State private var path = ""
    @State private var general = false
    @State private var allowLimited = false
    @State private var textOnly = false
    @State private var editor = UUID()
    private var chat: J { model.state["chat"] }
    private var usesProject: Bool { !general && path.isEmpty && !model.projectID.isEmpty }
    private var project: J { usesProject ? (model.state.chatProject(model.projectID) ?? .null) : .null }
    private var location: String {
        if !path.isEmpty { return path }
        if !usesProject { return "General folder managed by Argus Prime" }
        return project.isNull ? "Selected project unavailable" : project["repository_path"].text
    }
    private var place: String {
        if !path.isEmpty { return "Folder you chose" }
        if !usesProject { return "General folder" }
        return project.isNull ? "Selected project unavailable" : project["display_name"].text
    }
    private var name: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var issue: String? {
        if let reason = model.chatBlock() { return reason }
        if !chat["available"].flag { return chat.chatUnavailableReason }
        if profile.isNull { return "Choose an available model and effort." }
        if Int64(chat.chatActiveCount) >= (chat["open_limit"].number ?? 0) { return "Close a chat or increase the open chat limit in Settings." }
        if usesProject && project.isNull { return "Choose an active project or another folder." }
        if name.isEmpty { return "Give this chat a title." }
        if !J.string(title).validChatTitle {
            return "Use one line without control characters, up to 200 Unicode scalars and 512 UTF-8 bytes."
        }
        if !textOnly || !allowLimited { return "Review the chat mode and folder access before opening." }
        return nil
    }

    var body: some View {
        let folio = studio.reading != nil
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                VStack(spacing: studio.rowGap) {
                    Text("New chat").font(studio.title).accessibilityAddTraits(.isHeader)
                    if folio {
                        Text(verbatim: place).foregroundColor(studio.muted).multilineTextAlignment(.center)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }.frame(maxWidth: .infinity, alignment: folio ? .center : .leading).padding(.vertical, folio ? studio.inset : 0)
                VStack(alignment: .leading, spacing: studio.gap) {
                    Picker("Model and effort", selection: $selection) {
                        ForEach(chat.chatProfiles, id: \.chatModelLabel) { option in
                            Text(verbatim: option.chatModelLabel).tag(option.chatModelLabel)
                        }
                    }.accessibilityLabel("Chat model and effort")
                    Text("This choice applies to the new conversation. To change it later, open a new chat.")
                        .font(studio.secondary).foregroundColor(studio.muted)
                    TextField("Chat title", text: $title).textFieldStyle(.roundedBorder)
                    Text("Starting folder").font(studio.heading(.headline))
                    HStack {
                        if !model.project.isNull {
                            Button(model.project["display_name"].text) { choose("", general: false) }
                        }
                        Button("Choose folder…") { chooseFolder() }
                        Button("General folder") { choose("", general: true) }
                    }
                    Text(verbatim: location).textSelection(.enabled)
                }.folioPanel()
                Text("Claude Code uses its normal Mac sign-in. If needed, sign in through the Claude CLI. Opening sends no message. Each Send may use paid credits or quota.")
                Text("This conversation has no tools, shell, hooks or slash commands. Argus Prime supplies no task or folder instructions. Include any instructions you want Claude to follow in your message.")
                Toggle("Open a text-only chat with Claude", isOn: $textOnly)
                ChatWarning(chatProjectWarning + " Active Original folders and related folders stay reserved.")
                Toggle("Allow this chat if task files may be reachable", isOn: $allowLimited)
                ChatQuota(model: model, row: nil)
                Text("This chat uses no task slot. Claude’s session ends when you close the chat. Argus Prime records output only. Replies can repeat your words or contain private information.")
                Text("Codex and Antigravity haven’t passed the required isolation checks. Ask separately is unavailable because read-only access hasn’t been verified for the CLI and its tools.")
                    .font(studio.secondary).foregroundColor(studio.muted)
                if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                HStack {
                    Button("Open chat…") { open() }.desktopAction(.primary).disabled(issue != nil)
                    Button("Refresh") { model.refresh() }
                    Button("AI tools") { model.openSettings(.tools) }
                }
            }.padding(4).frame(maxWidth: folio ? 680 * studio.textScale : .infinity, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: folio ? .center : .leading)
        }.onChange(of: title) { _ in track() }.onChange(of: path) { _ in track() }
            .onChange(of: selection) { _ in allowLimited = false; textOnly = false }
            .onChange(of: project.chatProjectReview) { _ in allowLimited = false }
            .onDisappear { model.trackEdits(editor, name: "new chat", dirty: false) }
    }

    private func track() {
        model.trackEdits(editor, name: "new chat", dirty: !title.isEmpty || !path.isEmpty)
    }

    private func choose(_ value: String, general: Bool) {
        path = value
        self.general = general
        allowLimited = false
        textOnly = false
    }

    private func chooseFolder() {
        let origin = model.preparationRoute
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url, url.isFileURL, model.preparationRoute == origin,
              model.chatTarget == nil, !model.busy, model.confirmation == nil else { return }
        choose(url.path, general: false)
    }

    private func open() {
        guard issue == nil, model.chatTarget == nil else { return }
        var body: J = ["kind": "open", "expected_version": chat["version"], "title": .string(name),
                       "project_id": project["id"], "path": path.isEmpty ? .null : .string(path),
                       "project_review": usesProject ? project.chatProjectReview : .null,
                       "text_only": .bool(textOnly),
                       "allow_limited": .bool(allowLimited)]
        if chat.fields["profiles"] != nil { body["profile"] = profile }
        let recording = chat["full"].flag ? "Recording is stopped at the shared limit." :
            "Save terminal output up to \(chatBytes(chat["per_chat_bytes"])). Older output can be replaced."
        let place = usesProject ? project["display_name"].text + "\n" + location : location
        let detail = [name, place, chatMode(profile),
                      "Text only, with no tools, hooks or slash commands. " + chatProjectWarning,
                      "Claude uses its normal Mac sign-in. Opening sends no message. Send may use paid credits or quota.",
                      recording, "Replies can contain private text. Closing ends the conversation."]
        model.submitChat(body, title: "Open chat", detail: detail.joined(separator: "\n\n"))
    }
}

@MainActor
private struct ChatDetail: View {
    @ObservedObject var model: DesktopModel
    let row: J
    let terminalHeight: CGFloat
    @Environment(\.studio) private var studio
    @State private var saved = false

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            detail
        }
    }

    @ViewBuilder private var detail: some View {
        let live = row["state"] == "open"
        let blocked = model.chatBlock() != nil
        if row["limited"].flag && row["state"] != "closed" {
            ChatWarning(chatProjectWarning)
        }
        if live && !saved && model.state["chat"]["full"].flag {
            ChatWarning("The shared limit stopped recording. Live output continues with a gap in the recording.")
        }
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Text(verbatim: row["title"].text).font(studio.title).accessibilityAddTraits(.isHeader)
                    Spacer()
                    StudioBadge(row.chatStatus)
                    Button("Refresh") { model.refresh() }.disabled(!model.terminalOwner.isEmpty)
                    if row["state"].oneOf("open", "opening", "held") {
                        Button(row["state"] == "held" ? "Retry close…" : "Close chat…") {
                            model.changeChat("close", row: row)
                        }.desktopAction(.destructive).disabled(blocked)
                    }
                }
                Text(verbatim: chatMode(row.chatProfile) + " · " + row["folder"].text)
                    .font(studio.secondary).textSelection(.enabled)
                if model.state.planSupported, row.planThread.validPlanThread, row["state"].oneOf("open", "closed"),
                   !row["folder_unverified"].flag, let project = model.state.chatProject(row["project_id"].text),
                   project["repository_path"] == row["folder"] {
                    ChatPlanButton(model: model, thread: row.planThread)
                }
                if row["folder_unverified"].flag {
                    ChatWarning("Task starts are waiting. Reconnect the original folder and recheck it, or close this chat. A replacement folder with the same name cannot take its place.")
                    Button("Recheck folder") { model.recheckFolder(row) }
                        .disabled(blocked || model.refreshing || row["state"] == "closing")
                }
                if row["reason"].present { Text(verbatim: row["reason"].text).textSelection(.enabled) }
                if row["state"] == "held" { ChatWarning("Claude may still be running. The folder stays reserved. Review the hold, then retry close.") }
                if row["state"].oneOf("opening", "open"), !row["keyboard_available"].flag {
                    let reason = row["keyboard_reason"].present ? row["keyboard_reason"].text : "Messages are unavailable."
                    if !row["reason"].text.hasSuffix(reason) { Text(verbatim: reason) }
                }
                if live {
                    Picker("Show terminal output", selection: $saved) {
                        Text("Live terminal").tag(false)
                        Text("Saved recording").tag(true)
                    }.pickerStyle(.segmented).disabled(!model.terminalOwner.isEmpty)
                }
                if live && !saved || (row["used_bytes"].number ?? 0) > 0 {
                    ChatDisplay(model: model, row: row, recording: !live || saved, height: terminalHeight)
                        .id([model.preparationRoute.freshness.uuidString, live && !saved ? "live" : "recording"])
                } else { Text("No recorded output is available.") }
                ChatQuota(model: model, row: row)
                ChatRecordingControls(model: model, row: row)
                if let reason = model.chatBlock(), model.terminalOwner.isEmpty { Text(verbatim: reason) }
                Text("Closing the window leaves open chats running. Quit asks before stopping them. No conversation is resumed automatically.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }.padding(4).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
private struct ChatDisplay: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let row: J
    let height: CGFloat
    @StateObject private var terminal: ChatTerminal
    @State private var page = 0
    @State private var retry = 0

    init(model: DesktopModel, row: J, recording: Bool, height: CGFloat) {
        self.model = model
        self.row = row
        self.height = height
        _terminal = StateObject(wrappedValue: ChatTerminal(model: model, target: ChatTarget(row), recording: recording))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack {
                if terminal.failed {
                    Button("Reconnect to output") { retry += 1; model.refresh() }
                } else if terminal.recording {
                    Text("Saved output").font(.headline)
                    if terminal.ready { Button("Reload from start") { page = 0; retry += 1 } }
                    if terminal.more { Button("Next page") { page += 1 } }
                } else if !model.terminalOwner.isEmpty {
                    Button("Disconnect ⌘.") { terminal.handBack() }.keyboardShortcut(".", modifiers: .command)
                        .accessibilityHint("Clear unsent text and leave the chat running.")
                } else {
                    Button("Connect terminal") { terminal.take(row) }.desktopAction(.primary)
                        .disabled(!row["keyboard_available"].flag || !terminal.ready || terminal.more || model.chatBlock() != nil)
                        .accessibilityHint("Take over this chat’s live connection. Press Escape to disconnect.")
                }
                Spacer()
                Button("Jump to latest") { (terminal.display?.documentView as? NSTextView)?.scrollToEndOfDocument(nil) }
            }.frame(minHeight: studio.metrics.terminalHeaderHeight)
            if terminal.missingOutput {
                ChatWarning("Some earlier output is missing from this view. Review the current screen before continuing.")
            }
            WatchTerminalView(terminal: terminal)
                .frame(height: height).background(Color(white: 0.07))
                .clipShape(RoundedRectangle(cornerRadius: studio.radius))
                .accessibilityLabel(terminal.recording ? "Saved Claude output" : "Claude terminal")
            if !terminal.notice.isEmpty { Text(verbatim: terminal.notice) }
            if !terminal.recording && !terminal.failed { messageControls }
        }.task(id: [page, retry]) {
            if terminal.failed || (retry > 0 && page == 0) { terminal.reloadOutput() }
            await terminal.observe()
        }.onDisappear { terminal.handBack() }
    }

    @ViewBuilder private var messageControls: some View {
        let messagesAvailable = model.state["chat"]["available"].flag && row["keyboard_available"].flag
        if messagesAvailable || !model.state["chat"]["available"].flag || terminal.connecting {
            // Both texts always size this row. A height change while connecting could resize the terminal and refuse the check.
            ZStack(alignment: .topLeading) {
                instruction.statusVisible(!terminal.connecting)
                Text("Checking this terminal…").font(studio.secondary).statusVisible(terminal.connecting)
            }
        }
        if messagesAvailable {
            if terminal.hasComposer {
                HStack(alignment: .bottom) {
                    ChatComposer(terminal: terminal, editable: terminal.editorEnabled)
                        .frame(maxWidth: .infinity).frame(height: max(64, studio.bodySize * 5))
                    Button("Send") { terminal.sendMessage() }
                        .desktopAction(.primary).keyboardShortcut(.return, modifiers: .command)
                        .disabled(!terminal.canSend)
                        .accessibilityHint("Send this message once to Claude. This may use paid credits.")
                }
            }
        }
        if terminal.attached {
            Text("Disconnect to manage the recording or close the chat.").font(studio.secondary)
        }
    }

    @ViewBuilder private var instruction: some View {
        if !model.state["chat"]["available"].flag {
            Text(verbatim: model.state["chat"].chatUnavailableReason)
        } else {
            Group {
                if terminal.sendingMessage {
                    Text("Sending message…")
                } else if terminal.awaitingReply {
                    Text("Waiting for Claude’s reply…")
                } else if !terminal.ready || terminal.more ||
                            (!model.terminalOwner.isEmpty && !terminal.connecting && !terminal.hasComposer) {
                    Text("Waiting for the latest live output…")
                } else if terminal.hasComposer {
                    Text("Type or paste up to 16 KiB. Send may use paid credits. Escape disconnects and clears unsent text.")
                } else {
                    Text("Review the latest output, then connect to write a message. Only Send submits text.")
                }
            }.font(studio.secondary)
        }
    }
}

private extension View {
    func statusVisible(_ visible: Bool) -> some View {
        opacity(visible ? 1 : 0).allowsHitTesting(visible).accessibilityHidden(!visible)
    }
}

@MainActor
private struct ChatComposer: NSViewRepresentable {
    @Environment(\.studio) private var studio
    let terminal: ChatTerminal
    let editable: Bool

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.borderType = .bezelBorder
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        let text = ChatMessageText(frame: NSRect(x: 0, y: 0, width: 0, height: 56))
        text.terminal = terminal
        terminal.composer = text
        text.textContainerInset = NSSize(width: 5, height: 5)
        text.isEditable = editable
        text.isSelectable = true
        text.isVerticallyResizable = true
        text.isHorizontallyResizable = false
        text.minSize = NSSize(width: 0, height: 56)
        text.maxSize = NSSize(width: 100_000, height: 1_000_000)
        text.autoresizingMask = [.width]
        text.textContainer?.containerSize = text.maxSize
        text.textContainer?.widthTracksTextView = true
        text.isRichText = false
        text.allowsUndo = false
        text.isContinuousSpellCheckingEnabled = false
        text.isGrammarCheckingEnabled = false
        text.isAutomaticSpellingCorrectionEnabled = false
        text.isAutomaticTextCompletionEnabled = false
        text.isAutomaticQuoteSubstitutionEnabled = false
        text.isAutomaticDashSubstitutionEnabled = false
        text.isAutomaticTextReplacementEnabled = false
        text.setAccessibilityLabel("Message to Claude")
        scroll.documentView = text
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let text = scroll.documentView as? ChatMessageText else { return }
        if text.font?.pointSize != studio.bodySize { text.font = .systemFont(ofSize: studio.bodySize) }
        if text.isEditable != editable { text.isEditable = editable }
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: ()) {
        guard let text = scroll.documentView as? ChatMessageText else { return }
        if let terminal = text.terminal, terminal.composer === text {
            terminal.composer = nil
            terminal.lostFocus()
        }
        text.terminal = nil
        text.string = ""
    }
}

private final class ChatMessageText: NSTextView {
    weak var terminal: ChatTerminal?

    override func paste(_ sender: Any?) {
        guard isEditable, let terminal, terminal.composer === self,
              let text = NSPasteboard.general.string(forType: .string), terminal.acceptsText(text) else { return }
        insertText(text, replacementRange: selectedRange())
    }

    override func didChangeText() {
        super.didChangeText()
        guard let terminal, terminal.composer === self else { return }
        if !terminal.edit(string), !string.utf8.elementsEqual(terminal.draft.utf8) { string = terminal.draft }
    }

    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        terminal?.lostFocus()
        return true
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { terminal?.handBack(); return }
        super.keyDown(with: event)
    }
}
