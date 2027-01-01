import AppKit
import Combine

@MainActor
final class ChatTerminal: ObservableObject, TerminalDisplay {
    let target: ChatTarget
    let recording: Bool
    private weak var model: DesktopModel?
    private let route: DesktopBinding
    private let identity: DesktopIdentity?
    weak var display: NSScrollView?
    weak var composer: NSTextView?
    let typingEnabled = false
    var viewport: (origin: NSPoint, following: Bool, discardedRows: Int)?
    var focusRequested = false
    private(set) var revision = 0
    private(set) var screen = TerminalScreen()
    private static let displayByteLimit = 256 * 1024
    private var displayBytes = Data()
    @Published private(set) var notice = ""
    @Published private(set) var missingOutput = false
    @Published private(set) var ready = false
    @Published private(set) var more = false
    @Published private(set) var failed = false
    @Published private(set) var attached = false
    @Published private(set) var draft = ""
    @Published private(set) var sendingMessage = false
    @Published private var turnPending: Bool?
    private var reviewedOutput: Int64?
    private var cursor: Int64 = 0
    private var binding = ""
    private var sequence: Int64 = 0
    private var expectedRevision: Int64 = 0
    private var attachSent = false
    private var observedAttachment = false
    private var textVerified = false
    private var limited = false
    private var folder = J.null
    private var project = J.null
    private var sending: Task<Void, Never>?
    private var size = (columns: 120, rows: 32)
    private var layoutPending = false
    private var needsLivePage = false

    init(model: DesktopModel, target: ChatTarget, recording: Bool) {
        self.model = model
        self.target = target
        self.recording = recording
        route = model.preparationRoute
        identity = model.identity
    }

    var currentRun: Bool {
        guard let model, model.page == .chat, model.chatTarget == target,
              model.preparationRoute == route, model.chatClient?.identity == identity, identity != nil else { return false }
        let row = target.row(in: model.state)
        return recording ? !row.isNull : row["state"] == "open"
    }

    private var foreground: Bool {
        guard let window = display?.window, window.isKeyWindow, window.isVisible, NSApp.isActive,
              !window.isMiniaturized, window.attachedSheet == nil, NSApp.modalWindow == nil,
              display?.visibleRect.isEmpty == false else { return false }
        return true
    }

    private var focused: Bool {
        guard foreground, let display, let responder = display.window?.firstResponder else { return false }
        return responder === display.documentView || responder === composer
    }

    private var ownsBinding: Bool {
        guard let model, !binding.isEmpty, model.terminalOwner == binding, model.chatKeyboard === self,
              currentRun, !recording, focused, !model.busy, model.confirmation == nil,
              model.chatBlock(typing: true) == nil else { return false }
        let row = target.row(in: model.state)
        guard let revision = row["attachment_revision"].number else { return false }
        return row["folder"] == folder && row["project_id"] == project && row["limited"].flag == limited &&
            (revision == expectedRevision + 1 || (!observedAttachment && revision == expectedRevision))
    }

    private var atLatest: Bool {
        guard let document = display?.documentView as? NSTextView, document.selectedRange().length == 0,
              !document.visibleRect.isEmpty else { return false }
        return document.visibleRect.maxY + 2 >= document.bounds.maxY
    }

    var awaitingReply: Bool { turnPending == true || model?.chatReplyCursors[target] != nil }
    var connecting: Bool { !binding.isEmpty && !attached }
    var hasComposer: Bool { attached && observedAttachment && textVerified }
    private var replyDisplayed: Bool { ready && turnPending == false && !awaitingReply }
    var editorEnabled: Bool { hasComposer && replyDisplayed && !sendingMessage }

    private var presentationCurrent: Bool {
        guard let model, hasComposer, ownsBinding,
              model.state["chat"]["available"].flag, target.row(in: model.state)["keyboard_available"].flag else { return false }
        return replyDisplayed && cursor > 0 && !more && !failed && !layoutPending && !needsLivePage && atLatest
    }

    private var canCompose: Bool { sending == nil && !sendingMessage && presentationCurrent }
    var canSend: Bool { reviewedOutput == cursor && draft.validChatMessage && canCompose }

    private func waitForReply(after output: Int64) {
        guard let model, output > (model.chatReplyCursors[target] ?? -1) else { return }
        model.chatReplyCursors[target] = output
    }

