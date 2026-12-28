import AppKit
import Darwin
import SwiftUI

struct WatchBinding: Equatable {
    let identity: DesktopIdentity
    let binding: J
    let interactive: Bool
    private let taskID, attemptID, provider, role, folder: String
    var manager: Bool { role == "manager" }
    var sessionID: String { binding["session_id"].text }
    var epoch: String { binding["transcript_epoch"].text }

    init?(identity: DesktopIdentity?, directory: String?, session: J) {
        let process = session["process_identity"]
        guard let identity, !identity.incarnation.isEmpty,
              let directory, directory.hasPrefix("/"), desktopDigest(directory) == identity.instanceKey,
              [session.id, session["role_generation_id"].text, session["transcript_epoch"].text]
                .allSatisfy({ UUID(uuidString: $0) != nil }),
              (process["pid"].number ?? 0) > 0, (process["process_group_id"].number ?? 0) > 0,
              ["native_start_marker", "observed_started_at"].allSatisfy({ (1...512).contains(process[$0].text.utf8.count) })
        else { return nil }
        self.identity = identity
        binding = ["session_id": session["id"], "role_generation_id": session["role_generation_id"],
                   "transcript_epoch": session["transcript_epoch"], "process": process]
        interactive = session["terminal_input_supported"].flag
        taskID = session["task_id"].text
        attemptID = session["attempt_id"].text
        provider = session["provider"].text
        role = session["role"].text
        folder = session["launch"]["cwd"].text
    }
}

// Watch keeps a connection for one run. Chat uses one connection
// per request from this process. Never retry an uncertain keypress.
final class TerminalSocket: @unchecked Sendable {
    private let queue = DispatchQueue(label: "app.taskdeck.terminal", qos: .userInitiated)
    private var fd: Int32 = -1
    private let lock = NSLock()
    private var closed = false
    private let cancellation: Progress?
    private let deadline: DispatchTime

    fileprivate init(cancellation: Progress? = nil, deadline: DispatchTime = .distantFuture) {
        self.cancellation = cancellation
        self.deadline = deadline
    }

    deinit { if fd >= 0 { Darwin.close(fd) } }

    fileprivate func close() {
        // Cancel queued input immediately, even while the socket waits for a reply.
        markClosed()
        queue.async { self.disconnect() }
    }

    private var isClosed: Bool {
        lock.lock()
        defer { lock.unlock() }
        return closed
    }

    private func markClosed(interrupt: Bool = false) {
        lock.lock()
        if interrupt, !closed, fd >= 0 { _ = Darwin.shutdown(fd, SHUT_RDWR) }
        closed = true
        lock.unlock()
    }

    private func checkActive() throws {
        if cancellation?.isCancelled == true { throw CancellationError() }
        guard !isClosed, DispatchTime.now() < deadline else { throw DesktopError.unavailable }
    }

    private func disconnect() {
        markClosed()
        if fd >= 0 { Darwin.close(fd); fd = -1 }
    }

    fileprivate func submit(_ commands: [J], complete: @escaping @MainActor @Sendable (Result<J, Error>) -> Void) {
        queue.async {
            do {
                var result = J.null
                for command in commands {
                    let reply = try self.exchange(command)
                    guard reply["ok"].flag else { throw DesktopError.stale }
                    result = reply["result"]
                    if command["kind"] == "attachment_detach" {
                        guard result["detached"].flag, result["provider_stopped"] == false else { throw DesktopError.invalid }
                    }
                }
                let response = result
                DispatchQueue.main.async { complete(.success(response)) }
            } catch {
                self.disconnect()
                DispatchQueue.main.async { complete(.failure(error)) }
            }
        }
    }

    fileprivate func connect(_ identity: DesktopIdentity, complete: @escaping @MainActor @Sendable (Bool) -> Void) {
        queue.async {
            do {
                guard !self.isClosed, self.fd == -1 else { throw DesktopError.unavailable }
                try self.openSocket(identity.instanceKey)
                try self.negotiate(identity, kind: "attachment", features: ["control_requests_v1", "attachment_v1"])
                DispatchQueue.main.async { complete(true) }
            } catch {
                self.disconnect()
                DispatchQueue.main.async { complete(false) }
            }
        }
    }

