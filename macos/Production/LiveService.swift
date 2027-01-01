import AppKit
import Darwin
import Foundation

private extension InstanceIdentity {
    // Resolve remains authoritative. A change to the usual selector must
    // interrupt reads of the old folder, never retarget an open workspace.
    func checkUsualFolder() throws {
        let instances = WorkspaceFolders.instances
        let fd = Darwin.open(instances.appendingPathComponent("current").path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        let name: String
        if fd < 0 {
            guard errno == ENOENT else { throw WorkspaceProblem.usualFolderChanged }
            name = "Default"
        } else {
            defer { Darwin.close(fd) }
            var info = stat()
            var bytes = [UInt8](repeating: 0, count: 37)
            guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid(),
                  info.st_mode & 0o077 == 0, info.st_size == 36, Darwin.read(fd, &bytes, 37) == 36,
                  let id = UUID(uuidString: String(decoding: bytes.prefix(36), as: UTF8.self)) else {
                throw WorkspaceProblem.usualFolderChanged
            }
            name = id.uuidString.lowercased()
            var directory = stat()
            guard lstat(instances.appendingPathComponent(name).path, &directory) == 0,
                  directory.st_mode & S_IFMT == S_IFDIR, directory.st_uid == geteuid(),
                  directory.st_mode & 0o077 == 0 else { throw WorkspaceProblem.usualFolderChanged }
        }
        let path = instances.appendingPathComponent(name).resolvingSymlinksInPath().path
        guard data_dir.utf8.elementsEqual(path.utf8) else { throw WorkspaceProblem.usualFolderChanged }
    }
}

final class CommandRunner: MenuCommands {
    private let queue = DispatchQueue(label: "com.agentpane.menu.commands")
    private let desktopQueue = OperationQueue()
    private let executable: URL
    init() throws {
        let url = BundledCLI.url
        let values = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
        guard values.isRegularFile == true, values.isSymbolicLink != true else {
            throw MenuError.message("Argus Prime can’t safely open its bundled service. Reinstall the app.")
        }
        executable = url
        desktopQueue.maxConcurrentOperationCount = 3
    }

    func readLaunchFolders(_ select: (String) throws -> Void) rethrows {
        let arguments = CommandLine.arguments
        for (index, argument) in arguments.enumerated() where argument == "--data-dir" || argument.hasPrefix("--data-dir=") {
            let folder = argument == "--data-dir"
                ? (arguments.dropFirst(index + 1).first ?? "")
                : String(argument.dropFirst("--data-dir=".count))
            try select(folder)
        }
    }

