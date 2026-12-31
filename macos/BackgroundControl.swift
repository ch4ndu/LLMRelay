import Darwin
import Foundation

@MainActor
final class BackgroundControl {
    enum Request {
        case status
        case attention(incarnation: String)
        case workspace(incarnation: String)
    }

    struct Status: Equatable {
        let instanceKey, dataDir, incarnation: String
        let draining: Bool
    }

    struct Attention {
        struct Entry: Decodable {
            let attention_id, category: String
            let episode_key: String?
            let target: J?
        }

        let instance_key, incarnation, revision: String
        let count: Int
        let state: String
        let entries: [Entry]
        var target_observation: String? = nil
        var display_stamp: String? = nil

        fileprivate func validate() throws {
            guard entries.count <= 100, count >= entries.count,
                  Set(entries.map(\.attention_id)).count == entries.count,
                  (state == "complete" && count == entries.count)
                    || (state == "truncated" && count > entries.count)
                    || (state == "unavailable" && count == 0 && revision == "0")
            else { throw Failure.invalid }
            for entry in entries {
                guard !entry.attention_id.isEmpty, entry.attention_id.utf8.count <= 512, !entry.category.isEmpty,
                      entry.target == nil || entry.target?["kind"].present == true else { throw Failure.invalid }
                if let episode = entry.episode_key {
                    guard episode.utf8.count == 67,
                          episode.range(of: #"^v1:[a-f0-9]{64}$"#, options: .regularExpression) != nil
                    else { throw Failure.invalid }
                }
            }
        }
    }

    enum Reply {
        case missing, refused
        case status(Status)
        case attention(Attention)
        case workspace(WorkspaceSnapshot)
        case failure(Failure)
    }

    enum Failure: LocalizedError {
        case unsafeEndpoint, changed, protocolRefused, incompatible, timedOut, disconnected
        case invalid, tooLarge, workspaceTooLarge, failed

        var problem: WorkspaceProblem {
            switch self {
            case .unsafeEndpoint:
                return .configuration("Argus Prime couldn’t verify the private service connection. Check the data folder and refresh status.")
            case .changed: return .changed
            case .protocolRefused: return .protocolRefused
            case .incompatible: return .incompatible
            case .timedOut:
                return .configuration("The service didn’t respond in time. Refresh status and check the diagnostics folder.")
            case .disconnected: return .configuration("The service connection closed. Refresh status to reconnect.")
            case .invalid: return .invalid
            case .tooLarge: return .configuration("The service response was too large. Open Diagnostics for help.")
            case .workspaceTooLarge: return .tooLarge
            case .failed: return .failed
            }
        }

        var errorDescription: String? { problem.errorDescription }
    }

    private let root, instanceKey: String
    private lazy var selection = Selection(root: root, key: instanceKey)
    private var stream: Stream?

    nonisolated init(root: String, instanceKey: String) {
        self.root = root
        self.instanceKey = instanceKey
    }

    deinit { stream?.cancel() }

    func read(_ request: Request, deadline: DispatchTime = .distantFuture,
              completion: @escaping @MainActor @Sendable (Reply) -> Void) {
        let current = stream ?? Stream(selection)
        stream = current
        current.submit(request, until: min(deadline, .now() + 15)) { [weak self] reply in
            guard self?.stream === current else { return }
            completion(reply)
        }
    }

    func cancel() {
        stream?.cancel()
        stream = nil
    }
}

extension BackgroundControl.Attention: Decodable {
    private enum Field: String, CodingKey {
        case instance_key, incarnation, revision, count, state, entries, target_observation, display_stamp
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Field.self)
        instance_key = try fields.decode(String.self, forKey: .instance_key)
        incarnation = try fields.decode(String.self, forKey: .incarnation)
        revision = try fields.decode(String.self, forKey: .revision)
        count = try fields.decode(Int.self, forKey: .count)
        state = try fields.decode(String.self, forKey: .state)
        entries = try fields.decode([Entry].self, forKey: .entries)
        // Older services omit the hint. An explicit null must not signal a disappearance.
        if fields.contains(.target_observation) {
            let digest = try fields.decode(String.self, forKey: .target_observation)
            guard J.string(digest).validWorkspaceKey else { throw BackgroundControl.Failure.invalid }
            target_observation = digest
        }
        // An unusable stamp only costs a full read. It must not hide the alerts beside it.
        if let stamp = try? fields.decode(String.self, forKey: .display_stamp), J.string(stamp).validBoardStamp {
            display_stamp = stamp
        }
    }
}