    // Keep this declaration paired with protocol::DESKTOP_FEATURES.
    private static let desktopFeatures: [J] = [
        "control_requests_v1", "native_companion_v1", "native_desktop_v1", "workspace_setup_v1", "desktop_target_v1",
        "history_view_v1", "provider_validation_v1", "multi_workflow_v1", "single_agent_presets_v1",
        "task_interactions_v1", "history_insights_v1", "workflow_comparisons_v1",
        "schedule_execution_authorization_v1", "schedule_occurrence_stop_intent_v1", "project_knowledge_v1"
    ]

    static func chatDesktop(_ request: J, root: String, identity: DesktopIdentity,
                            cancellation: Progress, deadline: DispatchTime) throws -> Data {
        guard (request["path"] == "/api/chat/read" && request["body"].validChatRead) ||
              (request["path"] == "/api/chat/terminal" && request["body"].validChatTerminal)
        else { throw DesktopError.invalid }
        return try attachedDesktop(request, root: root, identity: identity, cancellation: cancellation, deadline: deadline)
    }

    private static func attachedDesktop(_ request: J, root: String, identity: DesktopIdentity,
                                        cancellation: Progress, deadline: DispatchTime) throws -> Data {
        guard root.hasPrefix("/"), root.utf8.count <= 4096, desktopDigest(root) == identity.instanceKey,
              !identity.incarnation.isEmpty, request["incarnation"].text == identity.incarnation else {
            throw DesktopError.changed
        }
        guard request.fields.count == 4, request["method"] == "POST" else { throw DesktopError.invalid }
        let socket = TerminalSocket(cancellation: cancellation, deadline: deadline)
        defer {
            cancellation.cancellationHandler = nil
            socket.disconnect()
        }
        try socket.checkActive()
        try socket.openSocket(identity.instanceKey)
        cancellation.cancellationHandler = { [weak socket] in socket?.markClosed(interrupt: true) }
        try socket.negotiate(identity, kind: "human_cli", features: desktopFeatures)
        try socket.checkActive()
        let reply = try socket.exchange(["kind": "desktop", "instance_key": .string(identity.instanceKey), "request": request])
        try socket.checkActive()
        guard reply["ok"].flag, reply["error"].isNull, reply["protocol_error"].isNull,
              !reply["result"].fields.isEmpty else { throw DesktopError.uncertain }
        return try JSONEncoder().encode(reply["result"])
    }

    private func negotiate(_ identity: DesktopIdentity, kind: J, features: [J]) throws {
        let generation: J = 6
        let hello = try exchange(["kind": "hello", "generation": generation, "client_kind": kind,
                                  "required_features": .array(features)])
        let info = hello["descriptor"]
        let supported = info["supported_features"].items
        guard hello["ok"].flag, hello["error"].isNull, hello["protocol_error"].isNull,
              info["generation"] == generation, info["instance_id"].present, info["server_version"].present,
              features.allSatisfy({ supported.contains($0) }),
              hello["instance_key"].text == identity.instanceKey,
              hello["incarnation"].text == identity.incarnation else { throw DesktopError.changed }
    }

