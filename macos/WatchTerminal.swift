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

    fileprivate struct InputHeld: Error {}

    static func holdsInput(_ reply: J, for command: J) -> Bool {
        guard command["kind"] == "attachment_send_input", reply["ok"] == false,
              reply.fields.count == 3, reply["result"] == ["written": 0], reply["error"].present,
              let bytes = Data(base64Encoded: command["data_base64"].text) else { return false }
        return !bytes.isEmpty
    }

    fileprivate func submit(_ commands: [J], complete: @escaping @MainActor @Sendable (Result<J, Error>) -> Void) {
        queue.async {
            do {
                var result = J.null
                for command in commands {
                    let reply = try self.exchange(command)
                    if commands.count == 1, Self.holdsInput(reply, for: command) {
                        DispatchQueue.main.async { complete(.failure(InputHeld())) }
                        return
                    }
                    guard reply["ok"].flag, reply.fields["error"] == J.null, reply.fields.count == 3,
                          reply.fields["result"] != nil else { throw DesktopError.stale }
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

    // The service must see the app itself. A bundled command cannot approve shared reads.
    static func applicationReads(_ request: J, root: String, identity: DesktopIdentity,
                                 cancellation: Progress, deadline: DispatchTime) throws -> Data {
        guard request["path"] == "/desktop/reads" else { throw DesktopError.invalid }
        return try attachedDesktop(request, root: root, identity: identity, cancellation: cancellation, deadline: deadline,
                                   features: ["control_requests_v1", "native_companion_v1", "native_desktop_v1", "read_admin_v1"])
    }

    private static func attachedDesktop(_ request: J, root: String, identity: DesktopIdentity,
                                        cancellation: Progress, deadline: DispatchTime,
                                        features: [J] = desktopFeatures) throws -> Data {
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
        try socket.negotiate(identity, kind: "human_cli", features: features)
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
        if features.contains("read_admin_v1"), hello["protocol_error"]["reason"] == "missing_required_feature" {
            throw DesktopError.unsupported
        }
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
    // A terminal reset can clear the screen before the loss warning has been painted.
    private(set) var hasGap = false

    mutating func resize(_ size: (columns: Int, rows: Int)) {
        screen.resize(columns: size.columns, rows: size.rows)
    }

    mutating func receive(_ page: J, epoch: String) throws {
        guard page.fields["withheld_notice_id"] == nil,
              page["next_epoch"].text == epoch, case .array(let frames) = page["frames"],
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
        hasGap = hasGap || gap
        sequence = next
    }

    struct View: Equatable {
        let run: WatchBinding
        let client, display: UUID
    }

    struct Draw: Equatable {
        let view: View
        let revision = UUID()
    }

    enum Action { case take, typing, paste, handBack }
    enum Decision { case deny, hold, allow }

    struct Update {
        let redraw: Bool
        let recheckHeldInput: Bool
    }

    @MainActor
    struct InputQueue {
        private struct Event {
            let bytes: Data
            let action: Action
            let paste, cursor: Bool
        }
        private var pending: [Event] = []
        private var outgoing: [Event] = []
        private(set) var queued = 0
        private(set) var sending = 0
        private var beforePoll = 0

        mutating func append(_ value: String, action: Action, screen: TerminalScreen) -> Bool {
            let count = value.utf8.count
            guard (1...65536).contains(count), sending + queued + count <= 128 * 1024 else { return false }
            pending.append(Event(bytes: Data(value.utf8), action: action, paste: screen.bracketedPaste,
                                 cursor: screen.applicationCursor))
            queued += count
            return true
        }

        mutating func discardPending() {
            pending = []
            outgoing = []
            queued = 0
            beforePoll = 0
        }

        // Later keystrokes cannot push a scheduled poll behind a growing queue.
        mutating func schedulePoll() { beforePoll = pending.count + outgoing.count }

        func ready(pollDue: Bool) -> Bool {
            sending == 0 && queued > 0 && (!pollDue || beforePoll > 0)
        }

        mutating func next(in presentation: Presentation, decide: @MainActor (Action) -> Decision) -> J? {
            guard sending == 0 else { return nil }
            if outgoing.isEmpty {
                outgoing = pending.reversed()
                pending = []
            }
            guard let event = outgoing.last, decide(event.action) == .allow,
                  event.paste == presentation.output.screen.bracketedPaste,
                  event.cursor == presentation.output.screen.applicationCursor else { return nil }
            outgoing.removeLast()
            sending = event.bytes.count
            queued -= sending
            if beforePoll > 0 { beforePoll -= 1 }
            var command: J = ["kind": "attachment_send_input", "data_base64": .string(event.bytes.base64EncodedString())]
            if let id = presentation.withheldNotice { command["withheld_notice_ack"] = .string(id) }
            return command
        }

        mutating func confirm(_ reply: J) throws {
            guard sending > 0, reply == ["written": .int(Int64(sending))] else { throw DesktopError.uncertain }
            sending = 0
        }
    }

    @MainActor
    struct Presentation {
        private(set) var output = WatchOutput()
        private(set) var pendingDraw: Draw?
        private(set) var view: View
        private(set) var withheldNotice: String?
        private var lastPrivateID: UUID?
        private var revokedID: UUID?
        private var poll: UUID?
        private var clean = false
        private var awaitingRefresh = false
        private(set) var current = false
        private var idleLoss: [Loss]?

        // Only normalized gap-only pages qualify. Compare the remaining fields
        // byte for byte, including capture times and record order.
        private struct Loss: Equatable {
            let captured, message: Data
        }

        init(_ view: View) { self.view = view }

        mutating func bind(_ next: View) {
            if next.run != view.run || next.client != view.client {
                output = WatchOutput()
                revokedID = lastPrivateID
                if next.run != view.run { lastPrivateID = nil }
            }
            view = next
            invalidate()
        }

        mutating func resize(_ size: (columns: Int, rows: Int)) {
            revokedID = lastPrivateID
            invalidate()
            output.resize(size)
        }

        private mutating func invalidate() {
            poll = nil
            pendingDraw = nil
            withheldNotice = nil
            idleLoss = nil
            clean = false
            current = false
            awaitingRefresh = false
        }

        mutating func inputHeld(_ input: inout InputQueue) {
            input = .init()
            awaitingRefresh = true
        }

        func decide(_ action: Action, in source: View, visible: Bool, owner: Bool,
                    focused: Bool, permitted: Bool) -> Decision {
            guard source == view else { return .deny }
            if action == .handBack { return owner ? .allow : .deny }
            guard current, !awaitingRefresh, visible, permitted, view.run.interactive else { return .deny }
            if action == .take { return owner ? .deny : (poll == nil ? .allow : .hold) }
            guard owner, focused else { return .deny }
            return poll == nil ? .allow : .hold
        }

        mutating func beginPoll() throws -> UUID {
            guard poll == nil else { throw DesktopError.stale }
            let id = UUID()
            poll = id
            return id
        }

        func awaiting(_ id: UUID) -> Bool { poll == id }

        mutating func didDraw(_ draw: Draw, visible: Bool, warningPainted: Bool = false) {
            guard visible, draw == pendingDraw, draw.view == view,
                  warningPainted || (withheldNotice == nil && !output.hasGap) else { return }
            pendingDraw = nil
            current = clean || withheldNotice != nil
        }

        private func validate(_ page: J) throws -> [Loss]? {
            let epoch = view.run.epoch
            guard page.fields.count == 4, page["next_epoch"].text == epoch, let next = page["next_sequence"].number,
                  case .bool(let more) = page["has_more"], case .array(let frames) = page["frames"],
                  frames.count <= 512, next >= output.sequence, !more || next > output.sequence
            else { throw DesktopError.invalid }
            let onlyGaps = !frames.isEmpty && frames.allSatisfy { $0["gap"].flag }
            var last = output.sequence
            var afterGap = false
            var losses: [Loss] = []
            for frame in frames {
                guard frame.fields.count == 6, case .bool(let gap) = frame["gap"],
                      let n = frame["sequence"].number, n >= 0,
                      frame["captured_at"].present, frame["data"].isString else { throw DesktopError.invalid }
                if gap {
                    guard frame["encoding"] == "utf8", frame["data"].present else { throw DesktopError.invalid }
                    let origin = frame["epoch"].text
                    if onlyGaps {
                        guard !more, origin == epoch, n == next else { throw DesktopError.invalid }
                        losses.append(Loss(captured: Data(frame["captured_at"].text.utf8),
                                           message: Data(frame["data"].text.utf8)))
                    } else {
                        // Mixed pages retain the original recovery epoch.
                        let recovered = ["transcript-recovery-", "retention-"].contains { prefix in
                            origin.hasPrefix(prefix) && UUID(uuidString: String(origin.dropFirst(prefix.count))) != nil
                        }
                        guard (origin == epoch && n >= last && n <= next)
                                || (origin == "retention-recovery" && n == 0) || (recovered && n == 1)
                        else { throw DesktopError.invalid }
                    }
                    afterGap = true
                } else {
                    guard n > last, afterGap || n - last == 1 else { throw DesktopError.invalid }
                    last = n
                    afterGap = false
                }
            }
            guard !more || !afterGap else { throw DesktopError.invalid }
            return onlyGaps && next == output.sequence ? losses : nil
        }

        mutating func receive(_ page: J, for id: UUID) throws -> Update {
            guard poll == id else { throw DesktopError.stale }
            awaitingRefresh = false
            let paste = output.screen.bracketedPaste
            let cursor = output.screen.applicationCursor
            let loss: [Loss]?
            do {
                if let field = page.fields["withheld_notice_id"] {
                    guard case .string(let token) = field, token.utf8.count == 36,
                          let noticeID = UUID(uuidString: token), token != "00000000-0000-0000-0000-000000000000",
                          noticeID != revokedID, !output.hasGap,
                          page.fields.count == 5, page["next_epoch"].text == view.run.epoch,
                          output.sequence == 0, page["next_sequence"] == 0,
                          page["frames"] == [], page["has_more"] == false else { throw DesktopError.invalid }
                    poll = nil
                    if withheldNotice == token {
                        return Update(redraw: false, recheckHeldInput: current)
                    }
                    if noticeID != lastPrivateID { revokedID = lastPrivateID }
                    invalidate()
                    lastPrivateID = noticeID
                    withheldNotice = token
                    pendingDraw = Draw(view: view)
                    return Update(redraw: true, recheckHeldInput: false)
                }
                // A retired private attachment may still return an empty final page.
                // It cannot switch to publishing contents on this binding.
                if lastPrivateID != nil {
                    guard page["frames"] == [], page["next_sequence"] == 0 else { throw DesktopError.invalid }
                    revokedID = lastPrivateID
                }
                loss = try validate(page)
                if let loss, loss == idleLoss {
                    poll = nil
                    return Update(redraw: false, recheckHeldInput: false)
                }
                try output.receive(page, epoch: view.run.epoch)
            } catch {
                invalidate()
                throw error
            }
            let withdrawn = withheldNotice != nil
            if withdrawn { invalidate() }
            poll = nil
            idleLoss = loss
            let frames = page["frames"].items
            let complete = !page["has_more"].flag && !frames.contains { $0["gap"].flag }
                && (current || output.screen.hasCompleteDisplay)
            let redraw = withdrawn || !frames.isEmpty || (complete && !clean)
            if redraw { pendingDraw = Draw(view: view) }
            clean = complete
            current = current && complete
            let unchanged = paste == output.screen.bracketedPaste && cursor == output.screen.applicationCursor
            return Update(redraw: redraw, recheckHeldInput: current && unchanged)
        }
    }
}

@MainActor
final class WatchTerminal: ObservableObject {
    enum Mode { case opening, watching, occupied, taking, typing, returning, failed }
    @Published private(set) var mode = Mode.opening
    @Published private(set) var notice = ""
    private(set) var revision = 0
    weak var display: NSScrollView? {
        didSet {
            guard oldValue !== display else { return }
            displayID = UUID()
            changingSize = false
            resetPresentation()
        }
    }
    var viewport: (origin: NSPoint, following: Bool, discardedRows: Int)?
    var viewportCell: NSSize?
    var focusRequested = false
    let run: WatchBinding
    private weak var model: DesktopModel?
    private let route: DesktopBinding
    private let keyboardProblem: @MainActor (WatchBinding, DesktopModel) async -> String?
    private var wire: TerminalSocket?
    private var presentation: WatchOutput.Presentation
    private var operation = UUID()
    private var displayID = UUID()
    private var view: WatchOutput.View { .init(run: run, client: operation, display: displayID) }
    private var scroll: TerminalScroll? { display as? TerminalScroll }
    private var size = (columns: 120, rows: 32)
    private var changingSize = false
    private var resizePending = false
    private var controlAvailable = false
    private var nextRenewal = 0.0
    private var busy = false
    private var pollTimer: UUID?
    private var pollDue = false
    private var takeAfterPoll = false
    private var input = WatchOutput.InputQueue()
    private let owner = UUID().uuidString
    var screen: TerminalScreen { presentation.output.screen }
    var hasGap: Bool { presentation.output.hasGap }
    fileprivate var draw: WatchOutput.Draw? { presentation.pendingDraw }
    fileprivate var privateSetup: Bool { presentation.withheldNotice != nil }
    fileprivate var warning: String? {
        if presentation.withheldNotice != nil {
            return "Private setup hides terminal output. What you type is still sent to this session."
        }
        return hasGap ? "Some terminal output is missing. Check the latest output before typing." : nil
    }
    var ownsKeyboard: Bool { model?.terminalOwner == owner }
    var canTake: Bool {
        guard model?.terminalOwner.isEmpty == true else { return false }
        return (mode == .watching || mode == .occupied) && decision(.take) != .deny
    }

    init(_ run: WatchBinding, model: DesktopModel,
         keyboardProblem: @escaping @MainActor (WatchBinding, DesktopModel) async -> String?) {
        self.run = run
        self.model = model
        route = model.preparationRoute
        self.keyboardProblem = keyboardProblem
        presentation = .init(.init(run: run, client: operation, display: displayID))
    }

    private func attach(_ control: Bool) -> J {
        ["kind": "attach", "session_id": .string(run.sessionID), "owner_id": .string("taskdeck-\(owner)"),
         "seconds": 30, "view_only": .bool(!control), "takeover": false, "expected_binding": run.binding]
    }

    private var currentAgent: AgentSession? {
        guard let model, model.preparationRoute == route else { return nil }
        let scope = SessionScope(model)
        let agent = scope.agent(scope.state.row("active_sessions", run.sessionID))
        return scope.watchBinding(for: agent) == run ? agent : nil
    }

    var currentRun: Bool { currentAgent != nil }

    var inputAvailable: Bool {
        guard controlAvailable, let model, !model.busy, model.confirmation == nil,
              let agent = currentAgent else { return false }
        return agent.permitsWatchInput(in: model.state, identity: model.identity)
    }

    private func decision(_ action: WatchOutput.Action) -> WatchOutput.Decision {
        let scroll = self.scroll
        let text = scroll?.documentView as? TerminalText
        let presented = privateSetup ? scroll?.warningVisible == true : text?.visibleRect.isEmpty == false
        let visible = presented && text?.terminal === self && scroll?.watchVisible == true
            && scroll?.window?.isKeyWindow == true
        let ready = wire != nil && !changingSize && !resizePending && mode != .returning
        return presentation.decide(action, in: view, visible: visible,
                                   owner: action != .take && ownsKeyboard,
                                   focused: scroll?.window?.firstResponder === text,
                                   permitted: ready && inputAvailable)
    }

    fileprivate func painted(_ draw: WatchOutput.Draw, on source: TerminalScroll, noticePainted: Bool) {
        guard source === display, source.watchVisible, currentRun, draw == presentation.pendingDraw,
              draw.view == view, !changingSize, !resizePending else { return }
        let wasCurrent = presentation.current
        presentation.didDraw(draw, visible: source.watchVisible, warningPainted: noticePainted)
        if presentation.current != wasCurrent { objectWillChange.send() }
    }

    func start() {
        guard wire == nil, currentRun else { return }
        let client = TerminalSocket()
        wire = client
        newAttachment()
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
                self.controlAvailable = response["control_available"].flag
                self.mode = .watching
                self.requestPoll()
            }
        }
    }

    private func discardPending() {
        guard input.queued > 0 else { return }
        input.discardPending()
        notice = "Queued typing was not sent. Check the latest output before typing again."
    }

    func inputRevoked() {
        takeAfterPoll = false
        discardPending()
        if mode == .taking { hideDisplay() }
    }

    fileprivate func hideDisplay() {
        displayID = UUID()
        resetPresentation()
    }

    private func resetPresentation() {
        takeAfterPoll = false
        discardPending()
        presentation.bind(view)
        invalidateDisplay()
        requestPoll()
    }

    private func newAttachment() {
        takeAfterPoll = false
        operation = UUID()
        pollTimer = nil
        pollDue = false
        resizePending = false
        discardPending()
        presentation.bind(view)
        invalidateDisplay()
    }

    func stop(removingView: Bool = false) {
        wire?.close()
        wire = nil
        controlAvailable = false
        focusRequested = false
        if model?.terminalOwner == owner { model?.terminalOwner = "" }
        let unsent = input.queued > 0
        discardPending()
        if input.sending > 0 {
            notice = "Some typing may have reached the agent. Check the prompt before typing again."
                + (unsent ? " Queued typing was not sent." : "")
        }
        if (unsent || input.sending > 0), (removingView || !currentRun), model?.identity == run.identity {
            model?.showError(notice)
        }
        input = .init()
        busy = false
        takeAfterPoll = false
        pollTimer = nil
        presentation.bind(view)
        mode = .failed
    }

    private func fail(_ text: String) {
        let unsent = input.queued > 0
        stop()
        notice = unsent ? text + " Queued typing was not sent." : text
    }

    private func send(_ commands: [J], success: @escaping @MainActor (J) throws -> Void) {
        guard let client = wire, !busy else { return }
        let attachment = operation
        busy = true
        client.submit(commands) { [weak self] response in
            guard let self, self.wire === client, self.operation == attachment else { return }
            self.busy = false
            guard self.currentRun else { self.stop(); return }
            do {
                try success(response.get())
            } catch is TerminalSocket.InputHeld {
                let unsent = self.input.queued > 0
                self.presentation.inputHeld(&self.input)
                self.notice = "Input paused. Nothing was sent. Check the latest output before typing again."
                    + (unsent ? " Queued typing was discarded." : "")
                self.requestPoll()
                self.model?.refresh()
            } catch {
                if self.input.sending > 0 {
                    let guidance = commands.first?.fields["withheld_notice_ack"] != nil
                        ? " Reconnect with a matching client and service for private typing." : ""
                    self.fail("Disconnected. Some typing may have reached the agent. Check the prompt before typing again." + guidance)
                } else if self.mode == .returning {
                    self.fail("Couldn’t confirm that typing ended. Check the session before trying again.")
                } else if commands.first?["kind"] == "attachment_transcript" {
                    self.fail("Can’t verify terminal output. Check the session and reconnect with a matching client and service.")
                } else {
                    self.fail("Session disconnected. Check its status, then reconnect to watch.")
                }
                return
            }
            self.pump()
        }
    }

    private func requestPoll() {
        pollTimer = nil
        if !pollDue {
            pollDue = true
            input.schedulePoll()
        }
        pump()
    }

    private func schedulePoll(more: Bool) {
        let ticket = UUID()
        pollTimer = ticket
        let delay = more ? 0 : mode == .typing ? 50 : 300
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(delay)) { [weak self] in
            guard let self, self.pollTimer == ticket else { return }
            self.requestPoll()
        }
    }

    private func pump() {
        guard wire != nil, !busy, mode != .opening, mode != .taking, mode != .failed else { return }
        guard currentRun else { stop(); return }
        if mode == .returning {
            send([["kind": "attachment_detach", "return_keyboard": true]]) { _ in
                let message = self.notice
                self.stop()
                self.start()
                self.notice = message
                self.model?.refresh()
            }
            return
        }
        if mode == .typing {
            guard ownsKeyboard else {
                fail("Keyboard control changed. Reconnect to watch this session.")
                return
            }
            if ProcessInfo.processInfo.systemUptime >= nextRenewal {
                nextRenewal = ProcessInfo.processInfo.systemUptime + 10
                send([["kind": "attachment_renew", "seconds": 30]]) { reply in
                    guard reply["mode"] == "owner" else { throw DesktopError.stale }
                }
                return
            }
            if resizePending && !changingSize {
                sendResize()
                return
            }
            if input.ready(pollDue: pollDue) {
                sendNext()
                if busy { return }
            }
        }
        if pollDue && !changingSize && !resizePending { poll() }
    }

    private func poll() {
        pollDue = false
        guard let id = try? presentation.beginPoll() else {
            fail("Can’t verify this terminal. Reconnect to watch.")
            return
        }
        send([["kind": "attachment_transcript", "after_epoch": .string(run.epoch),
               "after_sequence": .int(presentation.output.sequence), "limit_bytes": 65536]]) { page in
            guard self.presentation.awaiting(id) else { return }
            let oldWarning = self.warning
            let wasCurrent = self.presentation.current
            let update = try self.presentation.receive(page, for: id)
            if !update.recheckHeldInput { self.discardPending() }
            if update.redraw { self.invalidateDisplay() }
            if oldWarning != self.warning || wasCurrent != self.presentation.current { self.objectWillChange.send() }
            let silent = "No terminal output is available. Private typing requires matching client and service versions."
            let empty = self.presentation.output.sequence == 0 && self.warning == nil
                && self.currentAgent?.session["capture_state"] == "capturing"
            if empty && self.notice.isEmpty {
                self.notice = silent
            } else if !empty && self.notice == silent {
                self.notice = ""
            }
            self.schedulePoll(more: page["has_more"].flag)
            if self.takeAfterPoll {
                self.takeAfterPoll = false
                if self.canTake { self.take() }
                else { self.notice = "Keyboard control was not requested. Check the latest output." }
            }
        }
    }

    func take() {
        guard canTake, let client = wire, let model else {
            notice = "Keyboard control was not requested. Check the latest output."
            return
        }
        if decision(.take) == .hold {
            takeAfterPoll = true
            return
        }
        guard !busy else { return }
        let source = view
        model.terminalOwner = owner
        mode = .taking
        notice = ""
        Task {
            let problem = await keyboardProblem(run, model)
            guard wire === client else { return }
            guard ownsKeyboard else { fail("Keyboard control changed. Reconnect to watch this session."); return }
            guard problem == nil, mode == .taking, source == view, decision(.take) == .allow else {
                model.terminalOwner = ""
                notice = problem ?? "The session changed. Check again before taking the keyboard."
                mode = .watching
                pump()
                return
            }
            send([["kind": "attachment_detach", "return_keyboard": false]]) { _ in
                guard self.mode == .taking, self.view == source, self.ownsKeyboard,
                      self.decision(.take) == .allow else { throw DesktopError.stale }
                self.requestKeyboard(model)
            }
        }
    }

    private func requestKeyboard(_ model: DesktopModel) {
        newAttachment()
        let source = view
        send([attach(true)]) { reply in
            guard self.mode == .taking, self.view == source, self.ownsKeyboard, self.inputAvailable,
                  self.scroll?.watchVisible == true, self.scroll?.window?.isKeyWindow == true else {
                throw DesktopError.stale
            }
            if reply["mode"] == "owner", reply["takeover"] == false {
                self.nextRenewal = ProcessInfo.processInfo.systemUptime + 10
                self.focusRequested = true
                self.mode = .typing
                self.resize(self.size, force: true)
            } else {
                guard reply["mode"] == "view_only" || reply["mode"] == "watch" else { throw DesktopError.invalid }
                if reply["mode"] == "watch" { self.controlAvailable = reply["control_available"].flag }
                self.mode = .occupied
                self.notice = reply["mode"] == "view_only"
                    ? "Another terminal has the keyboard. Release it there, then try again."
                    : "View only. You can watch this agent’s activity."
                if model.terminalOwner == self.owner { model.terminalOwner = "" }
                self.requestPoll()
            }
        }
    }

    func handBack() {
        guard mode == .typing, decision(.handBack) == .allow else { return }
        guard currentRun else { stop(); return }
        mode = .returning
        focusRequested = false
        pollTimer = nil
        discardPending()
        presentation.bind(view)
        pump()
    }

    fileprivate func willResize() {
        changingSize = true
        resetPresentation()
    }

    func resize(_ dimensions: (columns: Int, rows: Int), force: Bool = false) {
        let value = (columns: max(20, min(360, dimensions.columns)), rows: max(10, min(120, dimensions.rows)))
        let changed = force || size != value
        if !force { changingSize = false }
        size = value
        if changed && mode == .typing && ownsKeyboard && currentRun {
            resizePending = true
            resetPresentation()
        } else {
            pump()
        }
    }

    private func sendResize() {
        let value = size
        let source = view
        resizePending = false
        send([["kind": "attachment_resize", "cols": .int(Int64(value.columns)), "rows": .int(Int64(value.rows))]]) { reply in
            guard reply["cols"].number == Int64(value.columns), reply["rows"].number == Int64(value.rows),
                  reply["authority"] == "authenticated_human_control"
            else { throw DesktopError.invalid }
            guard self.mode == .typing else { return }
            guard self.view == source, self.size == value else {
                self.resizePending = true
                return
            }
            self.presentation.resize(value)
            self.invalidateDisplay()
            self.requestPoll()
        }
    }

    private func invalidateDisplay() {
        revision &+= 1
        display?.needsDisplay = true
    }

    func type(_ input: String) {
        enqueue(input, action: .typing)
    }

    fileprivate func acceptsInput(_ action: WatchOutput.Action) -> Bool {
        guard mode == .typing, decision(action) != .deny else {
            discardPending()
            notice = "Input paused. This typing was not sent. Check the latest output or choose Finish typing."
            return false
        }
        return true
    }

    private func enqueue(_ value: String, action: WatchOutput.Action) {
        guard !value.isEmpty, acceptsInput(action) else { return }
        guard input.append(value, action: action, screen: screen) else {
            if value.utf8.count > 65536 {
                notice = "Paste a smaller section at a time. This paste was not sent."
                return
            }
            discardPending()
            notice = "The input queue filled. Unsent typing was discarded. Check what the agent received."
            return
        }
        pump()
    }

    private func sendNext() {
        guard let command = input.next(in: presentation, decide: decision) else {
            discardPending()
            return
        }
        send([command]) { reply in try self.input.confirm(reply) }
    }

    func paste(_ string: String) {
        guard !string.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) && ![9,10,13].contains($0.value) })
        else { notice = "Paste plain text without control characters."; return }
        if screen.bracketedPaste { enqueue("\u{1b}[200~" + string + "\u{1b}[201~", action: .paste) }
        else if string.contains(where: \.isNewline) { notice = "Paste one line at a time here. Press Return to send it." }
        else { enqueue(string, action: .paste) }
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
    func lostFocus() { inputRevoked() }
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