    @MainActor func showDiagnostics(_ identity: InstanceIdentity) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: identity.diagnostics)])
    }

    @MainActor func schedulePoll(failures: Int, poll: @escaping @MainActor @Sendable () -> Void) -> Timer {
        let delay = min(60.0, 5.0 * pow(2.0, Double(failures)))
        return Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { _ in
            DispatchQueue.main.async { poll() }
        }
    }

    func checkUsualFolder(_ identity: InstanceIdentity) throws {
        try identity.checkUsualFolder()
    }

    func resolve(root: String, expectedInstanceKey: String?,
                 completion: @escaping @MainActor @Sendable (Result<InstanceIdentity, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            let data = try self.invoke(root: root, expectedInstanceKey: expectedInstanceKey, arguments: ["resolve"])
            return try JSONDecoder().decode(InstanceIdentity.self, from: data)
        }, completion: completion)
    }

    func run<Value: Sendable>(_ identity: InstanceIdentity, selection: FolderSelection, arguments: [String],
                              decode: @escaping @Sendable (Data) throws -> Value,
                              completion: @escaping @MainActor @Sendable (Result<Value, Error>) -> Void) {
        schedule(duringShutdown: arguments == ["quit"], operation: {
            try decode(self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key,
                                   arguments: arguments, usualFolder: selection == .usual ? identity : nil))
        }, completion: completion)
    }

    func backgroundControl(_ identity: InstanceIdentity) -> BackgroundControl {
        BackgroundControl(root: identity.data_dir, instanceKey: identity.instance_key)
    }

    func backgroundInstallation(_ identity: InstanceIdentity) -> any InstallationObserver {
        BackgroundInstallation(root: identity.data_dir, instanceKey: identity.instance_key) { arguments, cancellation in
            guard arguments == ["installation"] || arguments == ["installation", "--missing-endpoint"] else {
                throw WorkspaceProblem.invalid
            }
            return try self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key,
                                   arguments: arguments, cancellation: cancellation)
        }
    }

    func recheck(_ identity: InstanceIdentity, selection: FolderSelection,
                 completion: @escaping @MainActor @Sendable (Result<ServiceStatus, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            if selection == .usual { try identity.checkUsualFolder() }
            let data = try self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key, arguments: ["status"])
            if selection == .usual { try identity.checkUsualFolder() }
            return try identity.decodeStatus(data)
        }, completion: completion)
    }

    func folders(_ command: FolderCommand, source: InstanceIdentity, selection: FolderSelection,
                 journal: any DesktopJournal, pending: SavedMutation?, checkRequest: Bool,
                 completion: @escaping @MainActor @Sendable (Result<FolderReport, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            let root = command.recoverySource ?? source.data_dir
            if command.recoverySource != nil {
                guard selection == .usual, command.operationID != nil, source.data_dir == command.destination,
                      [.recover, .retry, .cancel].contains(command.action) else { throw DesktopError.changed }
            }
            let key = command.recoverySource == nil ? source.instance_key : desktopDigest(root)
            let journals = try journal.workspaceJournals(key, expected: pending, checkRequest: checkRequest)
            guard command.journals == nil || command.journals == journals else { throw DesktopError.stale }
            let arguments = command.arguments(selection: selection, journals: journals)
            // Recovery can legitimately name the source after the new default was published.
            let newChange = command.changesState && command.operationID == nil
            let data = try self.invoke(root: root, expectedInstanceKey: key, arguments: arguments,
                                       usualFolder: selection == .usual && newChange ? source : nil)
            return try command.decode(data, source: root, key: key, selection: selection, journals: journals)
        }, completion: completion)
    }

    func previewStop(_ identity: InstanceIdentity, selection: FolderSelection,
                     completion: @escaping @MainActor @Sendable (Result<StopPreview, Error>) -> Void) {
        schedule(duringShutdown: true, operation: {
            if selection == .usual { try identity.checkUsualFolder() }
            let preview = Result { try self.stopImpact(identity) }
            // A failed preview normally permits a Stop with unknown impact.
            // A changed selection must take precedence even on that path.
            if selection == .usual { try identity.checkUsualFolder() }
            return try preview.get()
        }, completion: completion)
    }

    private func stopImpact(_ identity: InstanceIdentity) throws -> StopPreview {
        let key = identity.instance_key, root = identity.data_dir
        let data = try invoke(root: root, expectedInstanceKey: key, arguments: ["status"])
        let status = try JSONDecoder().decode(ServiceStatus.self, from: data)
        guard status.instance_key == key, status.data_dir == root else { throw WorkspaceProblem.changed }
        if !status.online { return (status.desired_running ? .unknown : .idle, nil, status) }
        guard let boot = status.incarnation else { throw WorkspaceProblem.changed }
        let snapshot = try invoke(root: root, expectedInstanceKey: key, arguments: ["workspace"])
        let impact = try WorkspaceSnapshot.decode(snapshot, instanceKey: key, incarnation: boot).stopImpact
        // Closing the window releases the desktop snapshot while the service can still own chats.
        let client = desktopClient(root: root, identity: DesktopIdentity(instanceKey: key, incarnation: boot))
        let request = DesktopRequest(path: "/api/state", body: nil)
        let payload = try request.encoded(for: client.identity)
        guard let response = try? invoke(root: root, expectedInstanceKey: key, arguments: ["desktop"], input: payload),
              let state = try? client.decode(response, for: request) else { return (impact, nil, status) }
        return (impact, state.fields["chat"]?.chatActiveCount, status)
    }

    private func schedule<Value: Sendable>(duringShutdown: Bool, operation: @escaping @Sendable () throws -> Value,
                                           completion: @escaping @MainActor @Sendable (Result<Value, Error>) -> Void) {
        queue.async {
            let result = Result { try operation() }
            if duringShutdown {
                // AppKit spins a nested run loop while waiting for the termination
                // reply. A quit invoked on the main queue can block that queue.
                RunLoop.main.perform(inModes: [.common, .modalPanel]) {
                    MainActor.assumeIsolated { completion(result) }
                }
            } else {
                DispatchQueue.main.async { completion(result) }
            }
        }
    }

    func desktopClient(root: String, identity: DesktopIdentity) -> NativeClient {
        NativeClient(identity: identity) { input, timeout in
            try await self.desktop(root: root, identity: identity, input: input, timeout: timeout)
        }
    }

    private func desktop(root: String, identity: DesktopIdentity, input: Data, timeout: TimeInterval) async throws -> Data {
        let cancellation = Progress(totalUnitCount: 1)
        let deadline = DispatchTime.now() + timeout
        return try await withTaskCancellationHandler(operation: {
            try await withCheckedThrowingContinuation { continuation in
                desktopQueue.addOperation {
                    do {
                        guard !cancellation.isCancelled else { throw CancellationError() }
                        let request = try JSONDecoder().decode(J.self, from: input)
                        let data: Data
                        // Cursors and attachment bindings belong to the app's process identity.
                        if request["path"].oneOf("/api/chat/read", "/api/chat/terminal") {
                            data = try TerminalSocket.chatDesktop(request, root: root, identity: identity,
                                                                  cancellation: cancellation, deadline: deadline)
                        } else if request["path"] == "/desktop/reads" {
                            data = try TerminalSocket.applicationReads(request, root: root, identity: identity,
                                                                       cancellation: cancellation, deadline: deadline)
                        } else {
                            data = try self.invoke(root: root, expectedInstanceKey: identity.instanceKey, arguments: ["desktop"],
                                                   input: input, cancellation: cancellation, desktopTimeout: timeout)
                        }
                        continuation.resume(returning: data)
                    } catch let error as DesktopError {
                        continuation.resume(throwing: error)
                    } catch is CancellationError {
                        continuation.resume(throwing: CancellationError())
                    } catch {
                        continuation.resume(throwing: DesktopError.unavailable)
                    }
                }
            }
        }, onCancel: { cancellation.cancel() })
    }

    private func invoke(root: String, expectedInstanceKey: String?, arguments: [String], usualFolder: InstanceIdentity? = nil,
                        input: Data? = nil, cancellation: Progress? = nil, desktopTimeout: TimeInterval = 15) throws -> Data {
        if cancellation?.isCancelled == true { throw CancellationError() }
        let desktop = arguments == ["desktop"]
        let switching = arguments.first == "switch-workspace"
        let guardArguments = expectedInstanceKey.map { ["--expected-instance-key", $0] } ?? []
        let serviceArguments = guardArguments + arguments
        let useDefault = root.isEmpty && arguments == ["resolve"]
        guard useDefault || root.hasPrefix("/"), root.utf8.count <= 4096,
              expectedInstanceKey != nil || arguments == ["resolve"], desktop == (input != nil),
              (input?.count ?? 0) <= 1024 * 1024 - 4096,
              serviceArguments.count <= (switching ? 17 : 12), serviceArguments.allSatisfy({ $0.utf8.count <= 4096 }) else {
            throw MenuError.message("Check the selected data folder and try again.")
        }
        let process = Process()
        let output = Pipe(), errors = Pipe()
        process.executableURL = executable
        process.arguments = (useDefault ? ["service"] : ["service", "--data-dir", root]) + serviceArguments
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        process.environment = ["HOME": home, "USER": NSUserName(), "LOGNAME": NSUserName(),
            "PATH": "/opt/homebrew/bin:/usr/local/bin:\(home)/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": "/private/tmp"]
        process.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        let pipe = input.map { _ in Pipe() }
        if let pipe { process.standardInput = pipe } else { process.standardInput = FileHandle.nullDevice }
        process.standardOutput = output
        process.standardError = errors
        try usualFolder?.checkUsualFolder()
        try process.run()
        var writer = pipe?.fileHandleForWriting
        defer {
            try? writer?.close()
            if process.isRunning {
                process.terminate()
                let until = ProcessInfo.processInfo.systemUptime + 0.3
                while process.isRunning && ProcessInfo.processInfo.systemUptime < until { usleep(10_000) }
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
                process.waitUntilExit()
            }
            try? output.fileHandleForReading.close()
            try? errors.fileHandleForReading.close()
        }
        var handles = [output.fileHandleForReading, errors.fileHandleForReading]
        if let writer {
            // The CLI may refuse negotiation before it reads any input.
            guard fcntl(writer.fileDescriptor, F_SETNOSIGPIPE, 1) == 0 else { throw DesktopError.unavailable }
            handles.append(writer)
        }
        for handle in handles {
            let flags = fcntl(handle.fileDescriptor, F_GETFL)
            guard flags >= 0, fcntl(handle.fileDescriptor, F_SETFL, flags | O_NONBLOCK) >= 0 else {
                throw MenuError.message("Couldn’t read the service response safely. Refresh status before trying again.")
            }
        }
        let timeout: TimeInterval
        switch arguments.first {
        case "start": timeout = 55
        case "quit": timeout = 45
        case "desktop": timeout = desktopTimeout
        case "switch-workspace":
            if !arguments.contains("--confirm") { timeout = 30 }
            else if arguments.contains("review-delete") { timeout = 65 }
            else if arguments.contains("clear-passes") || arguments.contains("cancel") { timeout = 90 }
            else { timeout = 210 } // A single confirmation can drain, restart and clean up.
        default: timeout = 15
        }
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        let workspace = arguments == ["workspace"]
        let serviceLimit = switching ? 1024 * 1024 : 128 * 1024
        let outputLimit = desktop ? NativeClient.responseLimit + 1 : (workspace ? WorkspaceSnapshot.maxBytes + 1 : serviceLimit)
        var written = 0
        var stdout = Data(), stderr = Data()
        func readAvailable(_ handle: FileHandle, _ data: inout Data, limit: Int) throws {
            var buffer = [UInt8](repeating: 0, count: 4096)
            while true {
                let count = Darwin.read(handle.fileDescriptor, &buffer, buffer.count)
                if count == 0 { return }
                if count < 0 {
                    if errno == EINTR { continue }
                    if errno == EAGAIN || errno == EWOULDBLOCK { return }
                    throw MenuError.message("Couldn’t read the response. Refresh status before trying again.")
                }
                data.append(contentsOf: buffer.prefix(count))
                if data.count > limit {
                    if desktop { throw DesktopError.tooLarge }
                    if workspace && handle === output.fileHandleForReading { throw WorkspaceProblem.tooLarge }
                    throw MenuError.message("The command response exceeded the desktop size limit.")
                }
            }
        }
        repeat {
            if cancellation?.isCancelled == true { throw CancellationError() }
            if let input, let handle = writer {
                let count = input.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) -> Int in
                    Darwin.write(handle.fileDescriptor, bytes.baseAddress?.advanced(by: written), input.count - written)
                }
                if count > 0 { written += count }
                if count < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR {
                    throw DesktopError.unavailable
                }
                if written == input.count {
                    try handle.close()
                    writer = nil
                }
            }
            try readAvailable(output.fileHandleForReading, &stdout, limit: outputLimit)
            try readAvailable(errors.fileHandleForReading, &stderr, limit: 16 * 1024)
            if !process.isRunning { break }
            if ProcessInfo.processInfo.systemUptime >= deadline {
                if desktop { throw DesktopError.unavailable }
                if arguments == ["quit"] {
                    throw MenuError.message("Shutdown is unconfirmed. Refresh service status. Argus Prime won’t send another Stop automatically.")
                }
                throw MenuError.message("The service took too long. Refresh status and check whether the change went through before trying again.")
            }
            usleep(10_000)
        } while true
        process.waitUntilExit()
        try readAvailable(output.fileHandleForReading, &stdout, limit: outputLimit)
        try readAvailable(errors.fileHandleForReading, &stderr, limit: 16 * 1024)
        guard process.terminationStatus == 0 else {
            let detail = String(data: stderr, encoding: .utf8) ?? "No diagnostic details were returned."
            if desktop {
                if detail.contains("instance changed") || detail.contains("service changed")
                    || detail.contains("different instance") { throw DesktopError.changed }
                if detail.contains("Protocol negotiation timed out") { throw DesktopError.unavailable }
                if detail.contains("negotiation") || detail.contains("native_desktop_v1")
                    || detail.contains("protocol descriptor") { throw DesktopError.unsupported }
                throw DesktopError.unavailable
            }
            if arguments == ["resolve"], detail.hasPrefix("agentpane: This folder contains an earlier database at ") {
                throw MenuError.message("Argus Prime can’t migrate the earlier database in this folder. Reopen Argus Prime with --data-dir and a new folder to keep your existing data intact.")
            }
            if detail.contains("The selected instance changed.")
                || detail.contains("Desktop response belongs to a different instance") {
                throw WorkspaceProblem.changed
            }
            if detail.contains("Protocol negotiation refused")
                || detail.contains("incompatible protocol descriptor")
                || detail.contains("requires native_companion_v1 negotiation") {
                throw WorkspaceProblem.protocolRefused
            }
            if workspace {
                if detail.contains("Workspace exceeds the 8 MiB limit") { throw WorkspaceProblem.tooLarge }
                if detail.contains("does not support the native workspace") { throw WorkspaceProblem.incompatible }
            }
            if workspace { throw WorkspaceProblem.failed }
            if arguments.first == "install" || arguments.first == "start" {
                let failure = InstallationFailure(detail)
                if arguments.first == "install" || failure.incompatibleVersion != nil { throw failure }
                if let message = ServiceStatus.startRecoveryMessage(detail) {
                    throw MenuError.message(message, loginRecovery: true)
                }
            }
            throw MenuError.message("The service couldn’t finish this request. Refresh status and check the diagnostics folder.")
        }
        guard written == (input?.count ?? 0) else { throw DesktopError.unavailable }
        return stdout
    }
}

