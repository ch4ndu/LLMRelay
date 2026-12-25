import Foundation
import Security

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

    private final class NoRedirects: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask,
                        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                        completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(nil)
        }
    }

    static func send(_ url: URL, _ text: String) async -> SlackOutcome {
        guard parse(url.absoluteString) == url, let body = payload(text) else { return .rejected }
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.urlCache = nil
        config.timeoutIntervalForRequest = 10
        config.timeoutIntervalForResource = 15
        let session = URLSession(configuration: config, delegate: NoRedirects(), delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.httpBody = body
        request.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        do {
            try Task.checkCancellation()
            let (data, response) = try await session.data(for: request)
            return outcome(data, response: response)
        } catch {
            return .uncertain
        }
    }
}

protocol SlackSecretStore {
    func read(_ instance: String, interactive: Bool) async throws -> URL
    func save(_ url: URL, instance: String) async throws
    func remove(_ instance: String) async throws
}

// The file-based Keychain supports this ad hoc app without a shared access group.
// Serialize every call because the interaction setting affects the entire process.
actor SlackKeychain: SlackSecretStore {
    static let shared = SlackKeychain()
    private init() {}
    private enum Failure: Error { case unavailable }

    private func query(_ instance: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "com.agentpane.slack.incoming-webhook",
         kSecAttrAccount as String: instance]
    }

    func read(_ instance: String, interactive: Bool) throws -> URL {
        var attributes = query(instance)
        attributes[kSecReturnData as String] = true
        attributes[kSecMatchLimit as String] = kSecMatchLimitOne
        var value: CFTypeRef?
        let status: OSStatus
        if interactive {
            status = SecItemCopyMatching(attributes as CFDictionary, &value)
        } else {
            var previous: DarwinBoolean = false
            var restored = false
            guard SecKeychainGetUserInteractionAllowed(&previous) == errSecSuccess,
                  SecKeychainSetUserInteractionAllowed(false) == errSecSuccess else { throw Failure.unavailable }
            do {
                defer { restored = SecKeychainSetUserInteractionAllowed(previous.boolValue) == errSecSuccess }
                status = SecItemCopyMatching(attributes as CFDictionary, &value)
            }
            guard restored else { throw Failure.unavailable }
        }
        guard status == errSecSuccess, let data = value as? Data,
              let url = SlackWebhook.parse(String(decoding: data, as: UTF8.self)) else { throw Failure.unavailable }
        return url
    }

    func save(_ url: URL, instance: String) throws {
        let match = query(instance)
        var attributes = match
        let data = Data(url.absoluteString.utf8)
        attributes[kSecValueData as String] = data
        let status = SecItemAdd(attributes as CFDictionary, nil)
        if status == errSecDuplicateItem {
            guard SecItemUpdate(match as CFDictionary, [kSecValueData as String: data] as CFDictionary) == errSecSuccess
            else { throw Failure.unavailable }
        } else if status != errSecSuccess {
            throw Failure.unavailable
        }
    }

    func remove(_ instance: String) throws {
        let status = SecItemDelete(query(instance) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw Failure.unavailable }
    }
}
