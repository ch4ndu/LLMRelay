import Foundation

@MainActor
protocol BackgroundReading: AnyObject, Sendable {
    func read(_ request: BackgroundControl.Request, deadline: DispatchTime,
              completion: @escaping @MainActor @Sendable (BackgroundControl.Reply) -> Void)
    func cancel()
}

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

        func validate() throws {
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

    private let reader: any BackgroundReading

    nonisolated init(reader: any BackgroundReading) {
        self.reader = reader
    }

    func read(_ request: Request, deadline: DispatchTime = .distantFuture,
              completion: @escaping @MainActor @Sendable (Reply) -> Void) {
        reader.read(request, deadline: deadline, completion: completion)
    }

    func cancel() { reader.cancel() }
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