    func didRender(_ painted: Int) {
        guard painted == revision, !ready, !recording, !failed, !more, cursor > 0, !layoutPending,
              !needsLivePage, currentRun, screen.hasCompleteDisplay else { return }
        if turnPending == false, let prior = model?.chatReplyCursors[target], cursor > prior {
            model?.chatReplyCursors[target] = nil
        }
        ready = true
    }

    func acceptsText(_ text: String) -> Bool {
        guard !sendingMessage, !awaitingReply else { return false }
        guard canCompose, let composer, composer.window?.firstResponder === composer else {
            notice = "Scroll to the latest output and clear any selection before typing."
            return false
        }
        guard text.validChatDraft else {
            notice = "Use up to 16 KiB of plain text without control characters."
            return false
        }
        return true
    }

    func edit(_ text: String) -> Bool {
        guard acceptsText(text) else { return false }
        reviewedOutput = text.isEmpty ? nil : cursor
        draft = text
        notice = text.isEmpty || text.validChatMessage ? "" : "Enter a message without a leading slash command."
        return true
    }

    private func clearComposition() {
        reviewedOutput = nil
        draft = ""
        if let composer {
            if composer.hasMarkedText() { composer.inputContext?.discardMarkedText() }
            composer.string = ""
        }
    }

    func validateContact() {
        guard !binding.isEmpty else { return }
        if let model, target.row(in: model.state)["attachment_revision"].number == expectedRevision + 1 {
            observedAttachment = true
            let available = model.state["chat"]["available"].flag && target.row(in: model.state)["keyboard_available"].flag
            if attached && textVerified != available {
                handBack()
                if !failed { notice = "Chat access changed. Review the latest output before reconnecting. Nothing will be resent." }
                return
            }
        }
        if !ownsBinding { handBack() }
    }

    func lostFocus() {
        // AppKit installs the next responder after the current one resigns.
        let key = binding
        DispatchQueue.main.async { [weak self] in
            guard let self, self.binding == key, !self.focused else { return }
            self.handBack()
        }
    }

    func handBack() {
        guard !binding.isEmpty else { return }
        if sendingMessage { failed = true }
        notice = sendingMessage ? "Delivery is uncertain. Check the conversation. Nothing will be resent." :
            (draft.isEmpty ? "" : "Disconnected. Unsent text was cleared.")
        let previous = binding
        let detach = frame("detach", sequence: sequence + 1)
        let client = attachSent ? model?.chatClient : nil
        attachSent = false
        textVerified = false
        binding = ""
        sending?.cancel()
        sending = nil
        clearComposition()
        sendingMessage = false
        focusRequested = false
        attached = false
        reflow(size)
        if model?.chatKeyboard === self { model?.chatKeyboard = nil }
        if model?.terminalOwner == previous { model?.terminalOwner = "" }
        invalidate()
        // Detach can only release this old binding. Never retry a frame after losing its reply.
        if let client, client.identity == identity {
            Task { [weak self] in
                do { try await client.chatTerminal(detach) }
                catch {
                    guard let self, self.binding.isEmpty, self.currentRun, !self.failed else { return }
                    self.notice = "Detachment is unconfirmed. Check the terminal before connecting again. No input will be resent."
                    self.model?.refresh()
                }
            }
        }
    }

    private func fail() {
        let uncertain = sendingMessage
        handBack()
        failed = true
        ready = false
        if !uncertain {
            notice = recording ? "Couldn’t verify this recording page. Reload from the start." :
                "Contact changed. Claude may still be running. Reconnect to check the latest output. Nothing will be resent."
        }
        model?.refresh()
    }

    func reloadOutput() {
        guard binding.isEmpty, currentRun else { return }
        cursor = 0
        turnPending = nil
        needsLivePage = false
        displayBytes.removeAll()
        missingOutput = false
        screen = TerminalScreen()
        screen.resize(columns: size.columns, rows: size.rows)
        ready = false
        more = false
        notice = ""
        failed = false
        invalidate()
    }