extension BackgroundControl {
    nonisolated convenience init(root: String, instanceKey: String) {
        self.init(reader: LiveReader(root: root, instanceKey: instanceKey))
    }

    @MainActor
    private final class LiveReader: BackgroundReading {
        private let root, instanceKey: String
        private lazy var selection = Selection(root: root, key: instanceKey)
        private var stream: Stream?

        nonisolated init(root: String, instanceKey: String) {
            self.root = root
            self.instanceKey = instanceKey
        }

        deinit { stream?.cancel() }

        func read(_ request: Request, deadline: DispatchTime,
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

@MainActor
final class BackgroundInstallation {
    typealias Loader = @Sendable (_ arguments: [String], _ cancellation: Progress) throws -> Data

    struct Facts: Sendable {
        fileprivate let local: Installation

        // The caller pairs these display facts with the same selection and endpoint observation.
        func status(live: BackgroundControl.Status?, bundledSHA256: String?) -> ServiceStatus {
            ServiceStatus(instance_key: local.instance_key, data_dir: local.data_dir,
                          incarnation: live?.incarnation, generation: local.generation,
                          installed: local.installed, login_enabled: local.login_enabled,
                          login_pending: local.login_pending, desired_running: local.desired_running,
                          pending_installation: local.pending_installation,
                          observed: live.map { $0.draining ? .draining : .running } ?? .offline,
                          startup_state: live == nil ? local.startup_state : nil,
                          installed_executable_sha256: local.installed_executable_sha256?.lowercased(),
                          bundledSHA256: bundledSHA256?.lowercased(), has_workspace_data: local.has_workspace_data)
        }
    }

    private struct Request: Sendable {
        let missingEndpoint, force: Bool
        let verifying: @MainActor @Sendable () -> Void
        let completion: @MainActor @Sendable (Result<Facts, Error>) -> Void
        let cancellation = Progress(totalUnitCount: 1)
    }

    private struct Snapshot: Sendable {
        let facts: Facts
        let missingEndpoint: Bool
        let fingerprint: Fingerprint
        let expires: DispatchTime
    }

    private let queue = DispatchQueue(label: "com.agentpane.menu.installation")
    private let selection: Selection
    private var cache: Snapshot?
    private var current: Request?
    private var working = false

    nonisolated init(root: String, instanceKey: String, now: @escaping @Sendable () -> DispatchTime = { .now() },
                     load: @escaping Loader) {
        selection = Selection(root: root, key: instanceKey, now: now, load: load)
    }

    deinit { current?.cancellation.cancel() }

    func read(missingEndpoint: Bool, force: Bool,
              verifying: @escaping @MainActor @Sendable () -> Void,
              completion: @escaping @MainActor @Sendable (Result<Facts, Error>) -> Void) {
        if let current {
            DispatchQueue.main.async {
                guard !current.cancellation.isCancelled else { return }
                let message = "Argus Prime is still checking the installation. Refresh status shortly."
                completion(.failure(WorkspaceProblem.configuration(message)))
            }
            return
        }
        let request = Request(missingEndpoint: missingEndpoint, force: force, verifying: verifying, completion: completion)
        current = request
        if !working { start(request) }
    }

    func cancel() {
        current?.cancellation.cancel()
        current = nil
        cache = nil
    }

    private func start(_ request: Request) {
        working = true
        queue.async { [weak self, selection, cache] in
            let inspection = Result { try selection.inspect(request, cache: cache) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.resume(request) else { return }
                switch inspection {
                case .failure(let error): self.finish(request, .failure(error))
                case .success(let before):
                    if let cache, !request.force, request.missingEndpoint == cache.missingEndpoint,
                       before.fingerprint == cache.fingerprint, selection.now() < cache.expires {
                        // Pending changes and startup observations can stay visible but need a fresh reply.
                        if cache.facts.local.stable {
                            self.finish(request, .success(cache))
                            return
                        }
                    } else {
                        request.verifying()
                    }
                    self.verify(request, before: before)
                }
            }
        }
    }

    private func verify(_ request: Request, before: Inspection) {
        queue.async { [weak self, selection] in
            let result = Result { try selection.verify(request, before: before) }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.resume(request) else { return }
                self.finish(request, result)
            }
        }
    }

    // Keep only the latest replacement while a cancelled worker unwinds.
    private func resume(_ request: Request) -> Bool {
        if current?.cancellation === request.cancellation { return true }
        working = false
        if let current { start(current) }
        return false
    }

    private func finish(_ request: Request, _ result: Result<Snapshot, Error>) {
        working = false
        current = nil
        cache = nil
        // An unavailable startup state reports a failed job lookup.
        if case .success(let snapshot) = result, snapshot.facts.local.startup_state != .unavailable {
            cache = snapshot
        }
        request.completion(result.map(\.facts))
    }

    private struct Inspection: Sendable {
        let data: DataIdentity
        let paths: Paths?
        let fingerprint: Fingerprint?
    }

    private struct Selection: Sendable {
        let root, key: String
        let now: @Sendable () -> DispatchTime
        let load: Loader

        func inspect(_ request: Request, cache: Snapshot?) throws -> Inspection {
            guard !request.cancellation.isCancelled else { throw CancellationError() }
            guard root.utf8.count <= 4096, desktopDigest(root) == key else { throw WorkspaceProblem.changed }
            let data = try DataIdentity(root: root)
            guard request.missingEndpoint || data.root.existing == root else { throw WorkspaceProblem.changed }
            let paths = cache?.facts.local.paths
            // An unreadable hint also requires a fresh inspection. Its result must be fully observable.
            let fingerprint = paths.flatMap { try? Fingerprint(data: data, paths: $0) }
            return Inspection(data: data, paths: paths, fingerprint: fingerprint)
        }

        func verify(_ request: Request, before: Inspection) throws -> Snapshot {
            guard !request.cancellation.isCancelled else { throw CancellationError() }
            let arguments = request.missingEndpoint ? ["installation", "--missing-endpoint"] : ["installation"]
            let response = try load(arguments, request.cancellation)
            guard !request.cancellation.isCancelled else { throw CancellationError() }
            let local = try Installation(response, root: root, key: key, missingEndpoint: request.missingEndpoint)
            let after = try Fingerprint(data: DataIdentity(root: root), paths: local.paths)
            guard before.data == after.data, after.matches(local),
                  before.fingerprint == nil || before.paths != local.paths || before.fingerprint == after
            else { throw WorkspaceProblem.changed }
            return Snapshot(facts: Facts(local: local), missingEndpoint: request.missingEndpoint,
                            fingerprint: after, expires: now() + 60)
        }
    }
}

fileprivate extension BackgroundInstallation {
    struct Installation: Sendable {
        let instance_key, data_dir: String
        let installed, has_workspace_data, login_enabled, desired_running, pending_installation: Bool
        let login_pending: LoginOperation?
        let generation, installed_executable_sha256: String?
        let startup_state: ServiceStatus.StartupState?
        let paths: Paths

        var stable: Bool { startup_state == nil && !pending_installation && login_pending == nil }

        init(_ response: Data, root: String, key: String, missingEndpoint: Bool) throws {
            guard let value = try? JSONDecoder().decode(J.self, from: response) else { throw WorkspaceProblem.invalid }
            guard value["instance_key"].text == key, value["data_dir"].text.utf8.elementsEqual(root.utf8)
            else { throw WorkspaceProblem.changed }
            guard case .bool(let installed) = value["installed"],
                  case .bool(let workspace) = value["has_workspace_data"],
                  case .bool(let login) = value["login_enabled"],
                  case .bool(let desired) = value["desired_running"],
                  case .bool(let pending) = value["pending_installation"] else { throw WorkspaceProblem.invalid }
            let operation = LoginOperation(rawValue: value["login_pending"].text)
            let startup = ServiceStatus.StartupState(rawValue: value["startup_state"].text)
            let inspectJob = missingEndpoint && desired && !pending
            guard value.fields["login_pending"] == .null || operation != nil,
                  inspectJob ? startup != nil : value.fields["startup_state"] == nil,
                  value.fields.count == (inspectJob ? 12 : 11) else { throw WorkspaceProblem.invalid }
            if installed {
                let generation = value["generation"].text
                let hash = value["installed_executable_sha256"].text
                guard generation.utf8.count == 36, UUID(uuidString: generation) != nil,
                      hash.utf8.count == 64, hash.allSatisfy({ $0.isASCII && $0.isHexDigit })
                else { throw WorkspaceProblem.invalid }
                self.generation = generation
                installed_executable_sha256 = hash
            } else {
                guard value.fields["generation"] == .null, value.fields["installed_executable_sha256"] == .null,
                      !login, operation == nil, !desired else { throw WorkspaceProblem.invalid }
                generation = nil
                installed_executable_sha256 = nil
            }
            instance_key = key
            data_dir = root
            self.installed = installed
            has_workspace_data = workspace
            login_enabled = login
            login_pending = operation
            desired_running = desired
            pending_installation = pending
            startup_state = startup
            paths = try Paths(value["paths"], root: root, key: key, generation: generation)
        }
    }

    struct Paths: Equatable, Sendable {
        let parents, directories, files: [String]

        init(_ hints: J, root: String, key: String, generation: String?) throws {
            let directories = hints["directories"].items.map(\.text)
            let files = hints["files"].items.map(\.text)
            let state = DataIdentity.statePath(root)
            guard hints.fields.count == 3,
                  hints["database"].text.utf8.elementsEqual((state + "/agentpane.sqlite3").utf8),
                  directories.count == (generation == nil ? 2 : 3), files.count == (generation == nil ? 3 : 5),
                  directories[1].hasSuffix("/Library/LaunchAgents")
            else { throw WorkspaceProblem.invalid }
            let library = String(directories[1].dropLast("/LaunchAgents".count))
            let support = library + "/Application Support"
            let app = support + "/AgentPane"
            let services = app + "/Services"
            guard directories[0] == services + "/" + key,
                  files[0] == directories[0] + "/current.json", files[1] == directories[0] + "/pending.json",
                  files[2] == directories[1] + "/com.agentpane.service.\(key).plist"
            else { throw WorkspaceProblem.invalid }
            if let generation {
                guard directories[2] == directories[0] + "/" + generation,
                      files[3] == directories[2] + "/agentpane", files[4] == directories[2] + "/start.plist"
                else { throw WorkspaceProblem.invalid }
            }
            parents = [library, support, app, services]
            self.directories = directories
            self.files = files
        }
    }
}

private extension BackgroundInstallation {
    struct Fingerprint: Equatable, Sendable {
        let data: DataIdentity
        let parents: [Stamp?]
        let directories: [Directory]
        let files: [Stamp?]