// The notice is a separate accessible element, outside the selectable transcript.
private final class WatchWarning: NSView {
    private var label = NSAttributedString(string: "")
    private var painted: WatchOutput.Draw?
    private var scheduled: WatchOutput.Draw?
    private(set) var coversBlank = false

    func show(_ message: String, draw: WatchOutput.Draw?, coversBlank: Bool) {
        self.coversBlank = coversBlank
        if label.string != message {
            label = NSAttributedString(string: message, attributes: [
                .font: NSFont.systemFont(ofSize: 13, weight: .semibold), .foregroundColor: NSColor.white
            ])
            setAccessibilityElement(true)
            setAccessibilityRole(.staticText)
            setAccessibilityLabel(message)
            needsDisplay = true
        }
        if let draw, scheduled != draw {
            scheduled = draw
            painted = nil
            needsDisplay = true
        }
        if draw != nil && painted == nil && fullyVisible { needsDisplay = true }
    }

    func height(for width: CGFloat) -> CGFloat {
        let size = NSSize(width: max(1, width - 20), height: CGFloat.greatestFiniteMagnitude)
        return ceil(label.boundingRect(with: size, options: [.usesLineFragmentOrigin, .usesFontLeading]).height) + 12
    }

    var fullyVisible: Bool {
        !isHiddenOrHasHiddenAncestor && bounds.width > 20 && bounds.height >= height(for: bounds.width)
            && visibleRect.contains(bounds)
    }

