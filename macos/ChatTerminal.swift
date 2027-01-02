import AppKit
import Combine

@MainActor
final class ChatTerminal: ObservableObject, TerminalKeyboard {
    let target: ChatTarget
    let recording: Bool
    let native: Bool
    private weak var model: DesktopModel?
    private let route: DesktopBinding
    private let identity: DesktopIdentity?
    weak var display: NSScrollView?
    weak var composer: NSTextView?
    var typingEnabled: Bool { native && attached && inputReady && job == attachedJob }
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

    // A terminal keeps its size after its view closes, and the service doesn't report that size.
    private static var nativeSizes: [ChatTarget: (columns: Int, rows: Int)] = [:]
    private static let inputLimit = 16_384
    @Published private(set) var inputReady = false
    private var job: Int64?
    private var attachedJob: Int64?
    private var queued: [Data] = []
    private var writing = false
    private var resizePending = false
    private var reads = 0
    private var attachingKey = ""

    init(model: DesktopModel, target: ChatTarget, recording: Bool) {
        self.model = model
        self.target = target
        self.recording = recording
        native = target.row(in: model.state).nativeChat != nil
        route = model.preparationRoute
        identity = model.identity
        if native { screen = nativeScreen() }
    }

    private func nativeScreen() -> TerminalScreen {
        // The service opens each terminal at 112 by 34.
        let dimensions = Self.nativeSizes[target] ?? (columns: 112, rows: 34)
        var blank = TerminalScreen()
        blank.resize(columns: dimensions.columns, rows: dimensions.rows)
        return blank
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

    private func keyboardAvailable(in state: J) -> Bool {
        (native || state["chat"]["available"].flag) && target.row(in: state)["keyboard_available"].flag
    }

    private var canCompose: Bool { sending == nil && !sendingMessage && presentationCurrent }
    var canSend: Bool { reviewedOutput == cursor && draft.validChatMessage && canCompose }

    private func waitForReply(after output: Int64) {
        guard let model, output > (model.chatReplyCursors[target] ?? -1) else { return }
        model.chatReplyCursors[target] = output
    }

    func didRender(_ painted: Int) {
        guard painted == revision, !ready, !recording, !failed, !more, !layoutPending, !needsLivePage, currentRun,
              native ? job != nil : cursor > 0 && screen.hasCompleteDisplay else { return }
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
            let available = keyboardAvailable(in: model.state)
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
        if native {
            notice = writing ? "Some typing may have reached the terminal. Check it before typing again. Nothing will be resent." :
                (queued.isEmpty ? "" : "Keyboard released. Unsent typing was cleared.")
        } else {
            notice = sendingMessage ? "Delivery is uncertain. Check the conversation. Nothing will be resent." :
                (draft.isEmpty ? "" : "Disconnected. Unsent text was cleared.")
        }
        queued = []
        writing = false
        resizePending = false
        attachedJob = nil
        attachingKey = ""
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
        if !native { reflow(size) }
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
        let uncertain = sendingMessage || writing
        handBack()
        failed = true
        ready = false
        if !uncertain {
            notice = native ? "The connection changed. This terminal may still be running. Reconnect to check it. Nothing will be resent." : recording ? "Couldn’t verify this recording page. Reload from the start." :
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
        job = nil
        inputReady = false
        if native {
            screen = nativeScreen()
        } else {
            screen = TerminalScreen()
            screen.resize(columns: size.columns, rows: size.rows)
        }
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

    private func observeNative(_ client: NativeClient) async {
        do {
            while !Task.isCancelled && currentRun && !failed {
                // Attach names the last page shown, so no read may overlap it.
                if attachingKey.isEmpty { try await readNative(client) }
                try await Task.sleep(nanoseconds: more ? 2_000_000 : binding.isEmpty ? 200_000_000 : 50_000_000)
            }
        } catch {
            if !Task.isCancelled && currentRun { fail() }
        }
    }

    private func readNative(_ client: NativeClient) async throws {
        let request: J = ["chat_id": .string(target.id), "epoch": .string(target.epoch), "cursor": .int(cursor), "mode": "live"]
        reads += 1
        defer { reads -= 1 }
        let page = try await client.read("/api/chat/read", body: request)
        guard !Task.isCancelled, currentRun, !failed, request["cursor"].number == cursor else { return }
        guard let data = page.chatChunk(for: request), let next = page["next"].number, let latest = page["job"].number
        else { throw DesktopError.invalid }
        if page["gap"].flag && cursor != 0 {
            // Only a read from the start of the retained output can be reviewed after a gap.
            let uncertain = writing, connected = !binding.isEmpty
            handBack()
            let warning = notice
            reloadOutput()
            notice = uncertain ? warning : connected ?
                "Output arrived faster than it could be shown, so the keyboard was released. Review the terminal before taking it again." : ""
            return
        }
        let changed = !data.isEmpty || page["gap"].flag || more || page["more"].flag || job != latest
        if page["gap"].flag { screen.gap() }
        screen.feed(data)
        cursor = next
        if missingOutput != screen.hasGap { missingOutput = screen.hasGap }
        if more != page["more"].flag { more = page["more"].flag }
        if inputReady != page["input_ready"].flag { inputReady = page["input_ready"].flag }
        if job != latest {
            job = latest
            ready = false
        }
        if !binding.isEmpty, latest != attachedJob || !inputReady {
            let uncertain = writing
            handBack()
            if !uncertain {
                notice = "The program in front changed or couldn’t be checked, so the keyboard was released. Unsent typing was cleared. Review the terminal before taking it again."
            }
        }
        if changed { invalidate() }
        validateContact()
    }

    func observe() async {
        guard let client = model?.chatClient, currentRun else { return }
        if native {
            if !recording { await observeNative(client) }
            return
        }
        do {
            while !Task.isCancelled && currentRun && !failed {
                let request: J = ["chat_id": .string(target.id), "epoch": .string(target.epoch),
                                  "cursor": .int(cursor), "mode": recording ? "recording" : "live"]
                let readRevision = revision
                let page = try await client.read("/api/chat/read", body: request)
                guard !Task.isCancelled, currentRun, !failed else { return }
                guard let data = page.chatChunk(for: request), let next = page["next"].number, page.fields["job"] == nil
                else { throw DesktopError.invalid }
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
        guard !native || inputReady else {
            notice = "Typing isn’t ready yet. Review the terminal and try again."
            return
        }
        let key = UUID().uuidString.lowercased()
        let output = cursor
        let reviewedJob = job
        attachedJob = reviewedJob
        notice = ""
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
                // Ordinary terminal output can continue here. A different program in front cannot.
                let unchanged = self.native ? self.inputReady && self.job == reviewedJob :
                    self.ready && self.atLatest && !self.more && self.cursor == output
                guard self.ownsBinding, unchanged, self.native || !self.layoutPending, !WorkspaceIndex(fresh).restoreHeld,
                      self.target.row(in: fresh).matches(reviewed, "state", "attachment_revision", "limited", "folder", "project_id", "keyboard_available")
                else { throw DesktopError.stale }
                var attach = self.frame("attach", sequence: 0)
                attach["expected_attachment_revision"] = .int(expected)
                attach["expected_output"] = .int(output)
                if let reviewedJob, self.native {
                    self.attachingKey = key
                    while self.reads > 0 { try await Task.sleep(nanoseconds: 5_000_000) }
                    guard self.binding == key, !Task.isCancelled else { return }
                    guard self.ownsBinding, self.job == reviewedJob, self.inputReady else { throw DesktopError.stale }
                    attach["expected_output"] = .int(self.cursor)
                    attach["expected_job"] = .int(reviewedJob)
                }
                self.attachSent = true
                try await client.chatTerminal(attach)
                guard self.binding == key, !Task.isCancelled else { return }
                self.attachingKey = ""
                let after = try await client.read("/api/state")
                guard self.binding == key, !Task.isCancelled else { return }
                let owner = self.target.row(in: after)
                guard self.ownsBinding, !WorkspaceIndex(after).restoreHeld,
                      owner.matches(reviewed, "state", "limited", "folder", "project_id"),
                      owner["attachment_revision"].number == expected + 1 else { throw DesktopError.stale }
                self.sending = nil
                self.notice = ""
                self.textVerified = reviewed["keyboard_available"].flag && self.keyboardAvailable(in: after)
                self.attached = true
                self.resize(self.size, force: true)
                model.refresh()
            } catch {
                guard self.binding == key else { return }
                guard self.native else { self.fail(); return }
                self.handBack()
                self.reloadOutput()
                self.notice = "The keyboard wasn’t taken because the terminal changed. Review it and try again."
                model.refresh()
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
        if !recording && !native && ready { ready = false }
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
        if native {
            // Only the keyboard owner can resize the running terminal, so a watcher keeps its real size.
            resizePending = attached
            if pending { invalidate() }
            pump()
            return
        }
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

    func type(_ input: String) {
        // AppKit reports unmapped function keys as private characters that no terminal understands.
        guard !input.unicodeScalars.contains(where: { (0xF700...0xF8FF).contains($0.value) }) else { return }
        enqueue(Data(input.utf8))
    }

    func acceptsPaste() -> Bool {
        if typingEnabled && ownsBinding { return true }
        if !binding.isEmpty { handBack() }
        notice = "The keyboard was released. This typing was not sent. Review the terminal before taking it again."
        return false
    }

    func paste(_ text: String) {
        let allowed: Set<UInt32> = [9, 10, 13]
        guard !text.unicodeScalars.contains(where: { $0.properties.generalCategory == .control && !allowed.contains($0.value) })
        else { notice = "Paste plain text without control characters."; return }
        guard screen.bracketedPaste || !text.contains(where: \.isNewline) else {
            notice = "Paste one line at a time here. Press Return to run it."
            return
        }
        let bytes = Data((screen.bracketedPaste ? "\u{1b}[200~" + text + "\u{1b}[201~" : text).utf8)
        guard bytes.count <= Self.inputLimit else {
            notice = "Paste up to 16 KiB at a time. This paste was not sent."
            return
        }
        enqueue(bytes)
    }

    private func enqueue(_ bytes: Data) {
        guard !bytes.isEmpty, acceptsPaste() else { return }
        guard queued.reduce(bytes.count, { $0 + $1.count }) <= 4 * Self.inputLimit else {
            handBack()
            notice = "The terminal isn’t keeping up, so the keyboard was released. Some typing may have arrived. Nothing will be resent."
            return
        }
        if !notice.isEmpty { notice = "" }
        if !atLatest, let text = display?.documentView as? NSTextView {
            text.setSelectedRange(NSRange(location: (text.string as NSString).length, length: 0))
            text.scrollToEndOfDocument(nil)
        }
        queued.append(bytes)
        pump()
    }

    // Each frame holds whole keys and pastes, so a refusal cannot leave a paste half open.
    private func nextInput() -> Data {
        var bytes = queued.removeFirst()
        while let next = queued.first, bytes.count + next.count <= Self.inputLimit {
            bytes.append(next)
            queued.removeFirst()
        }
        return bytes
    }

    private func pump() {
        guard native, attached, sending == nil, resizePending || !queued.isEmpty, let client = model?.chatClient else { return }
        let key = binding
        sending = Task {
            do {
                while self.resizePending || !self.queued.isEmpty {
                    guard self.binding == key, !Task.isCancelled else { return }
                    guard self.typingEnabled, self.ownsBinding, self.sequence < Int64.max - 1 else { throw DesktopError.stale }
                    self.sequence += 1
                    if self.resizePending {
                        self.resizePending = false
                        let dimensions = self.size
                        var frame = self.frame("resize", sequence: self.sequence)
                        frame["columns"] = .int(Int64(dimensions.columns))
                        frame["rows"] = .int(Int64(dimensions.rows))
                        try await client.chatTerminal(frame)
                        Self.nativeSizes[self.target] = dimensions
                        self.screen.resize(columns: dimensions.columns, rows: dimensions.rows)
                        self.invalidate()
                    } else {
                        var frame = self.frame("input", sequence: self.sequence)
                        frame["data"] = .string(self.nextInput().base64EncodedString())
                        self.writing = true
                        try await client.chatTerminal(frame)
                        guard self.binding == key, !Task.isCancelled else { return }
                        self.writing = false
                    }
                }
                if self.binding == key { self.sending = nil }
            } catch {
                guard self.binding == key else { return }
                let uncertain = self.writing
                self.handBack()
                if !uncertain { self.notice = "The terminal changed, so the keyboard was released. Review it before taking the keyboard again." }
                self.model?.refresh()
            }
        }
    }

    func sendMessage() {
        guard !native, canSend, let output = reviewedOutput, let client = model?.chatClient,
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
