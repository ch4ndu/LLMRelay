import CryptoKit
import Darwin
import Foundation

// Both export formats stage privately in the selected parent. Use its descriptor
// for all writes and publish only a new name after the complete result verifies.
struct AcceptedExport: Equatable {
    enum Failure: LocalizedError {
        case destination, moved, existing, write, unsafe, permissions

        var errorDescription: String? {
            switch self {
            case .destination: return "Choose a location outside all Git projects and Argus Prime’s data folder."
            case .moved: return "A project folder couldn’t be verified. Choose a location outside all Git projects."
            case .existing: return "That name is taken. Nothing was replaced. Choose a different folder or patch name."
            case .write: return "Couldn’t save the result. Check free space and choose a folder you can write to."
            case .unsafe: return "A file name or link prevented a safe copy. Nothing was saved. Review the changed files."
            case .permissions: return "This location can’t keep the saved permissions. Choose a folder on this Mac."
            }
        }
    }

    let url: URL
    let protectedPaths: [String]
    let checkoutPaths: [String]

    // A linked worktree has a .git file instead of a directory. Do not trust
    // an old registration path after any of its components became a link.
    private func checkoutMissing(_ path: String) -> Bool {
        let folder = Darwin.open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC)
        guard folder >= 0 else { return true }
        defer { Darwin.close(folder) }
        var marker = stat()
        guard fstatat(folder, ".git", &marker, AT_SYMLINK_NOFOLLOW) == 0 else { return true }
        let kind = marker.st_mode & S_IFMT
        return kind != S_IFDIR && kind != S_IFREG
    }

    private func check(_ folder: Int32) throws {
        var path = [CChar](repeating: 0, count: Int(MAXPATHLEN))
        guard fcntl(folder, F_GETPATH, &path) == 0 else { throw Failure.destination }
        let actual = URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath()
        guard !protectedPaths.isEmpty, !checkoutPaths.isEmpty,
              actual.path == url.deletingLastPathComponent().resolvingSymlinksInPath().path else {
            throw Failure.destination
        }
        for root in protectedPaths + checkoutPaths {
            guard root.hasPrefix("/"), !root.utf8.contains(0) else { throw Failure.destination }
            let components = URL(fileURLWithPath: root).resolvingSymlinksInPath().pathComponents
            guard !actual.pathComponents.starts(with: components, by: {
                $0.caseInsensitiveCompare($1) == .orderedSame
            }) else { throw Failure.destination }
        }
        // A moved project may now live anywhere. While its recorded location
        // is stale, allow saves outside Git checkouts only.
        if checkoutPaths.contains(where: checkoutMissing) {
            var ancestor = actual
            var marker = stat()
            while true {
                guard lstat(ancestor.appendingPathComponent(".git").path, &marker) != 0,
                      errno == ENOENT else { throw Failure.moved }
                if ancestor.path == "/" { break }
                ancestor.deleteLastPathComponent()
            }
        }
    }

    private func openParent() throws -> Int32 {
        let name = url.lastPathComponent
        guard url.isFileURL, !["", ".", ".."].contains(name), !name.utf8.contains(47),
              !url.path.utf8.contains(0) else { throw Failure.destination }
        let parent = url.deletingLastPathComponent()
        let folder = Darwin.open(parent.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard folder >= 0 else { throw Failure.destination }
        do {
            try check(folder)
            return folder
        } catch {
            Darwin.close(folder)
            throw error
        }
    }

    private func publish(_ folder: Int32, _ temporary: String) throws {
        try check(folder)
        try Task.checkCancellation()
        guard renameatx_np(folder, temporary, folder, url.lastPathComponent, UInt32(RENAME_EXCL)) == 0 else {
            throw errno == EEXIST ? Failure.existing : Failure.write
        }
    }

    private func write(_ data: Data, in folder: Int32, name: String, mode: mode_t = 0o600) throws {
        let fd = openat(folder, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Failure.write }
        defer { Darwin.close(fd) }
        do {
            try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: data)
            var saved = stat()
            guard fchmod(fd, mode) == 0, fstat(fd, &saved) == 0, saved.st_mode & 0o777 == mode
            else { throw Failure.permissions }
            guard saved.st_size == data.count, fsync(fd) == 0 else { throw Failure.write }
        } catch {
            unlinkat(folder, name, 0)
            throw error as? Failure ?? .write
        }
    }

    func savePatch(_ data: Data) async throws {
        guard url.pathExtension.lowercased() == "patch", !data.isEmpty else { throw Failure.destination }
        let folder = try openParent()
        defer { Darwin.close(folder) }
        let temporary = ".agentpane-" + UUID().uuidString
        try write(data, in: folder, name: temporary)
        do { try publish(folder, temporary) }
        catch {
            unlinkat(folder, temporary, 0)
            throw error
        }
    }

    // The inventory is sorted by UTF-8 path. Never resolve an entry through a
    // link. Track exact directory spellings to catch aliases on folding volumes.
    func saveCopy(baseline: String, hash: String, changes: [J]?,
                  read: @MainActor (Int64) async throws -> J,
                  verify: @MainActor () throws -> Void) async throws {
        let parent = try openParent()
        defer { Darwin.close(parent) }
        let temporary = ".agentpane-" + UUID().uuidString
        guard mkdirat(parent, temporary, 0o700) == 0 else { throw Failure.write }
        let directory = O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC
        let root = openat(parent, temporary, directory)
        guard root >= 0 else {
            unlinkat(parent, temporary, AT_REMOVEDIR)
            throw Failure.write
        }
        defer { Darwin.close(root) }
        var created: [(parent: String, name: String, flags: Int32)] = []
        var folders = Set<Data>()
        var published = false
        defer {
            if !published {
                for item in created.reversed() {
                    let folder = openat(root, item.parent, directory)
                    if folder >= 0 {
                        unlinkat(folder, item.name, item.flags)
                        Darwin.close(folder)
                    }
                }
                unlinkat(parent, temporary, AT_REMOVEDIR)
            }
        }

        func makeFolder(_ parts: [String]) throws -> Int32 {
            var path = "."
            var folder = openat(root, path, directory)
            guard folder >= 0 else { throw Failure.write }
            for name in parts {
                let next = path + "/" + name
                if folders.insert(Data(next.utf8)).inserted {
                    guard mkdirat(folder, name, 0o700) == 0 else {
                        Darwin.close(folder)
                        throw Failure.write
                    }
                    created.append((path, name, AT_REMOVEDIR))
                }
                let child = openat(folder, name, directory)
                Darwin.close(folder)
                guard child >= 0 else { throw Failure.unsafe }
                folder = child
                path = next
            }
            return folder
        }

        var opened = stat()
        guard fstat(root, &opened) == 0, opened.st_mode & 0o077 == 0 else { throw Failure.permissions }
        Darwin.close(try makeFolder(["Files"]))
        var index: Int64 = 0, total: Int64 = 0
        var count: Int64?, expected: Int64?
        var previous: String?
        var unverifiedAbsences: [J] = []
        var remaining = [String: J]()
        var seen = Set<String>()
        for change in changes ?? [] {
            let path = change["path"].text.lowercased()
            guard change["path"].safeSnapshotPath, remaining.count < J.snapshotPathLimit, remaining[path] == nil
            else { throw DesktopError.invalid }
            remaining[path] = change
        }
        repeat {
            try Task.checkCancellation()
            let page = try await read(index)
            guard page.validInventoryPage, page["baseline"].text == baseline, page["index"].number == index,
                  let entries = page["entry_count"].number, let bytes = page["total_bytes"].number,
                  count == nil || (entries == count && bytes == expected) else { throw DesktopError.stale }
            count = entries
            expected = bytes
            for item in page["entries"].items {
                try Task.checkCancellation()
                let path = item["path"].text
                var parts = path.utf8.split(separator: 47, omittingEmptySubsequences: false)
                    .map { String(decoding: $0, as: UTF8.self) }
                guard !path.utf8.contains(0), seen.insert(path.lowercased()).inserted,
                      previous?.utf8.lexicographicallyPrecedes(path.utf8) ?? true,
                      parts.first != ".agentpane-snapshot-meta",
                      parts.allSatisfy({ !["", ".", "..", ".git"].contains($0.lowercased()) }),
                      let name = parts.popLast() else { throw Failure.unsafe }
                index += 1
                previous = path
                if let change = remaining.removeValue(forKey: path.lowercased()) {
                    guard path.utf8.elementsEqual(change["path"].text.utf8),
                          item["deleted"].flag == (change["status"] == "deleted") else { throw DesktopError.invalid }
                    if item["kind"] == "file" {
                        guard let mode = change["after_mode"].number, mode & 0o170000 == 0o100000,
                              item["bytes"] == change["after_bytes"],
                              item["mode"].number == mode || item["mode"].number == (mode & 0o777)
                        else { throw DesktopError.invalid }
                    } else if item["kind"] == "symlink" {
                        guard let mode = change["after_mode"].number, mode & 0o170000 == 0o120000 else { throw DesktopError.invalid }
                    }
                }
                if item["deleted"].flag {
                    if changes == nil { unverifiedAbsences.append(.string(path)) }
                    continue
                }
                let parentParts = ["Files"] + parts
                let folder = try makeFolder(parentParts)
                defer { Darwin.close(folder) }
                if item["kind"] == "symlink" {
                    let target = item["symlink_target"].text
                    guard !target.isEmpty, !target.utf8.contains(0), target.utf8.first != 47,
                          !target.utf8.split(separator: 47).contains(where: { $0.elementsEqual("..".utf8) })
                    else { throw Failure.unsafe }
                    guard symlinkat(target, folder, name) == 0 else { throw Failure.write }
                } else {
                    guard let data = Data(base64Encoded: item["data"].text),
                          Int64(data.count) == item["bytes"].number,
                          let mode = item["mode"].number,
                          SHA256.hash(data: data).map({ String(format: "%02x", $0) }).joined() == item["hash"].text
                    else { throw DesktopError.invalid }
                    total += Int64(data.count)
                    guard total <= bytes else { throw DesktopError.invalid }
                    try write(data, in: folder, name: name, mode: mode_t(mode & 0o777))
                }
                created.append((parentParts.joined(separator: "/"), name, 0))
            }
        } while index != count
        guard total == expected, remaining.values.allSatisfy({ $0["status"] == "deleted" }) else { throw DesktopError.invalid }
        // An inventory absence can also be a new file staged and then removed
        // during the task. Only a comparison against the base proves deletion.
        let removed = changes?.filter { $0["status"] == "deleted" }.map { $0["path"] }
        let details: J = ["starting_commit": .string(baseline), "snapshot_sha256": .string(hash),
                          "removed_files": removed.map(J.array) ?? .null,
                          "unverified_absences": .array(unverifiedAbsences),
                          "changes": changes.map(J.array) ?? .null]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        try write(encoder.encode(details), in: root, name: "Changes.json")
        created.append((".", "Changes.json", 0))
        try await verify()
        var named = stat()
        guard fstatat(parent, temporary, &named, AT_SYMLINK_NOFOLLOW) == 0,
              named.st_mode & 0o077 == 0,
              opened.st_ino == named.st_ino, opened.st_dev == named.st_dev else { throw Failure.destination }
        try publish(parent, temporary)
        published = true
    }
}