    private func openSocket(_ key: String) throws {
        // Mirrors short_socket_directory in config.rs. The digest comes from
        // the canonical service directory, never a path supplied by an agent.
        let directory = "/private/tmp/agentpane-\(key.prefix(20))"
        let path = directory + "/control.sock"
        var info = stat()
        guard lstat(directory, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_mode & 0o077 == 0, info.st_uid == geteuid(),
              lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK,
              info.st_mode & 0o077 == 0, info.st_uid == geteuid() else { throw DesktopError.unavailable }
        fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        var enabled: Int32 = 1
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        let timeSize = socklen_t(MemoryLayout<timeval>.size)
        guard fd >= 0, fcntl(fd, F_SETFD, FD_CLOEXEC) != -1,
              setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size)) == 0,
              setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, timeSize) == 0,
              setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, timeSize) == 0 else { throw DesktopError.unavailable }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let bytes = path.utf8CString
        guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else { throw DesktopError.invalid }
        withUnsafeMutableBytes(of: &address.sun_path) { target in
            bytes.withUnsafeBytes { target.copyBytes(from: $0) }
        }
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        var user: uid_t = 0, group: gid_t = 0
        guard connected == 0, getpeereid(fd, &user, &group) == 0, user == geteuid() else { throw DesktopError.unavailable }
    }

    private func exchange(_ value: J) throws -> J {
        var data = try JSONEncoder().encode(value)
        data.append(10)
        try data.withUnsafeBytes { bytes in
            guard let base = bytes.baseAddress else { throw DesktopError.invalid }
            var start = 0
            while start < bytes.count {
                try checkActive()
                let sent = Darwin.send(fd, base.advanced(by: start), bytes.count - start, 0)
                if sent < 0 && errno == EINTR { continue }
                guard sent > 0 else { throw DesktopError.unavailable }
                start += sent
            }
        }
        var response = Data()
        var bytes = [UInt8](repeating: 0, count: 16384)
        let limit = 2 * 1024 * 1024
        while response.count < limit {
            try checkActive()
            let n = Darwin.recv(fd, &bytes, min(bytes.count, limit - response.count), 0)
            if n < 0 && errno == EINTR { continue }
            guard n > 0 else { throw DesktopError.unavailable }
            response.append(contentsOf: bytes.prefix(n))
            if response.last == 10 { return try JSONDecoder().decode(J.self, from: response) }
        }
        throw DesktopError.tooLarge
    }
}

struct WatchOutput {
    private(set) var screen = TerminalScreen()
    private(set) var sequence: Int64 = 0

    mutating func resize(_ size: (columns: Int, rows: Int)) {
        screen.resize(columns: size.columns, rows: size.rows)
    }

    mutating func receive(_ page: J, epoch: String) throws {
        guard page["next_epoch"].text == epoch, case .array(let frames) = page["frames"],
              case .bool(let more) = page["has_more"], let next = page["next_sequence"].number, next >= sequence,
              !more || next > sequence else { throw DesktopError.invalid }
        var last = sequence
        var gap = false
        var chunks: [Data?] = []
        for frame in frames {
            if frame["gap"].flag { gap = true; chunks.append(nil); continue }
            guard frame["epoch"].text == epoch, let n = frame["sequence"].number, n > last,
                  frame["encoding"] == "base64", let bytes = Data(base64Encoded: frame["data"].text)
            else { throw DesktopError.invalid }
            last = n
            chunks.append(bytes)
        }
        guard next == last || (gap && last == sequence) else { throw DesktopError.invalid }
        for chunk in chunks {
            if let chunk { screen.feed(chunk) } else { screen.gap() }
        }
        sequence = next
    }
}

@MainActor
final class WatchTerminal: ObservableObject {
    enum Mode { case opening, watching, occupied, taking, typing, returning, failed }
    @Published private(set) var mode = Mode.opening
    @Published private(set) var notice = ""
    private(set) var revision = 0
    weak var display: NSScrollView?
    var viewport: (origin: NSPoint, following: Bool, discardedRows: Int)?
    var viewportCell: NSSize?
    var focusRequested = false
    let run: WatchBinding
    private weak var model: DesktopModel?
    private let route: DesktopBinding
    private let keyboardProblem: @MainActor (WatchBinding, DesktopModel) async -> String?
    private var wire: TerminalSocket?
    private var output = WatchOutput()
    private var size = (columns: 120, rows: 32)
    private var nextRenewal = 0.0
    private var sending = 0
    private let owner = UUID().uuidString
    var screen: TerminalScreen { output.screen }
    var ownsKeyboard: Bool { model?.terminalOwner == owner }
    var canTake: Bool {
        guard let model, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil else { return false }
        return (mode == .watching || mode == .occupied) && currentRun && inputAvailable
    }

