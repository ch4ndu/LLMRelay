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
    var viewport: (origin: NSPoint, following: Bool, discardedRows: Int)?
    var focusRequested = false
    private(set) var revision = 0
    private(set) var screen = TerminalScreen()
    @Published private(set) var notice = ""
    @Published private(set) var missingOutput = false
    @Published private(set) var ready = false
    @Published private(set) var more = false
    @Published private(set) var failed = false
    @Published private(set) var attached = false
    @Published private(set) var draft = ""
    @Published private(set) var reviewedOutput: Int64?
    @Published private(set) var sendingInput = false
    private var cursor: Int64 = 0
    private var binding = ""
    private var sequence: Int64 = 0
    private var expectedRevision: Int64 = 0
    private var attachSent = false
    private var observedAttachment = false
    private var keyboardVerified = false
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
        guard let display, let document = display.documentView else { return false }
        return foreground && display.window?.firstResponder === document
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

    private var keyboardCurrent: Bool {
        guard let model, attached, observedAttachment, keyboardVerified, ownsBinding,
              model.state["chat"]["available"].flag, target.row(in: model.state)["keyboard_available"].flag else { return false }
        return ready && !more && !failed && !layoutPending && !needsLivePage && atLatest
    }

    private var canCompose: Bool { sending == nil && keyboardCurrent }
    var typingEnabled: Bool { reviewedOutput == cursor && canCompose }

    func didRender(_ painted: Int) {
        guard painted == revision, !ready, !recording, !failed, !more, cursor > 0, !layoutPending,
              !needsLivePage, currentRun, screen.hasCompleteDisplay else { return }
        ready = true
    }

    func startTyping() {
        guard canCompose else {
            notice = "Review the latest live output and clear any text selection before typing."
            return
        }
        notice = ""
        reviewedOutput = cursor
        focusRequested = true
        display?.needsDisplay = true
    }

    private func clearComposition() {
        guard reviewedOutput != nil else { return }
        reviewedOutput = nil
        draft = ""
        focusRequested = false
        display?.needsDisplay = true
    }

    func validateContact() {
        guard !binding.isEmpty else { return }
        if let model, target.row(in: model.state)["attachment_revision"].number == expectedRevision + 1 {
            observedAttachment = true
            if attached && keyboardVerified != target.row(in: model.state)["keyboard_available"].flag {
                handBack()
                notice = "Keyboard access changed. Check the latest output before connecting again. No input will be resent."
                return
            }
        }
        if !ownsBinding || ((reviewedOutput != nil || sendingInput) && !keyboardCurrent) { handBack() }
    }

    func lostFocus() { handBack() }

    func handBack() {
        guard !binding.isEmpty else { return }
        notice = sendingInput ? "Keyboard released. Check what reached Claude. Nothing will be resent." :
            (draft.isEmpty ? "" : "Keyboard released. Unsent text was cleared.")
        let previous = binding
        let detach = frame("detach", sequence: sequence + 1)
        let client = attachSent ? model?.chatClient : nil
        attachSent = false
        keyboardVerified = false
        binding = ""
        sending?.cancel()
        sending = nil
        clearComposition()
        sendingInput = false
        focusRequested = false
        attached = false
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
        handBack()
        failed = true
        ready = false
        notice = recording ? "Couldn’t verify this recording page. Reload from the start." :
            "Contact changed. Claude may still be running. Reconnect to check the latest output. No input will be resent."
        model?.refresh()
    }

    func reloadOutput() {
        guard binding.isEmpty, currentRun else { return }
        cursor = 0
        needsLivePage = false
        screen = TerminalScreen()
        screen.resize(columns: size.columns, rows: size.rows)
        ready = false
        more = false
        notice = ""
        failed = false
        invalidate()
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
                let changed = !data.isEmpty || page["gap"].flag || more || page["more"].flag
                if changed {
                    if sendingInput || (!attached && !binding.isEmpty) { handBack() }
                    if reviewedOutput != nil {
                        clearComposition()
                        notice = "Output changed. Unsent text was cleared. Review the new screen before using the keyboard."
                    }
                    ready = false
                }
                if page["gap"].flag {
                    handBack()
                    screen.gap()
                    missingOutput = true
                    needsLivePage = true
                }
                if !data.isEmpty { screen.feed(data) }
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
        notice = "Checking this terminal…"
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
                self.keyboardVerified = reviewed["keyboard_available"].flag && owner["keyboard_available"].flag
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
        if sendingInput || reviewedOutput != nil || (!binding.isEmpty && !attached) { handBack() }
    }

    func resize(_ dimensions: (columns: Int, rows: Int), force: Bool = false) {
        let next = (columns: min(360, max(20, dimensions.columns)), rows: min(120, max(10, dimensions.rows)))
        let pending = layoutPending
        layoutPending = false
        guard force || next != size else {
            if pending { invalidate() }
            return
        }
        if sendingInput || reviewedOutput != nil { handBack() }
        size = next
        guard attached else {
            screen.resize(columns: next.columns, rows: next.rows)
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
                    self.screen.resize(columns: dimensions.columns, rows: dimensions.rows)
                    self.invalidate()
                    if dimensions == self.size { break }
                } while true
                self.sending = nil
            } catch {
                if self.binding == key { self.fail() }
            }
        }
    }

    func type(_ input: String) {
        guard !input.isEmpty, typingEnabled else { return }
        switch input {
        case "\u{7f}" where !draft.isEmpty:
            draft.removeLast()
        case "\r" where !draft.isEmpty:
            send(screen.bracketedPaste ? "\u{1b}[200~" + draft + "\u{1b}[201~" : draft)
        case "\r", "\t", "\u{7f}", "\u{3}", "\u{1b}", "\u{1b}[Z", "\u{1b}[A", "\u{1b}[B",
             "\u{1b}[C", "\u{1b}[D", "\u{1b}OA", "\u{1b}OB", "\u{1b}OC", "\u{1b}OD":
            guard draft.isEmpty else { notice = "Finish or clear the local text before sending a control key."; return }
            send(input)
        default:
            paste(input)
        }
    }

    func paste(_ input: String) {
        guard typingEnabled, !input.isEmpty else { return }
        let capacity = 16_384 - (screen.bracketedPaste ? 12 : 0)
        guard input.utf8.count <= capacity - draft.utf8.count else {
            notice = "This text won’t fit in one send. Use a smaller selection."
            return
        }
        guard !input.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) && ![10, 13].contains($0.value) })
        else { notice = "Use plain text without control characters."; return }
        guard screen.bracketedPaste || !input.contains(where: \.isNewline) else {
            notice = "This terminal accepts one line at a time."
            return
        }
        notice = ""
        draft.append(input)
    }

    private func send(_ input: String) {
        guard typingEnabled, let output = reviewedOutput, let client = model?.chatClient,
              sequence < Int64.max - 1 else { handBack(); return }
        let key = binding
        clearComposition()
        sendingInput = true
        notice = "Checking this screen and keyboard access…"
        sending = Task {
            do {
                guard self.binding == key, !Task.isCancelled, self.keyboardCurrent, self.cursor == output
                else { throw DesktopError.stale }
                self.sequence += 1
                var frame = self.frame("input", sequence: self.sequence)
                frame["data"] = .string(Data(input.utf8).base64EncodedString())
                frame["expected_output"] = .int(output)
                try await client.chatTerminal(frame)
                guard self.binding == key, !Task.isCancelled else { return }
                guard self.keyboardCurrent, self.cursor == output else { throw DesktopError.stale }
                self.sending = nil
                self.sendingInput = false
                self.needsLivePage = true
                self.invalidate()
                self.notice = "Sent once. Review the current screen before choosing Use keyboard again."
            } catch {
                if self.binding == key { self.fail() }
            }
        }
    }
}
