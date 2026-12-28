import Darwin
import Foundation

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