    init(_ run: WatchBinding, model: DesktopModel,
         keyboardProblem: @escaping @MainActor (WatchBinding, DesktopModel) async -> String?) {
        self.run = run
        self.model = model
        route = model.preparationRoute
        self.keyboardProblem = keyboardProblem
    }

    private func attach(_ control: Bool) -> J {
        ["kind": "attach", "session_id": .string(run.sessionID), "owner_id": .string("taskdeck-\(owner)"),
         "seconds": 30, "view_only": .bool(!control), "takeover": false, "expected_binding": run.binding]
    }

    var currentRun: Bool {
        guard let model, model.preparationRoute == route else { return false }
        let scope = SessionScope(model)
        let agent = scope.agent(model.state.row("active_sessions", run.sessionID))
        return scope.watchBinding(for: agent) == run
    }

    private var inputAvailable: Bool {
        guard run.interactive, let model else { return false }
        let session = model.state.row("active_sessions", run.sessionID)
        return session.promptMatchesCurrentRun && model.state.terminalPermission(for: session) == nil
    }

    func start() {
        guard wire == nil, currentRun else { return }
        let client = TerminalSocket()
        wire = client
        notice = ""
        mode = .opening
        client.connect(run.identity) { [weak self] ready in
            guard let self, self.wire === client else { return }
            guard ready, self.currentRun else {
                self.fail("Can’t connect to this session. Choose Check again and check for a service update.")
                return
            }
            self.send([self.attach(false)]) { response in
                guard response["mode"] == "watch" else { throw DesktopError.invalid }
                self.mode = .watching
                self.poll()
            }
        }
    }

    func stop() {
        wire?.close()
        wire = nil
        focusRequested = false
        if model?.terminalOwner == owner { model?.terminalOwner = "" }
        sending = 0
        mode = .failed
    }

    private func fail(_ text: String) {
        stop()
        notice = text
    }

    private func send(_ commands: [J], success: @escaping (J) throws -> Void) {
        guard let client = wire else { return }
        client.submit(commands) { [weak self] response in
            guard let self, self.wire === client else { return }
            guard self.currentRun else { self.stop(); return }
            do { try success(response.get()) }
            catch {
                if self.mode == .returning {
                    self.fail("Couldn’t confirm that typing ended. Check the session before trying again.")
                } else if self.sending > 0 {
                    self.fail("Disconnected. Some typing may have reached the agent. Check the prompt before typing again.")
                } else {
                    self.fail("Session disconnected. Check its status, then reconnect to watch.")
                }
            }
        }
    }