private extension BackgroundControl {
    enum LinkError: Error { case missing, refused, lost }

    struct FileID: Equatable {
        let device: dev_t
        let inode: ino_t

        init(_ info: stat) {
            device = info.st_dev
            inode = info.st_ino
        }
    }

    struct Endpoint: Equatable {
        let root, directory, socket: FileID
    }

    final class Selection {
        let queue = DispatchQueue(label: "com.agentpane.menu.reads")
        let root, key: String
        var directory: String { "/private/tmp/agentpane-\(key.prefix(20))" }
        var path: String { directory + "/control.sock" }
        var lastVerified: Endpoint?

        init(root: String, key: String) {
            self.root = root
            self.key = key
        }

        // resolve already supplied the canonical spelling. As in config.rs,
        // only the existing ancestor can be passed to realpath before setup.
        private func checkRoot() throws -> stat? {
            guard root.hasPrefix("/"), root.utf8.count <= 4096, !root.utf8.contains(0),
                  desktopDigest(root) == key else { throw Failure.changed }
            var existing = root
            var info = stat()
            while lstat(existing, &info) != 0 {
                guard errno == ENOENT, let slash = existing.lastIndex(of: "/") else { throw Failure.changed }
                let name = existing[existing.index(after: slash)...]
                guard !name.isEmpty, name != ".", name != ".." else { throw Failure.changed }
                existing = slash == existing.startIndex ? "/" : String(existing[..<slash])
            }
            guard info.st_mode & S_IFMT == S_IFDIR, let resolved = realpath(existing, nil) else { throw Failure.changed }
            defer { free(resolved) }
            guard let canonical = String(validatingCString: resolved),
                  canonical.utf8.elementsEqual(existing.utf8) else { throw Failure.changed }
            return existing == root ? info : nil
        }

        func endpoint() throws -> Endpoint {
            let info = try checkRoot()
            let directoryID = try privateFile(directory, type: S_IFDIR)
            let socketID = try privateFile(path, type: S_IFSOCK)
            guard let info else { throw Failure.changed }
            guard info.st_uid == geteuid(), info.st_mode & 0o077 == 0 else { throw Failure.unsafeEndpoint }
            let selected = Endpoint(root: FileID(info), directory: directoryID, socket: socketID)
            // A renamed and recreated data folder can hash to the old key.
            // Reopening the old listener cannot establish the new folder.
            if let lastVerified, lastVerified.root != selected.root, lastVerified.socket == selected.socket {
                throw Failure.changed
            }
            return selected
        }

        private func privateFile(_ path: String, type: mode_t) throws -> FileID {
            var info = stat()
            guard lstat(path, &info) == 0 else {
                if errno == ENOENT { throw LinkError.missing }
                throw Failure.unsafeEndpoint
            }
            guard info.st_mode & S_IFMT == type, info.st_uid == geteuid(),
                  info.st_mode & 0o077 == 0 else { throw Failure.unsafeEndpoint }
            return FileID(info)
        }
    }

    // The selection's serial queue owns I/O, close and lastVerified across
    // stream replacements. The lock protects the cancellation flag and keeps
    // shutdown mutually exclusive with publishing or removing the fd.
    final class Stream: @unchecked Sendable {
        private let selection: Selection
        private let lock = NSLock()
        private var cancelled = false
        private var fd: Int32 = -1
        private var endpoint: Endpoint?
        private var instanceID = ""
        private var runningBoot: String?

        init(_ selection: Selection) { self.selection = selection }

        func submit(_ request: Request, until deadline: DispatchTime,
                    completion: @escaping @MainActor @Sendable (Reply) -> Void) {
            selection.queue.async {
                let reply = self.read(request, until: deadline)
                DispatchQueue.main.async { completion(reply) }
            }
        }

        func cancel() {
            lock.lock()
            cancelled = true
            if fd >= 0 { Darwin.shutdown(fd, SHUT_RDWR) }
            lock.unlock()
            selection.queue.async { self.close() }
        }

        private func close() {
            lock.lock()
            let old = fd
            fd = -1
            lock.unlock()
            if old >= 0 { Darwin.close(old) }
            endpoint = nil
            runningBoot = nil
        }