    func containsPaint(_ token: WatchOutput.Draw) -> Bool {
        painted == token && fullyVisible
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor(calibratedRed: 0.35, green: 0.21, blue: 0.02, alpha: 1).setFill()
        bounds.fill()
        label.draw(with: bounds.insetBy(dx: 10, dy: 6), options: [.usesLineFragmentOrigin, .usesFontLeading])
        guard let token = scheduled, let scroll = superview as? TerminalScroll, scroll.watchVisible,
              fullyVisible, dirtyRect.contains(bounds)
        else { return }
        painted = token
        scroll.didPaint(token)
    }
}

private final class TerminalScroll: NSScrollView {
    private var last = NSSize.zero
    private var deferred: DispatchWorkItem?
    private var warning: WatchWarning?
    private var sizeBeforeWarning: NSSize?
    private var terminalPaint: WatchOutput.Draw?
    private var observingWindow = false
    private var watch: WatchTerminal? { (documentView as? TerminalText)?.terminal as? WatchTerminal }

    var watchVisible: Bool {
        guard let window else { return false }
        return window.isVisible && !window.isMiniaturized && window.occlusionState.contains(.visible)
            && !isHiddenOrHasHiddenAncestor && !visibleRect.isEmpty && watch?.display === self
    }

    var warningVisible: Bool {
        warning?.fullyVisible == true
    }