        init(data: DataIdentity, paths: Paths) throws {
            self.data = data
            parents = try paths.parents.map { try Stamp.read($0, type: S_IFDIR, trackWrites: false) }
            directories = try paths.directories.map { try Directory($0, trackWrites: true) }
            files = try paths.files.map { try Stamp.read($0, type: S_IFREG, trackWrites: true) }
        }

        func matches(_ local: Installation) -> Bool {
            guard local.has_workspace_data == (data.database != nil),
                  local.installed == (files[0] != nil), local.pending_installation == (files[1] != nil)
            else { return false }
            return !local.installed || (local.login_enabled == (files[2] != nil) && files[3] != nil && files[4] != nil)
        }
    }

    // SQLite and its sidecars update both files and directory timestamps during normal operation.
    struct DataIdentity: Equatable, Sendable {
        let root: Directory
        let state, database: Stamp?

        static func statePath(_ root: String) -> String { root == "/" ? "/state" : root + "/state" }

        init(root: String) throws {
            self.root = try Directory(root, trackWrites: false)
            let path = Self.statePath(root)
            state = try Stamp.read(path, type: S_IFDIR, trackWrites: false)
            database = try Stamp.read(path + "/agentpane.sqlite3", type: S_IFREG, trackWrites: false)
        }
    }

