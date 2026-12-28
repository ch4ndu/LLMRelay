import AgentPaneShared
import BackgroundTasks
import UIKit
import UserNotifications
import WidgetKit

private let refreshID = "app.agentpane.mobile.refresh"
private let inboxPrefix = "inbox."

final class BackgroundAlerts: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    private let services = InboxServices()
    lazy var platform = IosPlatform(host: services)

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        BGTaskScheduler.shared.register(forTaskWithIdentifier: refreshID, using: .main) { [self] task in
            guard let refresh = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            // Arrange another opportunity even if the Keychain is locked this time.
            services.reschedule()
            // Both completion paths run on main. Expiration need not wait for a system callback.
            var completed = false
            func finish(_ success: Bool) {
                guard !completed else { return }
                completed = true
                refresh.expirationHandler = nil
                refresh.setTaskCompleted(success: success)
            }
            refresh.expirationHandler = { [weak self] in
                DispatchQueue.main.async {
                    guard !completed else { return }
                    self?.platform.expireRefresh()
                    finish(false)
                }
            }
            platform.backgroundRefresh { success in finish(success.boolValue) }
        }
        return true
    }

    func setActive(_ active: Bool) {
        platform.setForeground(active: active)
        if active { platform.refreshAlerts() } else { platform.stopAlertRefresh() }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        DispatchQueue.main.async { [self] in
            if response.actionIdentifier == UNNotificationDefaultActionIdentifier,
               response.notification.request.identifier.hasPrefix(inboxPrefix) {
                platform.openInbox()
            }
            completionHandler()
        }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list])
    }
}

private final class InboxServices: NSObject, IosInboxHost {
    private let center = UNUserNotificationCenter.current()
    private let scheduleLock = NSLock()
    private var scheduled = false
    private let cache = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)
        .first?.appendingPathComponent("inbox-episodes.json")
    private var seen: [String: [String]] = [:]

    func authorization(prompt: Bool, reply: @escaping (IosPermission) -> Void) {
        center.getNotificationSettings { [self] settings in
            switch settings.authorizationStatus {
            case .notDetermined where prompt:
                center.requestAuthorization(options: [.alert, .sound]) { granted, error in
                    reply(error == nil ? (granted ? .allowed : .denied) : .unknown)
                }
            case .notDetermined: reply(.ask)
            case .denied: reply(.denied)
            case .authorized, .provisional, .ephemeral: reply(.allowed)
            @unknown default: reply(.unknown)
            }
        }
    }

    func reschedule() {
        scheduleLock.lock()
        scheduled = false
        scheduleLock.unlock()
        _ = schedule()
    }

    func schedule() -> Bool {
        scheduleLock.lock()
        defer { scheduleLock.unlock() }
        if scheduled { return true }
        let request = BGAppRefreshTaskRequest(identifier: refreshID)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        do {
            try BGTaskScheduler.shared.submit(request)
            scheduled = true
            return true
        } catch {
            return false
        }
    }

    func resetInbox() {
        scheduleLock.lock()
        BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: refreshID)
        scheduled = false
        scheduleLock.unlock()
        center.removeAllPendingNotificationRequests()
        center.removeAllDeliveredNotifications()
        seen.removeAll()
        if let cache { try? FileManager.default.removeItem(at: cache) }
        updateWidget(count: -1, checked: 0)
    }

    // The shared coordinator serializes access to this app-private cache.
    func reconcile(keys: [String]) -> Bool {
        guard let cache else { return false }
        do {
            let data = try Data(contentsOf: cache)
            seen = try JSONDecoder().decode([String: [String]].self, from: data)
        } catch CocoaError.fileReadNoSuchFile {
            seen = [:]
        } catch {
            return false
        }
        let active = Set(keys)
        if active == Set(seen.keys) { return true }
        updateWidget(count: -1, checked: 0)
        for key in Set(seen.keys).subtracting(active) {
            removeAlert(key: key)
            seen.removeValue(forKey: key)
        }
        for key in active where seen[key] == nil { seen[key] = [] }
        return persist()
    }

    func episodes(key: String) -> [String]? { seen[key] }

    func saveEpisodes(key: String, episodes: [String]) -> Bool {
        if seen[key] == episodes { return true }
        seen[key] = episodes
        return persist()
    }

    private func persist() -> Bool {
        guard var cache else { return false }
        do {
            try FileManager.default.createDirectory(
                at: cache.deletingLastPathComponent(), withIntermediateDirectories: true
            )
            try JSONEncoder().encode(seen).write(to: cache, options: [.atomic, .completeFileProtection])
            var attributes = URLResourceValues()
            attributes.isExcludedFromBackup = true
            try cache.setResourceValues(attributes)
            return true
        } catch {
            return false
        }
    }

    func post(key: String, message: String, reply: @escaping (KotlinBoolean) -> Void) {
        let content = UNMutableNotificationContent()
        content.title = "Argus Prime"
        content.body = message
        content.sound = .default
        let request = UNNotificationRequest(identifier: inboxPrefix + key, content: content, trigger: nil)
        center.add(request) { error in reply(KotlinBoolean(bool: error == nil)) }
    }

    func removeAlert(key: String) {
        let names = [inboxPrefix + key]
        center.removePendingNotificationRequests(withIdentifiers: names)
        center.removeDeliveredNotifications(withIdentifiers: names)
    }

    func updateWidget(count: Int32, checked: Int64) {
        guard let url = InboxSnapshot.url else { return }
        do {
            if count >= 0 {
                let snapshot = InboxSnapshot(count: Int(count), checked: checked)
                try JSONEncoder().encode(snapshot).write(to: url, options: [.atomic, .completeFileProtection])
            } else {
                try FileManager.default.removeItem(at: url)
            }
        } catch {
            try? FileManager.default.removeItem(at: url)
        }
        WidgetCenter.shared.reloadTimelines(ofKind: "AttentionWidget")
    }
}
