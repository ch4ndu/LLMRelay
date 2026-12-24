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
            folderReview != nil || preparation != nil || preparingCreation != nil {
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

    func submitChat(_ command: J, title: String, detail: String, preview: J? = nil, success: ((J) -> Void)? = nil) {
        var body = command
        body["operation_id"] = .string(UUID().uuidString)
        let request = DesktopRequest(path: "/api/chat/command", body: body)
        guard !busy, confirmation == nil, chatContextMatches(request), request.chatReview(in: state) != nil else {
            showError(chatBlock() ?? DesktopError.stale.localizedDescription)
            return
        }
        submit(request.path, body: body, confirm: title, detail: detail, chatPreview: preview, onSuccess: success)
    }

    func changeChat(_ kind: String, row: J) {
        let target = ChatTarget(row)
        guard chatTarget == target, target.row(in: state).matches(row, "version", "state", "paused", "folder", "title")
        else { showError(DesktopError.stale.localizedDescription); return }
        var command = target.request(kind)
        command["expected_version"] = row["version"]
        let title: String
        let effect: String
        switch kind {
        case "close":
            title = row["state"] == "held" ? "Retry close" : "Close chat"
            effect = "Stop Claude and its work in this terminal. Keep the recording. The folder stays reserved until exit is verified."
        case "pause":
            title = "Pause recording"
            effect = "Claude keeps running. New output will be missing from this recording until you resume."
        case "resume":
            title = "Resume recording"
            effect = "Save new terminal output, including any text Claude displays. Missing output stays missing. This does not start a session."
        case "delete_recording":
            guard row["state"] == "closed", target.row(in: state) == row else { showError(DesktopError.stale.localizedDescription); return }
            title = "Delete recording"
            effect = "Permanently remove \(chatBytes(row["used_bytes"])) of saved output. Claude’s own history stays unchanged."
        default: return
        }
        submitChat(command, title: title, detail: [row["title"].text, row["folder"].text, effect, "Chat · " + row.id].joined(separator: "\n\n"))
    }
}

@MainActor
struct ChatView: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: WorkspaceModel
    @Environment(\.studio) private var studio
    @State private var search = ""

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
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: studio.gap) {
                if chat["available"].flag {
                    Button { model.showChats(project: model.projectID) } label: {
                        Label("New chat", systemImage: "plus")
                    }.desktopAction(.primary).disabled(!model.terminalOwner.isEmpty || model.pending != nil)
                }
                TextField("Find a chat", text: $search).desktopFind()
                Text("\(chat.chatActiveCount) of \(chat["open_limit"].number ?? 0) open across all folders")
                    .font(.callout).foregroundColor(studio.muted)
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 5) {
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
                            Button { model.showChats(project: model.projectID, target: target) } label: {
                                VStack(alignment: .leading, spacing: 4) {
                                    Text(verbatim: row["title"].text).fontWeight(.semibold).lineLimit(2)
                                    Text(verbatim: (project["display_name"].present ? project["display_name"].text : row["folder"].text))
                                        .lineLimit(1).truncationMode(.middle)
                                    Text("Claude · \(row.chatStatus)").font(.callout).foregroundColor(studio.muted)
                                }.padding(10).frame(maxWidth: .infinity, alignment: .leading)
                                    .background(selected ? studio.colors.soft : Color.clear, in: RoundedRectangle(cornerRadius: 9))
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
                        ChatDetail(model: model, row: target.row(in: model.state), terminalHeight: max(210, area.size.height - 330))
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
        }.disabled(blocked)
            .onChange(of: blocked) { if $0 { model.chatKeyboard?.handBack() } }
            .onDisappear { model.chatKeyboard?.handBack() }
    }
}