    private func poll() {
        guard let client = wire, mode != .returning else { return }
        guard currentRun else { stop(); return }
        if (mode == .taking || mode == .typing) && !ownsKeyboard {
            fail("Keyboard control changed. Reconnect to watch this session.")
            return
        }
        if mode == .typing && ProcessInfo.processInfo.systemUptime >= nextRenewal {
            nextRenewal = ProcessInfo.processInfo.systemUptime + 10
            send([["kind": "attachment_renew", "seconds": 30]]) { reply in
                guard reply["mode"] == "owner" else { throw DesktopError.stale }
            }
        }
        send([["kind": "attachment_transcript", "after_epoch": .string(run.epoch),
               "after_sequence": .int(output.sequence), "limit_bytes": 65536]]) { page in
            let gap = self.screen.hasGap
            try self.output.receive(page, epoch: self.run.epoch)
            if gap != self.screen.hasGap { self.objectWillChange.send() }
            if !page["frames"].items.isEmpty { self.invalidateDisplay() }
            let delay = page["has_more"].flag ? 0 : self.mode == .typing ? 50 : 300
            DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(delay)) { [weak self] in
                guard let self, self.wire === client else { return }
                self.poll()
            }
        }
    }

    func take() {
        guard canTake, let client = wire, let model else { return }
        model.terminalOwner = owner
        mode = .taking
        notice = ""
        Task {
            let problem = await keyboardProblem(run, model)
            guard wire === client else { return }
            guard ownsKeyboard else { fail("Keyboard control changed. Reconnect to watch this session."); return }
            guard problem == nil, currentRun, inputAvailable,
                  !model.busy, model.confirmation == nil else {
                model.terminalOwner = ""
                notice = problem ?? "The session changed. Check again before taking the keyboard."
                mode = .watching
                return
            }
            requestKeyboard(model)
        }
    }

    private func requestKeyboard(_ model: DesktopModel) {
        send([["kind": "attachment_detach", "return_keyboard": false], attach(true)]) { reply in
            guard self.mode == .taking, self.ownsKeyboard, self.inputAvailable, !model.busy, model.confirmation == nil else {
                throw DesktopError.stale
            }
            if reply["mode"] == "owner", reply["takeover"] == false {
                self.nextRenewal = ProcessInfo.processInfo.systemUptime + 10
                self.focusRequested = true
                self.mode = .typing
                self.resize(self.size, force: true)
            } else {
                guard reply["mode"] == "view_only" || reply["mode"] == "watch" else { throw DesktopError.invalid }
                self.mode = .occupied
                self.notice = reply["mode"] == "view_only"
                    ? "Another terminal has the keyboard. Release it there, then try again."
                    : "View only. You can watch this agent’s activity."
                if model.terminalOwner == self.owner { model.terminalOwner = "" }
            }
        }
    }

    func handBack() {
        guard mode == .typing, ownsKeyboard else { return }
        guard currentRun else { stop(); return }
        mode = .returning
        focusRequested = false
        send([["kind": "attachment_detach", "return_keyboard": true]]) { _ in
            self.stop()
            self.start()
            self.model?.refresh()
        }
    }

    func resize(_ dimensions: (columns: Int, rows: Int), force: Bool = false) {
        let value = (columns: max(20, min(360, dimensions.columns)), rows: max(10, min(120, dimensions.rows)))
        guard force || size != value else { return }
        size = value
        guard mode == .typing, ownsKeyboard, currentRun else { return }
        send([["kind": "attachment_resize", "cols": .int(Int64(size.columns)), "rows": .int(Int64(size.rows))]]) { reply in
            guard reply["cols"].number == Int64(value.columns), reply["rows"].number == Int64(value.rows)
            else { throw DesktopError.invalid }
            self.output.resize(value)
            self.invalidateDisplay()
        }
    }

    private func invalidateDisplay() {
        revision &+= 1
        display?.needsDisplay = true
    }

    func type(_ input: String) {
        guard mode == .typing, ownsKeyboard, currentRun, !input.isEmpty else { return }
        guard inputAvailable else {
            notice = "Choose Finish typing and review the current request before sending more input."
            return
        }
        let bytes = Data(input.utf8)
        guard bytes.count <= 65536 else { notice = "Paste a smaller section at a time."; return }
        guard sending + bytes.count <= 128 * 1024 else { notice = "Wait for the prompt. Check what the agent received before sending more."; return }
        sending += bytes.count
        send([["kind": "attachment_send_input", "data_base64": .string(bytes.base64EncodedString())]]) { reply in
            guard reply["written"].number == Int64(bytes.count) else { throw DesktopError.uncertain }
            self.sending -= bytes.count
        }
    }

    func paste(_ string: String) {
        guard !string.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) && ![9,10,13].contains($0.value) })
        else { notice = "Paste plain text without control characters."; return }
        if screen.bracketedPaste { type("\u{1b}[200~" + string + "\u{1b}[201~") }
        else if string.contains(where: \.isNewline) { notice = "Paste one line at a time here. Press Return to send it." }
        else { type(string) }
    }
}

@MainActor
protocol TerminalDisplay: AnyObject {
    var display: NSScrollView? { get set }
    var viewport: (origin: NSPoint, following: Bool, discardedRows: Int)? { get set }
    var focusRequested: Bool { get set }
    var revision: Int { get }
    var screen: TerminalScreen { get }
    var currentRun: Bool { get }
    var typingEnabled: Bool { get }
    func resize(_ dimensions: (columns: Int, rows: Int), force: Bool)
    func handBack()
    func lostFocus()
}