    struct Directory: Equatable, Sendable {
        let existing: String
        let stamp: Stamp

        // Like InstancePaths::resolve, canonicalize only the existing ancestor before first setup.
        init(_ path: String, trackWrites: Bool) throws {
            var ancestor = path
            while true {
                if let info = try Stamp.read(ancestor, type: S_IFDIR, trackWrites: trackWrites && ancestor == path) {
                    guard let resolved = realpath(ancestor, nil) else { throw WorkspaceProblem.changed }
                    defer { free(resolved) }
                    guard let canonical = String(validatingCString: resolved), canonical.utf8.elementsEqual(ancestor.utf8)
                    else { throw WorkspaceProblem.changed }
                    existing = ancestor
                    stamp = info
                    return
                }
                guard ancestor != "/", let slash = ancestor.lastIndex(of: "/") else { throw WorkspaceProblem.changed }
                let name = ancestor[ancestor.index(after: slash)...]
                guard !name.isEmpty, name != ".", name != ".." else { throw WorkspaceProblem.changed }
                ancestor = slash == ancestor.startIndex ? "/" : String(ancestor[..<slash])
            }
        }
    }

    struct Stamp: Equatable, Sendable {
        struct Writes: Equatable, Sendable {
            let size: off_t
            let modified, changed: time_t
            let modifiedNanos, changedNanos: Int
        }