@MainActor
private struct NewChat: View {
    @ObservedObject var model: DesktopModel
    @Environment(\.studio) private var studio
    @State private var title = ""
    @State private var path = ""
    @State private var general = false
    @State private var allowLimited = false
    @State private var keyboardRequested = false
    @State private var editor = UUID()
    private var chat: J { model.state["chat"] }
    private var usesProject: Bool { !general && path.isEmpty && !model.projectID.isEmpty }
    private var project: J { usesProject ? (model.state.chatProject(model.projectID) ?? .null) : .null }
    private var location: String {
        if !path.isEmpty { return path }
        if !usesProject { return "General folder managed by AgentPane" }
        return project.isNull ? "Selected project unavailable" : project["repository_path"].text
    }
    private var name: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var issue: String? {
        if let reason = model.chatBlock() { return reason }
        if !chat["available"].flag { return chat.chatUnavailableReason }
        if Int64(chat.chatActiveCount) >= (chat["open_limit"].number ?? 0) { return "Close a chat or increase the open chat limit in Settings." }
        if usesProject && project.isNull { return "Choose an active project or another folder." }
        if name.isEmpty { return "Give this chat a title." }
        if !J.string(title).validChatTitle {
            return "Use one line without control characters, up to 200 Unicode scalars and 512 UTF-8 bytes."
        }
        return nil
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("New chat").font(studio.title).accessibilityAddTraits(.isHeader)
                Text("Requires Claude Code 2.1.357 · claude-opus-5-6 · High effort").font(.headline)
                TextField("Chat title", text: $title).textFieldStyle(.roundedBorder)
                Text("Where to work").font(.headline)
                HStack {
                    if !model.project.isNull {
                        Button(model.project["display_name"].text) { choose("", general: false) }
                    }
                    Button("Choose folder…") { chooseFolder() }
                    Button("General folder") { choose("", general: true) }
                }
                Text(verbatim: location).textSelection(.enabled)
                Text("Use the project menu above to change projects. Claude uses its own sign-in, trust and permission prompts. It can edit files and use paid credits. No task slot, task prompt or previous conversation is supplied.")
                ChatWarning("Claude may reach task files and shared Git data. Close the chat before applying or undoing a result. Active Original folders and related folders stay reserved.")
                Toggle("Allow this chat if task files may be reachable", isOn: $allowLimited)
                Toggle("Request keyboard access for this chat", isOn: $keyboardRequested)
                Text("If selected, AgentPane asks the Claude CLI to verify the same signed-in user and organization before launch, keyboard takeover and each send. The comparison stays in memory for this chat. Account details aren’t displayed, saved or logged. Leave this off to view and resize without an account check.")
                    .font(.callout)
                ChatQuota(model: model, row: nil)
                Text("AgentPane saves terminal output, which can include private text echoed by Claude. Typed input isn’t recorded separately. Claude manages its own history.")
                Text("Codex and Antigravity haven’t passed the required isolation checks. Ask separately is unavailable because read-only access hasn’t been verified for the CLI and its tools.")
                    .font(.callout).foregroundColor(studio.muted)
                if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                HStack {
                    Button("Open chat…") { open() }.desktopAction(.primary).disabled(issue != nil)
                    Button("Refresh") { model.refresh() }
                    Button("AI tools") { model.openSettings(.tools) }
                }
            }.padding(4).frame(maxWidth: .infinity, alignment: .leading)
        }.onChange(of: title) { _ in track() }.onChange(of: path) { _ in track() }
            .onDisappear { model.trackEdits(editor, name: "new chat", dirty: false) }
    }

    private func track() {
        model.trackEdits(editor, name: "new chat", dirty: !title.isEmpty || !path.isEmpty)
    }

    private func choose(_ value: String, general: Bool) {
        path = value
        self.general = general
        allowLimited = false
        keyboardRequested = false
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
        let body: J = ["kind": "open", "expected_version": chat["version"], "title": .string(name),
                       "project_id": project["id"], "path": path.isEmpty ? .null : .string(path),
                       "project_review": usesProject ? project.chatProjectReview : .null,
                       "keyboard_requested": .bool(keyboardRequested),
                       "allow_limited": .bool(allowLimited)]
        let recording = chat["full"].flag ? "Recording is stopped at the shared limit." :
            "Save terminal output up to \(chatBytes(chat["per_chat_bytes"])). Older output can be replaced."
        let protection = allowLimited ? "Claude may change task files and shared Git data." : "Refuse limited isolation."
        let keyboard = keyboardRequested ? "Request keyboard access with Claude CLI account continuity checks. If verification fails, only viewing and resizing are available." :
            "View and resize only. No account check."
        let place = usesProject ? project["display_name"].text + "\n" + location : location
        let detail = [name, place, "Claude Code 2.1.357 · claude-opus-5-6 · High effort",
                      "Claude can edit files and use paid credits. Review trust and permissions in the terminal.",
                      protection, keyboard, recording, "No prompt is sent. Quitting stops the CLI. Claude keeps its own history."]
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
            ChatWarning("This chat can change task files. Claude can reach task folders and shared Git data. Close this chat before applying or undoing a result.")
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
                Text(verbatim: "Claude · claude-opus-5-6 · High effort · " + row["folder"].text)
                    .font(.callout).textSelection(.enabled)
                if row["reason"].present { Text(verbatim: row["reason"].text).textSelection(.enabled) }
                if row["state"] == "held" { ChatWarning("Claude may still be running. The folder stays reserved. Review the hold, then retry close.") }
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
                    .font(.callout).foregroundColor(studio.muted)
            }.padding(4).frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