extension WatchTerminal: TerminalDisplay {
    var typingEnabled: Bool { mode == .typing && ownsKeyboard }
    func lostFocus() {}
}

struct WatchFont: Equatable {
    let size: CGFloat
    let lineHeight: CGFloat

    init(studio: StudioStyle, size: Int?) {
        if let size, (10...24).contains(size) {
            self.size = CGFloat(size) * studio.textScale
            lineHeight = ceil(self.size * 1.5)
        } else {
            self.size = studio.codeSize
            lineHeight = studio.codeLineHeight
        }
    }
}

@MainActor
struct WatchTerminalView<Source: ObservableObject & TerminalDisplay>: NSViewRepresentable {
    @ObservedObject var terminal: Source
    var watchFont: WatchFont? = nil

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = TerminalScroll()
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        let text = TerminalText(frame: .zero)
        text.font = text.fontRegular
        text.isEditable = false
        text.isSelectable = true
        text.isRichText = false
        text.isAutomaticLinkDetectionEnabled = false
        text.drawsBackground = false
        text.isVerticallyResizable = true
        text.isHorizontallyResizable = true
        text.autoresizingMask = [.width, .height]
        text.textContainer?.widthTracksTextView = false
        text.textContainer?.containerSize = NSSize(width: 100_000, height: 10_000_000)
        text.textContainer?.lineFragmentPadding = 0
        text.textContainerInset = NSSize(width: 10, height: 8)
        text.maxSize = NSSize(width: 100_000, height: 10_000_000)
        scroll.documentView = text
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let scroll = scroll as? TerminalScroll, let text = scroll.documentView as? TerminalText else { return }
        if terminal.display !== scroll {
            (terminal.display?.documentView as? TerminalText)?.saveViewport()
            terminal.display = scroll
        }
        text.terminal = terminal
        if text.watchFont != watchFont {
            text.saveViewport()
            text.watchFont = watchFont
            scroll.fontChanged()
        }
        scroll.needsDisplay = true
    }

    static func dismantleNSView(_ nsView: NSScrollView, coordinator: ()) {
        guard let text = nsView.documentView as? TerminalText else { return }
        if let terminal = text.terminal, terminal.display === nsView {
            text.saveViewport()
            terminal.lostFocus()
            terminal.display = nil
        }
        text.terminal = nil
    }
}

private final class TerminalScroll: NSScrollView {
    private var last = NSSize.zero
    private var deferred: DispatchWorkItem?

    func fontChanged() {
        deferred?.cancel()
        last = .zero
        needsLayout = true
    }

    // Transcript processing continues for hidden panes. Only build attributed text on display.
    override func viewWillDraw() {
        if !visibleRect.isEmpty, let text = documentView as? TerminalText,
           let terminal = text.terminal, terminal.display === self {
            text.update(terminal)
        }
        super.viewWillDraw()
    }

    override func scrollWheel(with event: NSEvent) {
        let page: NSResponder? = superview?.enclosingScrollView ?? nextResponder
        guard let text = documentView as? TerminalText, text.clickedForScrolling,
              window?.firstResponder === text else {
            page?.scrollWheel(with: event)
            return
        }
        let viewport = contentView.bounds
        let vertical = abs(event.scrollingDeltaY) > abs(event.scrollingDeltaX)
        if vertical && (event.scrollingDeltaY > 0 ? viewport.minY <= 0 : viewport.maxY >= text.bounds.maxY) {
            page?.scrollWheel(with: event)
        } else {
            super.scrollWheel(with: event)
        }
    }

    override func layout() {
        super.layout()
        let size = contentSize
        guard size != last, size.width > 20, size.height > 20 else { return }
        last = size
        deferred?.cancel()
        if let chat = (documentView as? TerminalText)?.terminal as? ChatTerminal, chat.display === self {
            chat.willResize()
        }
        let work = DispatchWorkItem { [weak self] in
            guard let self, let text = self.documentView as? TerminalText, text.terminal?.display === self else { return }
            let cell = text.cellSize
            text.terminal?.resize((Int((size.width - 20) / cell.width), Int((size.height - 16) / cell.height)), force: false)
        }
        deferred = work
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(90), execute: work)
    }
}

