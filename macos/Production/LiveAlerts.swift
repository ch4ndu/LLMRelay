import AppKit
import Darwin
import Foundation
import Security
import UserNotifications

@MainActor
final class LiveAlerts: NSObject, MenuAlerts, UNUserNotificationCenterDelegate {
    private let center = UNUserNotificationCenter.current()
    private let journal: LiveJournal
    private var activate: (@MainActor ([String: String]) -> Void)?

    init(journal: LiveJournal) {
        self.journal = journal
        super.init()
    }

    func register(_ activate: @escaping @MainActor ([String: String]) -> Void) {
        self.activate = activate
        center.delegate = self
    }

    func checkAccess(_ complete: @escaping @MainActor @Sendable (MenuAlertAccess) -> Void) {
        center.getNotificationSettings { settings in
            let access: MenuAlertAccess
            switch settings.authorizationStatus {
            case .authorized: access = .authorized
            case .provisional: access = .provisional
            case .denied: access = .denied
            default: access = .unknown
            }
            DispatchQueue.main.async { complete(access) }
        }
    }

    func openSettings() -> Bool {
        guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.notifications") else { return false }
        return NSWorkspace.shared.open(url)
    }

    func requestAccess(_ complete: @escaping @MainActor @Sendable (Bool, Bool) -> Void) {
        center.requestAuthorization(options: [.alert, .sound]) { allowed, error in
            let failed = error != nil
            DispatchQueue.main.async { complete(allowed, failed) }
        }
    }

    private func ledgerURL(for key: String?) throws -> URL {
        guard let key else { throw MenuError.message("Choose a workspace first.") }
        let folder = try journal.ledgerDirectory(for: key)
        return folder.appendingPathComponent("ledger.json")
    }

    func loadLedger(for key: String?) throws -> BackgroundAttention.Ledger? {
        let url = try ledgerURL(for: key)
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        guard attrs[.type] as? FileAttributeType == .typeRegular,
              (attrs[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
              ((attrs[.size] as? NSNumber)?.intValue ?? Int.max) <= 1024 * 1024 else {
            throw MenuError.message("Notification history cannot be safely read. Delivery is disabled for this launch.")
        }
        let ledger = try JSONDecoder().decode(BackgroundAttention.Ledger.self, from: Data(contentsOf: url))
        guard ledger.entries.count <= 512 else { throw MenuError.message("Notification history exceeds its bound.") }
        return ledger
    }

    func persist(_ ledger: BackgroundAttention.Ledger, for key: String?) throws {
        let url = try ledgerURL(for: key)
        try JSONEncoder().encode(ledger).write(to: url, options: [.atomic])
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        let file = try FileHandle(forWritingTo: url)
        try file.synchronize(); try file.close()
        let fd = Darwin.open(url.deletingLastPathComponent().path, O_RDONLY)
        guard fd >= 0 else { throw MenuError.message("Notification history directory cannot be synced.") }
        defer { Darwin.close(fd) }
        guard fsync(fd) == 0 else { throw MenuError.message("Notification history could not be saved durably.") }
    }

    func requestIDs(_ complete: @escaping @MainActor @Sendable (Set<String>) -> Void) {
        center.getPendingNotificationRequests { pending in
            let pendingIDs = pending.map(\.identifier)
            UNUserNotificationCenter.current().getDeliveredNotifications { delivered in
                let ids = Set(pendingIDs + delivered.map { $0.request.identifier })
                DispatchQueue.main.async { complete(ids) }
            }
        }
    }

    func deliver(_ delivery: BackgroundAttention.Delivery, instance: String,
                 complete: @escaping @MainActor @Sendable (Bool) -> Void) {
        let content = UNMutableNotificationContent()
        content.title = "Argus Prime needs your attention"
        content.body = "Open Argus Prime to review the current item. No action has been approved."
        content.sound = .default
        content.userInfo = ["instance_key": instance, "attention_id": delivery.attention,
                            "episode_key": delivery.episode]
        center.add(UNNotificationRequest(identifier: delivery.requestID, content: content, trigger: nil)) { error in
            let accepted = error == nil
            DispatchQueue.main.async { complete(accepted) }
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else { completionHandler(); return }
        let request = response.notification.request
        let info = request.content.userInfo
        let activation: [String: String] = ["instance_key", "attention_id", "episode_key"].reduce(into: ["request": request.identifier]) {
            values, key in values[key] = info[key] as? String
        }
        DispatchQueue.main.async { [weak self] in self?.activate?(activation) }
        completionHandler()
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .sound])
    }
}

extension SlackWebhook {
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
