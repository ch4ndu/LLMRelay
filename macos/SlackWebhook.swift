import Foundation

enum SlackOutcome: Equatable {
    case accepted, rejected, revoked, uncertain
    case rateLimited(TimeInterval)
}

enum SlackWebhook {
    static func parse(_ text: String) -> URL? {
        let pattern = #"\Ahttps://hooks\.slack\.com/services/T[A-Z0-9]{2,63}/B[A-Z0-9]{2,63}/[A-Za-z0-9_-]{16,128}\z"#
        guard text.utf8.count <= 300, text.range(of: pattern, options: .regularExpression) != nil,
              let url = URL(string: text), url.absoluteString == text else { return nil }
        return url
    }

    static func payload(_ text: String) -> Data? {
        try? JSONSerialization.data(withJSONObject: [
            "text": text, "mrkdwn": false, "link_names": false, "unfurl_links": false, "unfurl_media": false
        ])
    }

    static func outcome(_ data: Data, response: URLResponse) -> SlackOutcome {
        guard let http = response as? HTTPURLResponse else { return .uncertain }
        switch http.statusCode {
        case 200:
            return data == Data("ok".utf8) || data == Data("ok\n".utf8) ? .accepted : .uncertain
        case 429:
            let delay = http.value(forHTTPHeaderField: "Retry-After").flatMap(TimeInterval.init) ?? 60
            return .rateLimited(delay.isFinite ? max(delay, 1) : 60)
        case 401, 403, 404, 410:
            return .revoked
        case 408:
            return .uncertain
        case 400...499:
            return .rejected
        default:
            return .uncertain
        }
    }
}

protocol SlackSecretStore {
    func read(_ instance: String, interactive: Bool) async throws -> URL
    func save(_ url: URL, instance: String) async throws
    func remove(_ instance: String) async throws
}