private final class TerminalText: NSTextView {
    private(set) var fontRegular = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    private var fontBold = NSFont.monospacedSystemFont(ofSize: 12, weight: .bold)
    private var measuredCell: NSSize?
    var watchFont: WatchFont? {
        didSet {
            revision = -1
            measuredCell = nil
            fontRegular = .monospacedSystemFont(ofSize: watchFont?.size ?? 12, weight: .regular)
            fontBold = .monospacedSystemFont(ofSize: watchFont?.size ?? 12, weight: .bold)
            let paragraph = NSMutableParagraphStyle()
            paragraph.minimumLineHeight = watchFont?.lineHeight ?? 0
            defaultParagraphStyle = paragraph
        }
    }
    var cellSize: NSSize {
        if let measuredCell { return measuredCell }
        let height = layoutManager?.defaultLineHeight(for: fontRegular) ?? 16
        let cell = NSSize(width: ("M" as NSString).size(withAttributes: [.font: fontRegular]).width,
                          height: max(height, watchFont?.lineHeight ?? 0))
        measuredCell = cell
        return cell
    }
    private static let palette = [
        0x373d47, 0xe66b6b, 0x8bddaf, 0xe9c876, 0x7baeed, 0xc397e6, 0x77d4d1, 0xced2da,
        0x888f9b, 0xff9292, 0x9eefb7, 0xffd580, 0x9acfff, 0xdbb8ff, 0x95f2ed, 0xffffff
    ]
    weak var terminal: (any TerminalDisplay)? {
        didSet {
            guard oldValue !== terminal else { return }
            revision = -1
            typing = false
            clickedForScrolling = false
            if oldValue != nil { string = "" }
        }
    }
    private var revision = -1
    private var typing = false
    private var discardedRows = 0
    private(set) var clickedForScrolling = false