    func appendOutput(_ data: Data, gap: Bool) {
        guard gap || !data.isEmpty else { return }
        if gap { displayBytes.removeAll(keepingCapacity: true) }
        let starting = displayBytes.isEmpty
        displayBytes.append(data)
        if starting || displayBytes.count > Self.displayByteLimit {
            // Only a new prefix can start mid-scalar. Continuous pages share the decoder.
            let aligned = displayBytes.suffix(Self.displayByteLimit).drop(while: { $0 & 0xc0 == 0x80 })
            if gap || aligned.count != displayBytes.count {
                displayBytes = Data(aligned)
                screen.gap()
            }
            screen.feed(displayBytes)
        } else {
            screen.feed(data)
        }
        missingOutput = screen.hasGap || screen.discardedRows > 0
    }

    private func reflow(_ dimensions: (columns: Int, rows: Int)) {
        guard dimensions != (screen.columns, screen.rows) else { return }
        // Chat replies are delivered once. A PTY resize cannot repaint earlier text.
        if screen.hasGap { screen.gap() } else { screen = TerminalScreen() }
        screen.resize(columns: dimensions.columns, rows: dimensions.rows)
        screen.feed(displayBytes)
        missingOutput = screen.hasGap || screen.discardedRows > 0
    }

    func observe() async {
        guard let client = model?.chatClient, currentRun else { return }
        do {
            while !Task.isCancelled && currentRun && !failed {
                let request: J = ["chat_id": .string(target.id), "epoch": .string(target.epoch),
                                  "cursor": .int(cursor), "mode": recording ? "recording" : "live"]
                let readRevision = revision
                let page = try await client.read("/api/chat/read", body: request)
                guard !Task.isCancelled, currentRun, !failed else { return }
                guard let data = page.chatChunk(for: request), let next = page["next"].number else { throw DesktopError.invalid }
                let pending: Bool? = recording ? nil : page["turn_pending"].flag
                let changed = !data.isEmpty || page["gap"].flag || more || page["more"].flag || pending != turnPending
                if pending != turnPending { turnPending = pending }
                if pending == true, !page["more"].flag {
                    // A reconnect can observe an outstanding turn without having seen its acknowledgement.
                    waitForReply(after: next)
                }
                if changed {
                    ready = false
                    if !attached && !binding.isEmpty { handBack() }
                    if reviewedOutput != nil || composer?.hasMarkedText() == true {
                        clearComposition()
                        notice = "Output changed. Unsent text was cleared. Review the latest reply."
                    }
                }
                if page["gap"].flag {
                    let connected = !binding.isEmpty
                    handBack()
                    if connected && !failed { notice = "Disconnected because output is missing. Unsent text was cleared." }
                    needsLivePage = true
                }
                appendOutput(data, gap: page["gap"].flag)
                cursor = next
                if more != page["more"].flag { more = page["more"].flag }
                if recording {
                    invalidate()
                    ready = true
                    return
                }
                let caughtUp = needsLivePage && !more && !page["gap"].flag && readRevision == revision && sending == nil
                if caughtUp { needsLivePage = false }
                if changed || caughtUp { invalidate() }
                validateContact()
                try await Task.sleep(nanoseconds: more ? 20_000_000 : attached ? 180_000_000 : 500_000_000)
            }
        } catch {
            if !Task.isCancelled && currentRun { fail() }
        }
    }

    func take(_ reviewed: J) {
        guard let model, let client = model.chatClient, currentRun, foreground, ready, !more, atLatest,
              binding.isEmpty, !recording, model.chatBlock() == nil, !layoutPending, !needsLivePage, !model.busy,
              target.row(in: model.state).matches(reviewed, "id", "epoch", "attachment_revision", "limited", "folder", "project_id", "keyboard_available"),
              let expected = reviewed["attachment_revision"].number, expected < Int64.max,
              let document = display?.documentView, document.window?.makeFirstResponder(document) == true,
              focused else {
            notice = "Scroll to the latest live output, clear any selection and review this chat before connecting."
            return
        }
        let key = UUID().uuidString.lowercased()
        let output = cursor
        binding = key
        expectedRevision = expected
        observedAttachment = false
        limited = reviewed["limited"].flag
        folder = reviewed["folder"]
        project = reviewed["project_id"]
        sequence = 0
        model.chatKeyboard = self
        model.terminalOwner = key
        sending = Task {
            do {
                let fresh = try await client.read("/api/state")
                guard self.binding == key, !Task.isCancelled else { return }
                guard self.ownsBinding, self.ready, self.atLatest, !self.layoutPending, !self.more, self.cursor == output,
                      !WorkspaceIndex(fresh).restoreHeld,
                      self.target.row(in: fresh).matches(reviewed, "state", "attachment_revision", "limited", "folder", "project_id", "keyboard_available")
                else { throw DesktopError.stale }
                var attach = self.frame("attach", sequence: 0)
                attach["expected_attachment_revision"] = .int(expected)
                attach["expected_output"] = .int(output)
                self.attachSent = true
                try await client.chatTerminal(attach)
                guard self.binding == key, !Task.isCancelled else { return }
                let after = try await client.read("/api/state")
                guard self.binding == key, !Task.isCancelled else { return }
                let owner = self.target.row(in: after)
                guard self.ownsBinding, !WorkspaceIndex(after).restoreHeld,
                      owner.matches(reviewed, "state", "limited", "folder", "project_id"),
                      owner["attachment_revision"].number == expected + 1 else { throw DesktopError.stale }
                self.sending = nil
                self.notice = ""
                self.textVerified = after["chat"]["available"].flag && reviewed["keyboard_available"].flag && owner["keyboard_available"].flag
                self.attached = true
                self.resize(self.size, force: true)
                model.refresh()
            } catch {
                if self.binding == key { self.fail() }
            }
        }
    }