        private func check(_ deadline: DispatchTime) throws {
            lock.lock()
            let stopped = cancelled
            lock.unlock()
            if stopped { throw Failure.disconnected }
            if .now() >= deadline { throw Failure.timedOut }
        }

        private func read(_ request: Request, until deadline: DispatchTime) -> Reply {
            do {
                try check(deadline)
                var selected = try selection.endpoint()
                if let endpoint, endpoint != selected { close() }
                if fd >= 0 {
                    do { return try perform(request, until: deadline) }
                    catch LinkError.lost {
                        close()
                        try check(deadline)
                        selected = try selection.endpoint()
                    }
                }
                endpoint = selected
                try connect(until: deadline)
                try verifyEndpoint()
                try negotiate(until: deadline)
                return try perform(request, until: deadline)
            } catch {
                close()
                switch error {
                case LinkError.missing: return .missing
                case LinkError.refused: return .refused
                case LinkError.lost: return .failure(.disconnected)
                case let failure as Failure: return .failure(failure)
                case WorkspaceProblem.changed: return .failure(.changed)
                case WorkspaceProblem.tooLarge: return .failure(.workspaceTooLarge)
                default: return .failure(.invalid)
                }
            }
        }

        private func verifyEndpoint() throws {
            do {
                guard try selection.endpoint() == endpoint else { throw Failure.changed }
            } catch LinkError.missing { throw Failure.changed }
        }

        private func perform(_ request: Request, until deadline: DispatchTime) throws -> Reply {
            let expected: String
            switch request {
            case .status: return .status(try readStatus(until: deadline))
            case .attention(let boot), .workspace(let boot): expected = boot
            }
            if runningBoot != expected {
                let status = try readStatus(until: deadline)
                // A reconnect satisfies a pending read only on the same live boot.
                guard runningBoot == expected else { return .status(status) }
            }
            let reply: Reply
            let revision: String
            if case .attention = request {
                let data = try result(.attention, until: deadline)
                let snapshot = try JSONDecoder().decode(Attention.self, from: data)
                guard snapshot.instance_key == selection.key, snapshot.incarnation == expected else { throw Failure.changed }
                try snapshot.validate()
                revision = snapshot.revision
                reply = .attention(snapshot)
            } else {
                let data = try result(.workspace, until: deadline)
                let snapshot = try WorkspaceSnapshot.decode(data, instanceKey: selection.key, incarnation: expected)
                revision = snapshot.revision
                reply = .workspace(snapshot)
            }
            guard let number = UInt64(revision), String(number) == revision else { throw Failure.invalid }
            try verifyEndpoint()
            try check(deadline)
            return reply
        }

        private enum Operation: String {
            case hello, status, attention = "attention_snapshot", workspace = "desktop_workspace"

            static let maxRequest = 1024 * 1024
            static let maxResponse = 16 * 1024 * 1024
            static let envelopeAllowance = 4096

            var resultLimit: Int {
                switch self {
                case .hello: return Self.maxRequest
                case .status: return Self.maxResponse
                case .attention: return 128 * 1024
                case .workspace: return WorkspaceSnapshot.maxBytes
                }
            }

            var frameLimit: Int {
                switch self {
                case .hello, .status: return resultLimit
                case .attention, .workspace: return min(Self.maxResponse, resultLimit + Self.envelopeAllowance)
                }
            }

            var tooLarge: Failure { self == .workspace ? .workspaceTooLarge : .tooLarge }
        }

        private static let features: [J] = ["control_requests_v1", "single_agent_presets_v1", "native_companion_v1"]
        private static let generation: J = 6

        private func negotiate(until deadline: DispatchTime) throws {
            let frame = try exchange(.hello, until: deadline)
            let hello = try JSONDecoder().decode(J.self, from: frame)
            let info = hello["descriptor"]
            let features = info["supported_features"].items
            guard hello["ok"].flag, hello["error"].isNull, hello["protocol_error"].isNull,
                  info["generation"] == Self.generation, info.has("instance_id", "server_version"),
                  features.allSatisfy(\.isString), Self.features.allSatisfy(features.contains),
                  hello.fields.keys.allSatisfy({ ["ok", "descriptor", "error", "protocol_error"].contains($0) })
            else { throw Failure.protocolRefused }
            instanceID = info["instance_id"].text
        }

