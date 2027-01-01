import CryptoKit
import Darwin
import Foundation

struct LiveJournal: DesktopJournal {
    private static let queue = DispatchQueue(label: "com.agentpane.desktop.recovery")
    private let root: URL
    private let home: URL

    init(home: URL) {
        self.home = home
        root = home.appendingPathComponent("Library/Application Support")
    }

    func evidenceLinks(for result: EvidenceResult, replacing previous: EvidenceLinks? = nil,
                       with next: EvidenceLinks? = nil) async throws -> EvidenceLinks {
        try await access(result.identity.instanceKey) { directory in
            let name = "evidence-\(result.id).json"
            let current: EvidenceLinks
            if let bytes = try self.readFile(directory, name: name) {
                current = try JSONDecoder().decode(EvidenceLinks.self, from: bytes)
                guard current.valid(for: result) else { throw DesktopError.storage }
            } else {
                current = EvidenceLinks(result: result.id)
            }
            guard let next else { return current }
            guard previous == current, next.valid(for: result) else { throw DesktopError.stale }
            try self.writeFile(next, directory: directory, name: name)
            return next
        }
    }

    func load(_ key: String, checkForms: Bool = false, finishTransitions: Bool = true) async throws -> SavedMutation? {
        try await access(key) { directory in
            let files = try self.journalFiles(in: directory)
            guard files.retainedGeneration == nil else { throw DesktopError.olderJournal }
            let record = try files.pending.map { try SavedMutation.decodeJournal($0, key: key) }
            if checkForms, let forms = files.forms { _ = try self.decodeForms(forms, in: directory) }
            if finishTransitions, let record, record.formPhase != nil {
                // A prior rename may have succeeded just before a failed sync.
                try self.sync(directory)
                try self.finishFormTransition(record, in: directory)
                return nil
            }
            return record
        }
    }

    func save(_ record: SavedMutation, form: DesktopForm? = nil, accessVersion reviewedTaskVersion: Int64? = nil) async throws {
        if let inspection = record.permissionInspection {
            guard form == nil, record.formID == nil, inspection.revision == record.revision else { throw DesktopError.storage }
        }
        try await access(record.identity.instanceKey) { directory in
            guard try self.current(directory, key: record.identity.instanceKey) == nil else { throw DesktopError.pending }
            guard record.formID == form?.id, record.formPhase == nil else { throw DesktopError.storage }
            let forms = try self.forms(in: directory)
            if record.planThread != nil, let command = record.request?.ideaCommand, command["idea_id"].present {
                guard !forms.records.contains(where: { $0.containsIdea(command["idea_id"].text) }) else {
                    throw DesktopError.stale
                }
            }
            // Inspection-only commands omit their payload. Check their reviewed version under the same lock as the forms.
            let queuesSaved = record.request?.kind == "make_ready" || record.request?.startAction == .start
            if let version = queuesSaved ? record.request?.body?["expected_version"].number : reviewedTaskVersion {
                guard !forms.records.contains(where: {
                    $0.hasTaskEdits(project: record.projectID, task: record.taskID, version: version)
                }) else { throw DesktopError.stale }
            }
            if var marked = form {
                guard marked.intent == nil, marked.scope.identity == record.identity,
                      marked.scope.projectID == record.projectID,
                      let request = record.request, marked.matches(request),
                      forms.records.contains(marked) else { throw DesktopError.stale }
                // Only the final replacement publishes a sendable request. A
                // preparing record proves the sender never left this lock.
                var preparing = record
                preparing.formPhase = .preparing
                try self.write(preparing, directory: directory)
                marked.intent = record.id
                try self.replaceForm(in: directory, previous: form, next: marked)
            }
            try self.write(record, directory: directory)
        }
    }

    private func write(_ record: SavedMutation, directory: URL) throws {
        try writeFile(record, directory: directory, name: "pending.json")
        guard try current(directory, key: record.identity.instanceKey) == record else { throw DesktopError.storage }
    }