        let device: dev_t
        let inode: ino_t
        let owner: uid_t
        let group: gid_t
        let mode: mode_t
        let writes: Writes?

        static func read(_ path: String, type: mode_t, trackWrites: Bool) throws -> Stamp? {
            guard path.hasPrefix("/"), path.utf8.count <= 4096, !path.utf8.contains(0)
            else { throw WorkspaceProblem.invalid }
            var info = stat()
            guard lstat(path, &info) == 0 else {
                if errno == ENOENT { return nil }
                throw WorkspaceProblem.changed
            }
            guard info.st_mode & S_IFMT == type else { throw WorkspaceProblem.changed }
            let writes = trackWrites ? Writes(size: info.st_size,
                modified: info.st_mtimespec.tv_sec, changed: info.st_ctimespec.tv_sec,
                modifiedNanos: info.st_mtimespec.tv_nsec, changedNanos: info.st_ctimespec.tv_nsec) : nil
            return Stamp(device: info.st_dev, inode: info.st_ino, owner: info.st_uid,
                         group: info.st_gid, mode: info.st_mode, writes: writes)
        }
    }
}

extension BackgroundInstallation: InstallationObserver {
    func observe(live: BackgroundControl.Status?, bundledSHA256: String?, force: Bool,
                 verifying: @escaping @MainActor @Sendable () -> Void,
                 completion: @escaping @MainActor @Sendable (Result<ServiceStatus, Error>) -> Void) {
        read(missingEndpoint: live == nil, force: force, verifying: verifying) { result in
            completion(result.map { $0.status(live: live, bundledSHA256: bundledSHA256) })
        }
    }
}
