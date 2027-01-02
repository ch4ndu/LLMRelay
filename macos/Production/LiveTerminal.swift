import Darwin
import Foundation

// Watch keeps a connection for one run. Chat uses one connection
// per request from this process. Never retry an uncertain keypress.
final class TerminalSocket: WatchConnection, @unchecked Sendable {
    private let queue = DispatchQueue(label: "app.taskdeck.terminal", qos: .userInitiated)
    private var fd: Int32 = -1
    private let lock = NSLock()
    private var closed = false
    private let cancellation: Progress?
    private let deadline: DispatchTime

    init(cancellation: Progress? = nil, deadline: DispatchTime = .distantFuture) {
        self.cancellation = cancellation
        self.deadline = deadline
    }

    deinit { if fd >= 0 { Darwin.close(fd) } }

    func close() {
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

    func submit(_ commands: [J], complete: @escaping @MainActor @Sendable (Result<J, Error>) -> Void) {
        queue.async {
            do {
                var result = J.null
                for command in commands {
                    let reply = try self.exchange(command)
                    if commands.count == 1, InputHeld.holdsInput(reply, for: command) {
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

    func connect(_ identity: DesktopIdentity, complete: @escaping @MainActor @Sendable (Bool) -> Void) {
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
        "schedule_execution_authorization_v1", "schedule_occurrence_stop_intent_v1", "project_knowledge_v1",
        "native_chat_v1"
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