    private func writeFile<Value: Encodable>(_ record: Value, directory: URL, name: String) throws {
        let bytes = try Self.encodedRecord(record)
        let destination = directory.appendingPathComponent(name)
        let staging = directory.appendingPathComponent(UUID().uuidString)
        let fd = Darwin.open(staging.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd); Darwin.unlink(staging.path) }
        try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: bytes)
        guard fsync(fd) == 0, Darwin.rename(staging.path, destination.path) == 0,
              try readFile(directory, name: name) == bytes else { throw DesktopError.storage }
        try sync(directory)
    }

    private func finishFormTransition(_ record: SavedMutation, in directory: URL) throws {
        guard let phase = record.formPhase, let id = record.formID, let request = record.request,
              request.recovery == .resend else { throw DesktopError.storage }
        let linked = try forms(in: directory).records.first { $0.id == id }
        if var form = linked, form.intent == record.id {
            guard form.scope.identity == record.identity, form.scope.projectID == record.projectID,
                  form.matches(request) else { throw DesktopError.storage }
            form.intent = nil
            try replaceForm(in: directory, previous: linked, next: phase == .confirmed ? form.uncheckedIdeas : form)
        } else {
            // The form write may already have finished before an interruption.
            let remainder = linked?.scope.kind == .idea && linked?.intent == nil && linked?.fields.selectedIdeas.isEmpty == true &&
                linked?.scope.identity == record.identity && request.ideaCommand?["kind"] == "save_ideas"
            guard (phase == .confirmed ? linked == nil || remainder : linked?.intent == nil) else { throw DesktopError.storage }
        }
        try unlinkPending(in: directory)
    }

    private func unlinkPending(in directory: URL) throws {
        guard Darwin.unlink(directory.appendingPathComponent("pending.json").path) == 0 else { throw DesktopError.storage }
        try sync(directory)
    }

    func remove(_ record: SavedMutation, resolution: JournalResolution = .unknown) async throws {
        try await access(record.identity.instanceKey) { directory in
            let key = record.identity.instanceKey
            guard try self.current(directory, key: key) == record else { throw DesktopError.storage }
            let forms = try self.forms(in: directory)
            if let id = record.formID, resolution != .unknown {
                let linked = forms.records.first { $0.id == id }
                guard linked?.intent == record.id, linked?.scope.identity == record.identity,
                      let request = record.request, linked?.matches(request) == true else { throw DesktopError.storage }
                var resolved = record
                resolved.formPhase = resolution == .confirmed ? .confirmed : .refused
                try self.write(resolved, directory: directory)
                try self.finishFormTransition(resolved, in: directory)
            } else {
                // Explicit removal of an unknown request never unlocks its draft.
                try self.unlinkPending(in: directory)
            }
        }
    }

    private func sync(_ directory: URL) throws {
        let fd = Darwin.open(directory.path, O_DIRECTORY | O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        guard fsync(fd) == 0 else { throw DesktopError.storage }
    }

    private func readFile(_ directory: URL, name: String) throws -> Data? {
        let url = directory.appendingPathComponent(name)
        let fd = Darwin.open(url.path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC)
        if fd < 0 && errno == ENOENT { return nil }
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == getuid(), info.st_nlink == 1,
              info.st_mode & S_IFMT == S_IFREG, info.st_mode & 0o077 == 0,
              info.st_size > 0, info.st_size <= Self.byteLimit,
              let bytes = try FileHandle(fileDescriptor: fd, closeOnDealloc: false).read(upToCount: Self.byteLimit + 1),
              bytes.count == info.st_size else { throw DesktopError.storage }
        return bytes
    }

    private func journalFiles(in directory: URL) throws -> (pending: Data?, forms: Data?, retainedGeneration: Int?) {
        let pending = try readFile(directory, name: "pending.json")
        let forms = try readFile(directory, name: "forms.json")
        let decoder = JSONDecoder()
        let request = try pending.map { try decoder.decode(JournalHeader.self, from: $0) }
        let drafts = try forms.map { try decoder.decode(JournalHeader.self, from: $0) }
        guard request?.kind != .forms, drafts?.kind != .pending else { throw DesktopError.storage }
        if let request, let drafts, request.generation != drafts.generation {
            throw DesktopError.storage
        }
        let generation = request?.generation ?? drafts?.generation
        return (pending, forms, generation == JournalHeader.current ? nil : generation)
    }

    private func current(_ directory: URL, key: String) throws -> SavedMutation? {
        guard let bytes = try readFile(directory, name: "pending.json") else { return nil }
        return try SavedMutation.decodeJournal(bytes, key: key)
    }

    func updateProgress(_ key: String, with entries: [RunProgress]) async throws -> [RunProgress] {
        try await access(key) { directory in
            let name = "run-progress.json"
            let saved = try self.readFile(directory, name: name).map {
                try JSONDecoder().decode([RunProgress].self, from: $0)
            } ?? []
            let updated = RunProgress.merge(entries, into: saved)
            if saved != updated { try self.writeFile(updated, directory: directory, name: name) }
            return updated
        }
    }

    private func forms(in directory: URL) throws -> DesktopForms {
        if let pending = try readFile(directory, name: "pending.json") {
            try JSONDecoder().decode(JournalHeader.self, from: pending).requireCurrent(.pending)
        }
        guard let bytes = try readFile(directory, name: "forms.json") else { return DesktopForms() }
        return try decodeForms(bytes, in: directory)
    }

    private func decodeForms(_ bytes: Data, in directory: URL) throws -> DesktopForms {
        let file = try JSONDecoder().decode(DesktopForms.self, from: bytes)
        try file.validate(for: directory.lastPathComponent)
        return file
    }

    func loadForms(_ key: String) async throws -> [DesktopForm] {
        try await access(key) { try self.forms(in: $0).records }
    }

    func verifyForm(_ form: DesktopForm) throws {
        try Self.queue.sync {
            try locked(form.scope.identity.instanceKey) { directory in
                guard try forms(in: directory).records.contains(form) else { throw DesktopError.stale }
            }
        }
    }

    private func replaceForm(in directory: URL, previous: DesktopForm?, next: DesktopForm?,
                             writing: DesktopForm? = nil) throws {
        guard let form = next ?? previous ?? writing, form.scope.identity.instanceKey == directory.lastPathComponent,
              previous == nil || (previous?.id == form.id && previous?.scope == form.scope) else { throw DesktopError.storage }
        var file = try forms(in: directory)
        try file.replace(id: form.id, previous: previous, next: next, writing: writing)
        try writeFile(file, directory: directory, name: "forms.json")
    }

    func moveTaskDraft(_ previous: DesktopForm, to next: DesktopForm) throws {
        try DesktopForms.checkTaskMove(previous, to: next)
        try moveForm(previous, to: next)
    }

    func resumeReview(_ previous: DesktopForm, in scope: DesktopForm.Scope) throws -> DesktopForm {
        let next = try DesktopForms.resumedReview(previous, in: scope)
        try moveForm(previous, to: next)
        return next
    }

    private func moveForm(_ previous: DesktopForm, to next: DesktopForm) throws {
        try Self.queue.sync {
            try locked(previous.scope.identity.instanceKey) { directory in
                var file = try forms(in: directory)
                try file.move(previous, to: next)
                try writeFile(file, directory: directory, name: "forms.json")
            }
        }
    }

    func saveForm(_ form: DesktopForm, previous: DesktopForm?,
                  completion: @escaping @MainActor @Sendable (Bool) -> Void) {
        Self.queue.async {
            let result = Result {
                try self.locked(form.scope.identity.instanceKey) {
                    try self.replaceForm(in: $0, previous: previous, next: form)
                }
            }
            DispatchQueue.main.async { completion((try? result.get()) != nil) }
        }
    }

    // Navigation and AppKit termination must wait for already queued writes.
    func flushForm(_ form: DesktopForm, previous: DesktopForm?, writing: DesktopForm?, discard: Bool = false) throws {
        try Self.queue.sync {
            try locked(form.scope.identity.instanceKey) { directory in
                if discard {
                    guard try current(directory, key: form.scope.identity.instanceKey)?.formID != form.id else { throw DesktopError.pending }
                    if previous == nil && writing == nil { return }
                }
                try replaceForm(in: directory, previous: previous, next: discard ? nil : form, writing: writing)
            }
        }
    }

    // Preview cannot create a journal or lock. The service rechecks both byte digests under its lock.
    func workspaceJournals(_ key: String, expected: SavedMutation?, checkRequest: Bool) throws -> WorkspaceJournals {
        try Self.queue.sync {
            let directory = try menuDirectory(for: key, create: false)
            let (pending, forms, retainedGeneration) = try journalFiles(in: directory)
            if retainedGeneration == nil {
                let saved = try pending.map { try SavedMutation.decodeJournal($0, key: key) }
                if checkRequest && (saved != expected || saved?.formPhase != nil) { throw DesktopError.pending }
                if let forms { _ = try decodeForms(forms, in: directory) }
            } else if checkRequest {
                throw DesktopError.olderJournal
            }
            func digest(_ bytes: Data?) -> String {
                guard let bytes else { return "absent" }
                return SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
            }
            return WorkspaceJournals(pending: digest(pending), forms: digest(forms),
                                     retainedGeneration: retainedGeneration)
        }
    }

    private func access<T: Sendable>(_ key: String, _ work: @escaping @Sendable (URL) throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            Self.queue.async {
                do {
                    continuation.resume(returning: try self.locked(key, work))
                } catch let error as DesktopError {
                    continuation.resume(throwing: error)
                } catch {
                    continuation.resume(throwing: DesktopError.storage)
                }
            }
        }
    }

    func ledgerDirectory(for key: String) throws -> URL {
        var directory = home
        for component in ["Library", "Application Support"] {
            directory.appendPathComponent(component, isDirectory: true)
            if !FileManager.default.fileExists(atPath: directory.path) {
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            }
            let attrs = try FileManager.default.attributesOfItem(atPath: directory.path)
            guard attrs[.type] as? FileAttributeType == .typeDirectory,
                  (attrs[.ownerAccountID] as? NSNumber)?.uint32Value == getuid() else {
                throw MenuError.message("Notification storage has unexpected ownership or is a link.")
            }
        }
        return try menuDirectory(for: key)
    }

    private func menuDirectory(for key: String, create: Bool = true) throws -> URL {
        guard key.utf8.count == 64, key.allSatisfy({ $0.isHexDigit }) else { throw DesktopError.storage }
        var directory = self.root
        var parent = stat()
        guard lstat(directory.path, &parent) == 0, parent.st_mode & S_IFMT == S_IFDIR,
              parent.st_uid == getuid() else { throw DesktopError.storage }
        for component in ["AgentPane", "Menu", key] {
            directory.appendPathComponent(component, isDirectory: true)
            if create && Darwin.mkdir(directory.path, 0o700) != 0 && errno != EEXIST { throw DesktopError.storage }
            var info = stat()
            // The host shares AgentPane with Instances and Services. Menu and its journals are private.
            let forbidden: mode_t = component == "AgentPane" ? 0o022 : 0o077
            let found = lstat(directory.path, &info)
            if !create, found != 0, errno == ENOENT { continue }
            guard found == 0, info.st_mode & S_IFMT == S_IFDIR,
                  info.st_uid == getuid(), info.st_mode & forbidden == 0 else { throw DesktopError.storage }
        }
        return directory
    }

    private func locked<T>(_ key: String, _ work: (URL) throws -> T) throws -> T {
        let directory = try menuDirectory(for: key)
        // Serialize compare-and-replace across windows and app processes, only during local file access.
        let lock = directory.appendingPathComponent("requests.lock")
        let fd = Darwin.open(lock.path, O_RDWR | O_CREAT | O_EXLOCK | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == getuid(),
              info.st_nlink == 1, info.st_mode & 0o077 == 0 else { throw DesktopError.storage }
        return try work(directory)
    }
}