    private func color(_ index: Int) -> NSColor {
        let rgb: Int
        if index < 16 { rgb = Self.palette[index] }
        else if index < 232 {
            let value = index - 16, levels = [0, 95, 135, 175, 215, 255]
            rgb = levels[value / 36] * 65536 + levels[(value / 6) % 6] * 256 + levels[value % 6]
        } else if index < 256 { rgb = (8 + (index - 232) * 10) * 65793 }
        else { rgb = index - 256 }
        return NSColor(srgbRed: CGFloat((rgb >> 16) & 255) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                       blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    func saveViewport() {
        guard revision >= 0, let viewport = enclosingScrollView?.contentView.bounds else { return }
        let following = viewport.maxY + 20 >= bounds.maxY && selectedRange().length == 0
        terminal?.viewport = (viewport.origin, following, discardedRows)
        (terminal as? WatchTerminal)?.viewportCell = cellSize
    }

    func update(_ source: any TerminalDisplay) {
        let owner = source.typingEnabled
        guard revision != source.revision || typing != owner else { return }
        saveViewport()
        let focus = owner && source.focusRequested
        let viewport = source.viewport
        let follow = focus || viewport?.following != false
        var position = viewport?.origin ?? .zero
        discardedRows = source.screen.discardedRows
        let removed = max(0, discardedRows - (viewport?.discardedRows ?? 0))
        // An offscreen pane can be restored at a different density. Keep its reading position in cells.
        if let previous = (source as? WatchTerminal)?.viewportCell {
            let cell = cellSize
            position.x *= cell.width / previous.width
            position.y *= cell.height / previous.height
        }
        if removed > 0 {
            position.y = max(0, position.y - CGFloat(removed) * cellSize.height)
        }
        revision = source.revision
        typing = owner
        let selection = selectedRange()
        let rendered = NSMutableAttributedString()
        let paragraph = watchFont == nil ? nil : defaultParagraphStyle
        source.screen.render(cursor: owner) { text, style in
            let fg = style.foreground.map(color) ?? NSColor(white: 0.86, alpha: 1)
            let bg = style.background.map(color) ?? NSColor(white: 0.07, alpha: 1)
            var attributes: [NSAttributedString.Key: Any] = [
                .font: style.bold ? fontBold : fontRegular,
                .foregroundColor: style.inverse ? bg : fg, .backgroundColor: style.inverse ? fg : bg,
                .ligature: 0
            ]
            if let paragraph { attributes[.paragraphStyle] = paragraph }
            rendered.append(NSAttributedString(string: text, attributes: attributes))
        }
        textStorage?.setAttributedString(rendered)
        if source is ChatTerminal { needsDisplay = true }
        if removed == 0, selection.length > 0, NSMaxRange(selection) <= rendered.length { setSelectedRange(selection) }
        if let container = textContainer { layoutManager?.ensureLayout(for: container) }
        if follow, let viewport = enclosingScrollView?.contentView.bounds {
            position.y = max(0, bounds.height - viewport.height)
        }
        scroll(position)
        if focus {
            source.focusRequested = false
            if window?.isKeyWindow != true || window?.makeFirstResponder(self) != true { source.lostFocus() }
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard let chat = terminal as? ChatTerminal, !chat.recording, !chat.ready,
              chat.display === enclosingScrollView, !visibleRect.isEmpty else { return }
        let painted = revision
        DispatchQueue.main.async { [weak self, weak chat] in
            guard let self, let chat, self.terminal === chat, self.revision == painted,
                  self.enclosingScrollView === chat.display else { return }
            chat.didRender(painted)
        }
    }

    override func mouseDown(with event: NSEvent) {
        clickedForScrolling = true
        super.mouseDown(with: event)
    }

    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        clickedForScrolling = false
        terminal?.lostFocus()
        return true
    }

    private var focused: Bool {
        typing && terminal?.typingEnabled == true
            && terminal?.display === enclosingScrollView && window?.isKeyWindow == true
            && window?.firstResponder === self && !visibleRect.isEmpty
    }

    override func paste(_ sender: Any?) {
        guard focused, let terminal = terminal as? WatchTerminal, terminal.currentRun,
              let string = NSPasteboard.general.string(forType: .string) else { return }
        terminal.paste(string)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if focused, event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command {
            switch event.charactersIgnoringModifiers {
            case "v": paste(nil); return true
            case ".": terminal?.handBack(); return true
            default: break
            }
        }
        return super.performKeyEquivalent(with: event)
    }

    override func keyDown(with event: NSEvent) {
        if !typing && event.keyCode == 53 {
            if let chat = terminal as? ChatTerminal { chat.handBack() }
            window?.makeFirstResponder(nil)
            return
        }
        guard focused, let terminal = terminal as? WatchTerminal,
              !event.modifierFlags.contains(.command) else {
            super.keyDown(with: event)
            return
        }
        let arrow = terminal.screen.applicationCursor ? "\u{1b}O" : "\u{1b}["
        let input: String
        switch event.keyCode {
        case 36, 76: input = "\r"
        case 48: input = event.modifierFlags.contains(.shift) ? "\u{1b}[Z" : "\t"
        case 51: input = "\u{7f}"
        case 53: input = "\u{1b}"
        case 115: input = arrow + "H"
        case 116: input = "\u{1b}[5~"
        case 117: input = "\u{1b}[3~"
        case 119: input = arrow + "F"
        case 121: input = "\u{1b}[6~"
        case 123: input = event.modifierFlags.contains(.option) ? "\u{1b}b" : arrow + "D"
        case 124: input = event.modifierFlags.contains(.option) ? "\u{1b}f" : arrow + "C"
        case 125: input = arrow + "B"
        case 126: input = arrow + "A"
        default:
            if event.modifierFlags.contains(.control),
               let value = event.charactersIgnoringModifiers?.uppercased().utf8.first, (64...95).contains(value) {
                input = String(Unicode.Scalar(value - 64))
            } else { input = event.characters ?? "" }
        }
        terminal.type(input)
    }
}