    private func updateWarning(_ source: WatchTerminal) {
        guard let message = source.warning else {
            if let warning {
                warning.removeFromSuperview()
                self.warning = nil
                tile()
            }
            return
        }
        let label = warning ?? WatchWarning(frame: .zero)
        label.show(message, draw: source.draw, coversBlank: source.privateSetup)
        if warning == nil {
            warning = label
            addSubview(label, positioned: .above, relativeTo: contentView)
            tile()
        }
    }

    override func tile() {
        super.tile()
        sizeBeforeWarning = nil
        guard let warning else { return }
        let area = contentView.frame
        let height = min(area.height, warning.height(for: area.width))
        warning.frame = NSRect(x: area.minX, y: isFlipped ? area.minY : area.maxY - height,
                               width: area.width, height: height)
        // Keep the transcript scrollable below the warning without generating
        // a PTY resize that would invalidate the loss we just presented.
        if !warning.coversBlank {
            sizeBeforeWarning = contentSize
            contentView.frame = NSRect(x: area.minX, y: area.minY + (isFlipped ? height : 0),
                                       width: area.width, height: area.height - height)
        }
    }

    func didPaint(_ token: WatchOutput.Draw, terminal: Bool = false) {
        if terminal { terminalPaint = token }
        DispatchQueue.main.async { [weak self] in
            guard let self, let watch = self.watch, watch.draw == token, self.watchVisible,
                  let text = self.documentView as? TerminalText, text.renderedRevision == watch.revision,
                  watch.privateSetup || (self.terminalPaint == token && !text.visibleRect.isEmpty) else { return }
            let shown = self.warning?.containsPaint(token) == true
            watch.painted(token, on: self, noticePainted: shown)
        }
    }