private struct ChatDisplay: View {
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
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                if terminal.failed {
                    Button("Reconnect to output") { retry += 1; model.refresh() }
                } else if terminal.recording {
                    Text("Saved output").font(.headline)
                    if terminal.ready { Button("Reload from start") { page = 0; retry += 1 } }
                    if terminal.more { Button("Next page") { page += 1 } }
                } else if !model.terminalOwner.isEmpty {
                    Button("Disconnect terminal ⌘.") { terminal.handBack() }.keyboardShortcut(".", modifiers: .command)
                    if row["keyboard_available"].flag && model.state["chat"]["available"].flag && terminal.reviewedOutput == nil {
                        Button("Use keyboard") { terminal.startTyping() }
                            .disabled(!terminal.attached || !terminal.ready || terminal.more || terminal.sendingInput)
                            .accessibilityHint("Compose locally for the displayed screen. Press Command period to clear text and disconnect.")
                    }
                } else {
                    Button("Connect terminal") { terminal.take(row) }.desktopAction(.primary)
                        .disabled(!terminal.ready || terminal.more || model.chatBlock() != nil)
                        .accessibilityHint("Take over live resizing for this terminal. Press Command period to leave it.")
                }
                Spacer()
                Button("Jump to latest") { (terminal.display?.documentView as? NSTextView)?.scrollToEndOfDocument(nil) }
            }
            if !terminal.recording {
                if !model.state["chat"]["available"].flag {
                    Text(verbatim: "View and resize only. " + model.state["chat"].chatUnavailableReason)
                } else if !row["keyboard_available"].flag {
                    Text(verbatim: "View and resize only. " + (row["keyboard_reason"].present ? row["keyboard_reason"].text : "Keyboard access is unavailable."))
                } else if terminal.reviewedOutput != nil {
                    Text("Type or paste locally. Return sends the text once without Enter. With no local text, Return sends Enter and arrow keys act immediately. Output changes clear unsent text. Press ⌘. to exit.")
                        .font(.callout)
                    ScrollView {
                        Text(verbatim: terminal.draft.isEmpty ? "No local text" : terminal.draft)
                            .font(.body.monospaced()).frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityLabel(Text("Unsent text")).accessibilityValue(Text(verbatim: terminal.draft))
                    }.frame(height: 58)
                } else if !terminal.ready && !terminal.failed {
                    Text("Waiting for complete live output and a stable terminal size.").font(.callout)
                } else if model.terminalOwner.isEmpty {
                    Text("Connect to take over resizing. Choose Use keyboard separately for each send.").font(.callout)
                }
            }
            if !terminal.notice.isEmpty { Text(verbatim: terminal.notice) }
            if terminal.missingOutput {
                ChatWarning("Output is missing before this point. Review the current screen before continuing.")
            }
            WatchTerminalView(terminal: terminal)
                .frame(height: height).background(Color(white: 0.07))
                .clipShape(RoundedRectangle(cornerRadius: 10))
                .accessibilityLabel(terminal.recording ? "Saved Claude output" : "Claude terminal")
        }.task(id: [page, retry]) {
            if terminal.failed || (retry > 0 && page == 0) { terminal.reloadOutput() }
            await terminal.observe()
        }.onDisappear { terminal.handBack() }
    }
}