    private func frame(_ kind: String, sequence: Int64) -> J {
        var command = target.request(kind)
        command["binding"] = .string(binding)
        command["sequence"] = .int(sequence)
        return command
    }

    private func invalidate() {
        if !recording && ready { ready = false }
        revision &+= 1
        display?.needsDisplay = true
    }

    func willResize() {
        guard !recording else { return }
        layoutPending = true
    }

    func resize(_ dimensions: (columns: Int, rows: Int), force: Bool = false) {
        let next = (columns: min(360, max(20, dimensions.columns)), rows: min(120, max(10, dimensions.rows)))
        let pending = layoutPending
        if !force { layoutPending = false }
        guard force || next != size else {
            if pending { invalidate() }
            return
        }
        size = next
        guard attached else {
            reflow(next)
            invalidate()
            return
        }
        ready = false
        needsLivePage = true
        guard sending == nil, let client = model?.chatClient else { return }
        let key = binding
        sending = Task {
            do {
                repeat {
                    guard !Task.isCancelled, self.binding == key, self.ownsBinding, self.sequence < Int64.max - 1
                    else { throw DesktopError.stale }
                    let dimensions = self.size
                    self.sequence += 1
                    var frame = self.frame("resize", sequence: self.sequence)
                    frame["columns"] = .int(Int64(dimensions.columns))
                    frame["rows"] = .int(Int64(dimensions.rows))
                    try await client.chatTerminal(frame)
                    guard self.binding == key, !Task.isCancelled else { return }
                    if dimensions == self.size {
                        self.reflow(dimensions)
                        self.invalidate()
                        break
                    }
                } while true
                self.sending = nil
            } catch {
                if self.binding == key { self.fail() }
            }
        }
    }

    func sendMessage() {
        guard canSend, let output = reviewedOutput, let client = model?.chatClient,
              let composer, !composer.hasMarkedText(), composer.string.utf8.elementsEqual(draft.utf8),
              sequence < Int64.max - 1 else { return }
        let key = binding
        let data = Data(draft.utf8).base64EncodedString()
        sendingMessage = true
        clearComposition()
        notice = ""
        sending = Task {
            do {
                guard self.binding == key, !Task.isCancelled else { return }
                if self.presentationCurrent && self.cursor == output {
                    self.sequence += 1
                    var frame = self.frame("message", sequence: self.sequence)
                    frame["data"] = .string(data)
                    frame["expected_output"] = .int(output)
                    try await client.chatTerminal(frame)
                    guard self.binding == key, !Task.isCancelled else { return }
                    // The reply can reach the display before its acknowledgement.
                    self.waitForReply(after: output)
                } else {
                    self.notice = "The screen changed before sending. The message was cleared. Review the latest output."
                }
                self.sending = nil
                self.sendingMessage = false
                guard self.ownsBinding else { self.handBack(); return }
                self.needsLivePage = true
                self.invalidate()
                if self.size != (self.screen.columns, self.screen.rows) {
                    self.resize(self.size, force: true)
                }
            } catch {
                if self.binding == key { self.fail() }
            }
        }
    }
}