    func fontChanged() {
        deferred?.cancel()
        last = .zero
        needsLayout = true
    }

    // A window can resign key without changing its first responder.
    @objc private func watchWindowChanged(_ event: Notification) {
        guard let window, event.object as? NSWindow === window, let watch, watch.display === self else { return }
        if !watchVisible {
            watch.hideDisplay()
        } else {
            if event.name == NSWindow.didResignKeyNotification { watch.lostFocus() }
            needsDisplay = true
            documentView?.needsDisplay = true
            warning?.needsDisplay = true
        }
        watch.objectWillChange.send()
    }

    override func viewDidHide() {
        super.viewDidHide()
        if let watch, watch.display === self { watch.hideDisplay() }
    }

    override func viewDidUnhide() {
        super.viewDidUnhide()
        if watch?.display === self { needsDisplay = true }
    }

    // Transcript processing continues for hidden panes. Only build attributed text on display.
    override func viewWillDraw() {
        if !visibleRect.isEmpty, let text = documentView as? TerminalText,
           let terminal = text.terminal, terminal.display === self {
            if let watch = terminal as? WatchTerminal {
                if !observingWindow {
                    for name in [NSWindow.didResignKeyNotification, NSWindow.didBecomeKeyNotification,
                                 NSWindow.didChangeOcclusionStateNotification] {
                        NotificationCenter.default.addObserver(self, selector: #selector(watchWindowChanged(_:)),
                                                               name: name, object: nil)
                    }
                    observingWindow = true
                }
                updateWarning(watch)
            }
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
        let size = sizeBeforeWarning ?? contentSize
        guard size != last, size.width > 20, size.height > 20 else { return }
        last = size
        deferred?.cancel()
        if let chat = (documentView as? TerminalText)?.terminal as? ChatTerminal, chat.display === self {
            chat.willResize()
        }
        if let watch, watch.display === self { watch.willResize() }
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
    var renderedRevision: Int { revision }
    private var watchDraw: WatchOutput.Draw?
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
        watchDraw = (source as? WatchTerminal)?.draw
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
        if watchDraw != nil { needsDisplay = true }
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
        if let watch = terminal as? WatchTerminal, let scroll = enclosingScrollView as? TerminalScroll,
           scroll.watchVisible, !visibleRect.isEmpty, dirtyRect.contains(visibleRect),
           watch.revision == revision, let token = watchDraw, watch.draw == token {
            scroll.didPaint(token, terminal: true)
        }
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
        guard focused, let terminal = terminal as? WatchTerminal, terminal.acceptsInput(.paste),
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
