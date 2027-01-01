import CryptoKit
import Foundation

// Only digests enter preferences. A repair can reuse a snapshot, so include the
// publication in ChangeTarget.key even when both sides still have the same bytes.
struct ReviewProgress {
    private struct Entry: Codable {
        let comparison: Data
        let marks: [Data]
    }

    private static let preference = "diff.viewed.v1"
    private let comparison: Data
    private let files: [Int64: Data]
    private(set) var viewed: Set<Int64>
    private(set) var sessionOnly = false

    @MainActor static func restore(key: [String], previous: String?, listing: J, defaults: MacSettings) async -> Self {
        await Self(key: key, previous: previous, listing: listing, saved: defaults.data(forKey: preference))
    }

    private init(key: [String], previous: String?, listing: J, saved: Data?) async {
        let baseline = listing["baseline"].text
        let files = listing["files"].items
        // ChangeTarget.key[1] binds live requests to one host boot. Reading marks survive restarts.
        let durableKey = key.enumerated().compactMap { $0.offset == 1 ? nil : $0.element }
        let identity = Self.digest(durableKey + [previous == nil ? "all" : "since", previous ?? "", baseline])
        comparison = identity
        let marks = Set(Self.entries(saved).first { $0.comparison == identity }?.marks ?? [])
        var ids = [Int64: Data]()
        for file in files.prefix(256) where !file.unchangedSetup {
            let index = file.indexForDiff
            ids[index] = Self.digest([String(index), file["path"].text], seed: identity)
        }
        self.files = ids
        viewed = Set(ids.compactMap { marks.contains($0.value) ? $0.key : nil })
    }

    @MainActor mutating func setViewed(_ value: Bool, index: Int64, defaults: MacSettings) {
        guard files[index] != nil, viewed.contains(index) != value else { return }
        if value { viewed.insert(index) } else { viewed.remove(index) }
        var entries = Self.entries(defaults.data(forKey: Self.preference)).filter { $0.comparison != comparison }
        if !viewed.isEmpty {
            entries.append(Entry(comparison: comparison, marks: viewed.compactMap { files[$0] }))
        }
        guard let data = try? PropertyListEncoder().encode(Array(entries.suffix(32))) else {
            sessionOnly = true
            return
        }
        defaults.set(data, forKey: Self.preference)
        sessionOnly = defaults.data(forKey: Self.preference) != data
    }

    private static func entries(_ data: Data?) -> [Entry] {
        guard let data, data.count <= 512 * 1024,
              let entries = try? PropertyListDecoder().decode([Entry].self, from: data),
              entries.count <= 32, Set(entries.map(\.comparison)).count == entries.count else { return [] }
        return entries.filter {
            $0.comparison.count == 32 && $0.marks.count <= 256 &&
                $0.marks.allSatisfy { $0.count == 32 } && Set($0.marks).count == $0.marks.count
        }
    }

    private static func digest(_ fields: [String], seed: Data = Data()) -> Data {
        var hash = SHA256()
        hash.update(data: seed)
        for field in fields {
            let bytes = Data(field.utf8)
            hash.update(data: Data("\(bytes.count):".utf8))
            hash.update(data: bytes)
        }
        return Data(hash.finalize())
    }
}