        private struct Service: Decodable {
            struct Instance: Decodable {
                let instance_id, data_dir, boot_id, control_socket: String
            }
            struct Coordinator: Decodable { let draining: Bool }
            let instance: Instance
            let coordinator: Coordinator
        }

        private func readStatus(until deadline: DispatchTime) throws -> Status {
            let data = try result(.status, until: deadline)
            let service = try JSONDecoder().decode(Service.self, from: data)
            let instance = service.instance
            guard instance.instance_id == instanceID, instance.control_socket == selection.path,
                  instance.data_dir.utf8.elementsEqual(selection.root.utf8),
                  instance.boot_id.utf8.count == 36, UUID(uuidString: instance.boot_id) != nil else { throw Failure.changed }
            try verifyEndpoint()
            try check(deadline)
            let status = Status(instanceKey: selection.key, dataDir: selection.root,
                                incarnation: instance.boot_id, draining: service.coordinator.draining)
            selection.lastVerified = endpoint
            if status.draining || (runningBoot != nil && runningBoot != status.incarnation) {
                close()
            } else {
                runningBoot = status.incarnation
            }
            return status
        }

        // ControlResponse has one object (result), a Boolean and a nullable
        // error string. Decode the original object bytes, including escapes.
        private func result(_ operation: Operation, until deadline: DispatchTime) throws -> Data {
            let frame = try exchange(operation, until: deadline)
            let open = UInt8(ascii: "{"), close = UInt8(ascii: "}")
            guard frame.first == open, frame.last == close else { throw Failure.invalid }
            let body = frame.dropFirst().dropLast()
            if let start = body.firstIndex(of: open), let end = body.lastIndex(of: close), start < end {
                let payload = frame[start...end]
                guard payload.count <= operation.resultLimit else { throw operation.tooLarge }
                guard frame.count - payload.count <= Operation.envelopeAllowance else { throw Failure.invalid }
                var header = frame[..<start]
                header.append(contentsOf: [open, close])
                header.append(frame[(end + 1)...])
                let envelope = try JSONDecoder().decode(J.self, from: header)
                guard envelope == ["ok": true, "result": .object([:]), "error": .null] else { throw Failure.invalid }
                return payload
            }
            let failure = try JSONDecoder().decode(J.self, from: frame)
            guard case .string(let error) = failure["error"],
                  !error.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  failure == ["ok": false, "result": .null, "error": .string(error)] else { throw Failure.invalid }
            switch error {
            case "malformed control request" where operation == .workspace: throw Failure.incompatible
            case "This request requires native_companion_v1 negotiation": throw Failure.protocolRefused
            case "This workspace is too large to load. Open Diagnostics and check the service data size." where operation == .workspace:
                throw Failure.workspaceTooLarge
            case "control response exceeds the 16 MiB message limit": throw Failure.tooLarge
            default: throw Failure.failed
            }
        }

