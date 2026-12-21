import CryptoKit
import Darwin
import Foundation
import UniformTypeIdentifiers

struct EvidenceLinks: Codable, Equatable, Sendable {
    struct Link: Codable, Hashable, Sendable {
        enum Source: Codable, Hashable, Sendable {
            case check(id: String, receipt: String)
            case media(EvidenceMedia)
        }

        let requirement: Int
        let source: Source
    }

    let result: String
    var links: [Link] = []

    func valid(for target: EvidenceResult) -> Bool {
        guard result == target.id, Set(links).count == links.count else { return false }
        return links.allSatisfy { link in
            guard target.criteria.indices.contains(link.requirement) else { return false }
            switch link.source {
            case .check(let id, let receipt): return !id.isEmpty && !receipt.isEmpty
            case .media(let file): return file.valid
            }
        }
    }
}

struct EvidenceMedia: Codable, Hashable, Sendable {
    static let screenshots: [UTType] = [.png, .jpeg, .heic]
    static let recordings: [UTType] = [.quickTimeMovie, .mpeg4Movie]

    enum Failure: LocalizedError {
        case unavailable, changed

        var errorDescription: String? {
            switch self {
            case .unavailable:
                return "Choose the original file on this Mac, up to 512 MB. Use PNG, JPEG, HEIC, MOV or MP4. Aliases and symbolic links won’t work."
            case .changed:
                return "This file changed since you linked it. Check the original file or remove the link."
            }
        }
    }

    let path, digest: String
    var url: URL { URL(fileURLWithPath: path, isDirectory: false) }
    var recording: Bool { Self.recordings.contains { $0 == UTType(filenameExtension: url.pathExtension) } }
    var valid: Bool {
        path.hasPrefix("/") && !path.utf8.contains(0) && digest.utf8.count == 64 && digest.allSatisfy(\.isHexDigit) &&
            (recording || Self.screenshots.contains { $0 == UTType(filenameExtension: url.pathExtension) })
    }

    // Read only after the user chooses a file or requests a reveal. Keep the
    // digest and path on this Mac. No media or path enters a task or report.
    static func inspect(_ url: URL) async throws -> Self {
        let limit = 512 * 1024 * 1024
        guard url.isFileURL, !url.path.utf8.contains(0),
              let type = UTType(filenameExtension: url.pathExtension), (screenshots + recordings).contains(type),
              let values = try? url.resourceValues(forKeys: [.volumeIsLocalKey, .isAliasFileKey]),
              values.volumeIsLocal == true, values.isAliasFile != true else { throw Failure.unavailable }
        let descriptor = Darwin.open(url.path, O_RDONLY | O_NOFOLLOW_ANY | O_CLOEXEC | O_NONBLOCK)
        guard descriptor >= 0 else { throw Failure.unavailable }
        defer { Darwin.close(descriptor) }
        var info = stat()
        guard fstat(descriptor, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_size > 0, info.st_size <= limit else { throw Failure.unavailable }
        let file = FileHandle(fileDescriptor: descriptor, closeOnDealloc: false)
        var hasher = SHA256()
        var length = 0
        while let chunk = try file.read(upToCount: 1024 * 1024), !chunk.isEmpty {
            try Task.checkCancellation()
            length += chunk.count
            guard length <= limit else { throw Failure.unavailable }
            hasher.update(data: chunk)
        }
        var current = stat()
        guard length == info.st_size, lstat(url.path, &current) == 0,
              current.st_dev == info.st_dev, current.st_ino == info.st_ino, current.st_size == info.st_size,
              current.st_mtimespec.tv_sec == info.st_mtimespec.tv_sec,
              current.st_mtimespec.tv_nsec == info.st_mtimespec.tv_nsec else { throw Failure.changed }
        return Self(path: url.path, digest: hasher.finalize().map { String(format: "%02x", $0) }.joined())
    }
}