        private func connect(until deadline: DispatchTime) throws {
            try check(deadline)
            let socket = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            guard socket >= 0 else { throw Failure.failed }
            lock.lock()
            fd = socket
            lock.unlock()
            var enabled: Int32 = 1
            guard fcntl(fd, F_SETFD, FD_CLOEXEC) == 0, fcntl(fd, F_SETFL, O_NONBLOCK) == 0,
                  setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size)) == 0
            else { throw Failure.failed }
            var address = sockaddr_un()
            address.sun_family = sa_family_t(AF_UNIX)
            address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
            let path = selection.path.utf8CString
            guard path.count <= MemoryLayout.size(ofValue: address.sun_path) else { throw Failure.invalid }
            withUnsafeMutableBytes(of: &address.sun_path) { target in
                path.withUnsafeBytes { target.copyBytes(from: $0) }
            }
            try check(deadline)
            let result = withUnsafePointer(to: &address) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            var code = result == 0 ? 0 : errno
            if code == EINPROGRESS || code == EINTR {
                try wait(POLLOUT, until: min(deadline, .now() + 2))
                var size = socklen_t(MemoryLayout<Int32>.size)
                guard getsockopt(fd, SOL_SOCKET, SO_ERROR, &code, &size) == 0 else { throw Failure.failed }
            }
            switch code {
            case 0: break
            case ENOENT: throw LinkError.missing
            case ECONNREFUSED:
                try verifyEndpoint()
                throw LinkError.refused
            case EACCES, EPERM: throw Failure.unsafeEndpoint
            case ETIMEDOUT: throw Failure.timedOut
            default: throw Failure.failed
            }
            var user: uid_t = 0, group: gid_t = 0
            guard getpeereid(fd, &user, &group) == 0, user == geteuid() else { throw Failure.unsafeEndpoint }
        }

        private func wait(_ events: Int32, until deadline: DispatchTime) throws {
            var item = pollfd(fd: fd, events: Int16(events), revents: 0)
            while true {
                try check(deadline)
                let now = DispatchTime.now().uptimeNanoseconds
                guard deadline.uptimeNanoseconds > now else { throw Failure.timedOut }
                let milliseconds = (deadline.uptimeNanoseconds - now + 999_999) / 1_000_000
                let ready = Darwin.poll(&item, 1, Int32(milliseconds))
                if ready < 0 && errno == EINTR { continue }
                guard ready >= 0 else { throw Failure.failed }
                guard ready > 0 else { throw Failure.timedOut }
                try check(deadline)
                return
            }
        }

        private func checkIdle(until deadline: DispatchTime, beforeWrite: Bool) throws {
            var byte: UInt8 = 0
            while true {
                try check(deadline)
                let size = Darwin.recv(fd, &byte, 1, MSG_PEEK)
                if size < 0 && errno == EINTR { continue }
                if size < 0 && errno == EAGAIN { return }
                if size > 0 { throw Failure.invalid }
                if size == 0 || errno == ECONNRESET || errno == ENOTCONN {
                    if beforeWrite { throw LinkError.lost }
                    return
                }
                throw Failure.failed
            }
        }

        private func exchange(_ operation: Operation, until deadline: DispatchTime) throws -> Data {
            var request: J = ["kind": .string(operation.rawValue)]
            if operation == .hello {
                request["generation"] = Self.generation
                request["client_kind"] = "human_cli"
                request["required_features"] = .array(Self.features)
            }
            var data = try JSONEncoder().encode(request)
            guard data.count <= (operation == .hello ? 512 : Operation.maxRequest) else { throw Failure.tooLarge }
            data.append(10)
            try checkIdle(until: deadline, beforeWrite: true)
            let writeDeadline = min(deadline, .now() + 2)
            try data.withUnsafeBytes { bytes in
                guard let base = bytes.baseAddress else { throw Failure.invalid }
                var offset = 0
                while offset < bytes.count {
                    try wait(POLLOUT, until: writeDeadline)
                    let sent = Darwin.send(fd, base.advanced(by: offset), bytes.count - offset, 0)
                    if sent < 0 && (errno == EINTR || errno == EAGAIN) { continue }
                    if sent < 0 && (errno == EPIPE || errno == ECONNRESET || errno == ENOTCONN) { throw LinkError.lost }
                    guard sent > 0 else { throw Failure.failed }
                    offset += sent
                }
            }
            let responseDeadline = operation == .hello ? min(deadline, .now() + 8) : deadline
            return try receive(operation, until: responseDeadline)
        }

        private func receive(_ operation: Operation, until deadline: DispatchTime) throws -> Data {
            let limit = operation.frameLimit
            var frame = Data()
            var buffer = [UInt8](repeating: 0, count: 16384)
            while frame.count <= limit {
                try wait(POLLIN, until: deadline)
                let count = Darwin.recv(fd, &buffer, min(buffer.count, limit + 1 - frame.count), 0)
                if count < 0 && (errno == EINTR || errno == EAGAIN) { continue }
                if count == 0 || (count < 0 && (errno == ECONNRESET || errno == ENOTCONN)) {
                    guard frame.isEmpty else { throw Failure.invalid }
                    throw LinkError.lost
                }
                guard count > 0 else { throw Failure.failed }
                let bytes = buffer.prefix(count)
                if let newline = bytes.firstIndex(of: 10) {
                    guard newline == count - 1 else { throw Failure.invalid }
                    frame.append(contentsOf: bytes.dropLast())
                    try checkIdle(until: deadline, beforeWrite: false)
                    guard !frame.contains(0), String(data: frame, encoding: .utf8) != nil else { throw Failure.invalid }
                    return frame
                }
                frame.append(contentsOf: bytes)
            }
            throw operation.tooLarge
        }
    }
}
