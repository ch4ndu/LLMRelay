import Foundation
import Combine

enum SlackKind: String, CaseIterable, Codable {
    case guidance, permission, blocker, signIn = "sign_in", usage, review, pullRequest = "pull_request", completion

    var label: String {
        switch self {
        case .guidance: return "Manager questions"
        case .permission: return "Permission requests"
        case .blocker: return "Blockers"
        case .signIn: return "Provider sign-in"
        case .usage: return "Usage and capacity limits"
        case .review: return "Human review"
        case .pullRequest: return "Review creating a pull request"
        case .completion: return "Task completed"
        }
    }

    var summary: String {
        switch self {
        case .guidance: return "The Manager needs guidance."
        case .permission: return "An agent needs a permission decision."
        case .blocker: return "Work is blocked."
        case .signIn: return "A provider account needs attention."
        case .usage: return "A provider reported a usage or capacity limit."
        case .review: return "Work is ready for your review."
        case .pullRequest: return "A local result was accepted. Review whether to create a pull request."
        case .completion: return "A task is complete."
        }
    }
}

struct SlackDisclosure: Codable, Equatable {
    var projectName = false
    var taskTitle = false
    var summary = false
}

struct SlackPreferences: Codable, Equatable {
    var configured = false
    var reconnectNeeded = false
    var enabled = false
    var projects: [String: SlackDisclosure] = [:]
    var kinds = Set(SlackKind.allCases.filter { $0 != .completion })
    var quietHours = false
    var quietStart = 22 * 60
    var quietEnd = 7 * 60

    func isQuiet(_ date: Date, calendar: Calendar = .current) -> Bool {
        guard quietHours else { return false }
        let minute = calendar.component(.hour, from: date) * 60 + calendar.component(.minute, from: date)
        return quietStart < quietEnd ? (quietStart..<quietEnd).contains(minute)
            : minute >= quietStart || minute < quietEnd
    }

    func includes(_ wait: NotificationWait) -> Bool {
        enabled && projects[wait.project_id] != nil && kinds.contains(wait.kind)
    }
}

struct NotificationWait: Decodable, Identifiable, Equatable {
    let id, project_id: String
    let task_id: String?
    let kind: SlackKind
}

@MainActor
final class SlackAlerts: ObservableObject {
    @Published private(set) var preferences = SlackPreferences()
    @Published private(set) var instance: String?
    @Published private(set) var status = ""
    var reconnectNeeded: Bool { preferences.reconnectNeeded }
    @Published private var sending = false
    var busy: Bool { sending || editingConnection }
    @Published private(set) var editingConnection = false
    @Published private(set) var unavailable = false
    @Published private(set) var delay = ""

    private let defaults: MacSettings
    private struct Delivery {
        let store: any SlackSecretStore
        let post: (URL, String) async -> SlackOutcome
        let now: () -> Date
    }
    private let delivery: Delivery?
    private var boot: String?
    private var revision: String?
    private var sourceIDs = Set<String>()
    private var latestRevision: UInt64 = 0
    private(set) var readToken = UUID()
    private var configuration = UUID()
    private var operation: Task<Void, Never>?
    private var nextPost = Date.distantPast

    private struct Pending {
        let event: NotificationWait
        let since: Date
        var retried = false
    }
    private var baseline = SlackPreferences()
    private var active = Set<String>()
    private var retired: [String] = []
    private var pending: [String: Pending] = [:]

    init(defaults: MacSettings, store: any SlackSecretStore,
         post: @escaping (URL, String) async -> SlackOutcome,
         now: @escaping () -> Date) {
        self.defaults = defaults
        delivery = Delivery(store: store, post: post, now: now)
    }

    init(settingsOnly defaults: MacSettings) {
        self.defaults = defaults
        delivery = nil
    }

    func connect(_ instance: String?) {
        guard self.instance != instance else { return }
        invalidate()
        self.instance = instance
        boot = nil
        unavailable = false
        status = ""
        var saved = instance.flatMap { defaults.data(forKey: "slack.\($0)") }
            .flatMap { try? JSONDecoder().decode(SlackPreferences.self, from: $0) } ?? SlackPreferences()
        if delivery == nil {
            saved.configured = false
            saved.enabled = false
            saved.reconnectNeeded = false
        }
        preferences = saved
    }

    func edit(_ change: (inout SlackPreferences) -> Void) {
        guard instance != nil, !editingConnection else { return }
        var updated = preferences
        change(&updated)
        guard delivery != nil || (!updated.configured && !updated.enabled && !updated.reconnectNeeded) else { return }
        updated.enabled = updated.enabled && updated.configured && !reconnectNeeded
        guard updated != preferences else { return }
        invalidate(reset: !updated.enabled)
        baseline.projects = baseline.projects.filter { updated.projects[$0.key] != nil }
        baseline.kinds.formIntersection(updated.kinds)
        pending = pending.filter { updated.includes($0.value.event) }
        preferences = updated
        persist()
    }

    private func persist() {
        guard let instance else { return }
        persist(preferences, for: instance)
    }

    private func persist(_ preferences: SlackPreferences, for instance: String) {
        guard let encoded = try? JSONEncoder().encode(preferences) else { return }
        defaults.set(encoded, forKey: "slack.\(instance)")
    }

    func invalidate(reset: Bool = true) {
        configuration = UUID()
        operation?.cancel()
        readToken = UUID()
        revision = nil
        if reset {
            latestRevision = 0
            sourceIDs.removeAll()
            baseline = SlackPreferences()
            pending.removeAll()
            active.removeAll()
            retired.removeAll()
        }
    }

    func save(_ text: String) {
        guard delivery != nil else { return }
        guard let url = SlackWebhook.parse(text) else {
            status = "Paste the complete incoming webhook URL from Slack. Check for extra spaces."
            return
        }
        changeConnection("Webhook saved. Send a test to check the channel.") { store, instance in
            try await store.save(url, instance: instance)
        }
    }

    func reconnect() {
        changeConnection("Keychain access restored. Send a test to check the channel.") { store, instance in
            _ = try await store.read(instance, interactive: true)
        }
    }

    func remove() {
        changeConnection("Webhook removed from this Mac.", removing: true) { store, instance in
            try await store.remove(instance)
        }
    }

    private func changeConnection(_ message: String, removing: Bool = false,
                                  perform: @escaping (any SlackSecretStore, String) async throws -> Void) {
        guard let delivery, let instance, !editingConnection else { return }
        invalidate()
        preferences.enabled = false
        // Keep Remove available if the app exits before Keychain reports the outcome.
        preferences.reconnectNeeded = true
        persist()
        let disabled = preferences
        let token = configuration
        status = ""
        editingConnection = true
        Task {
            defer { editingConnection = false }
            do {
                try await perform(delivery.store, instance)
                // Keychain can finish after a folder switch or service restart.
                // Reconcile only the original folder and leave its alerts off.
                var updated = disabled
                updated.configured = !removing
                updated.reconnectNeeded = false
                persist(updated, for: instance)
                guard self.instance == instance else { return }
                preferences = updated
                if configuration == token { status = message }
            } catch {
                guard configuration == token else { return }
                keychainFailed(removing: removing)
            }
        }
    }

    private func keychainFailed(removing: Bool = false) {
        preferences.enabled = false
        preferences.reconnectNeeded = true
        status = removing ? "Keychain could not remove the webhook. Alerts are off. Try Remove again."
            : "Keychain access failed. Alerts are off. Choose Reconnect Slack or save a replacement."
        persist()
    }

    private var enabled: Bool {
        delivery != nil && preferences.enabled && preferences.configured && !reconnectNeeded && !editingConnection
            && !preferences.projects.isEmpty && !preferences.kinds.isEmpty
    }

    func wantsSnapshot(boot: String, revision: String, sources: Set<String> = []) -> Bool {
        guard let delivery else { return false }
        if self.boot != boot {
            if self.boot != nil { invalidate() }
            self.boot = boot
        }
        guard enabled, !boot.isEmpty else { return false }
        let date = delivery.now()
        // Timed observations can change at the same revision. A status refresh
        // can displace the queued read, so only observe can restore the revision.
        if sourceIDs != sources || self.revision != revision {
            // A keychain read can still be suspended when attention changes.
            // Invalidate it immediately, before the workspace reply arrives.
            readToken = UUID()
            sourceIDs = sources
            self.revision = nil
            if let observed = UInt64(revision) {
                latestRevision = max(latestRevision, observed)
            }
        }
        return self.revision != revision ||
            (!pending.isEmpty && !busy && date >= nextPost && !preferences.isQuiet(date))
    }

    func missedRead(_ snapshot: WorkspaceSnapshot? = nil) {
        guard enabled else { return }
        let reason: String
        switch snapshot?.notification_delay {
        case "sources": reason = "Some current sessions, recoveries or pending permissions are missing. Review pending requests on this Mac."
        case "size", "count": reason = "The alert list exceeds the workspace limit. Review outstanding work on this Mac."
        default: reason = "Argus Prime couldn’t verify current work. Refresh the workspace and check the service."
        }
        let affected = snapshot?.projects.filter { preferences.projects[$0.id] != nil }.map(\.name).sorted() ?? []
        delay = reason + (affected.isEmpty ? " Alerts are paused for all selected projects."
            : " Alerts are paused for " + affected.joined(separator: ", ") + ".")
        readToken = UUID()
        revision = nil
        unavailable = true
    }

    func observe(_ snapshot: WorkspaceSnapshot?, token: UUID) {
        guard let delivery, token == readToken, enabled else { return }
        guard let snapshot, snapshot.instance_key == instance, snapshot.incarnation == boot,
              let version = UInt64(snapshot.revision), version >= latestRevision,
              let events = snapshot.notificationWaits else {
            missedRead(snapshot?.instance_key == instance && snapshot?.incarnation == boot ? snapshot : nil)
            return
        }
        readToken = UUID()
        unavailable = false
        latestRevision = version
        revision = snapshot.revision
        let date = delivery.now()
        let selected = events.filter(preferences.includes)
        let ids = Set(selected.map(\.id))
        let removed = Set(preferences.projects.keys).subtracting(snapshot.projectByID.keys)
        if !removed.isEmpty {
            edit { policy in removed.forEach { policy.projects.removeValue(forKey: $0) } }
        }
        // Only a complete observation can retire a wait. Keep a bounded memory
        // of older outcomes when one underlying source temporarily disappears.
        retired.append(contentsOf: active.subtracting(ids).subtracting(pending.keys))
        if retired.count > 2048 { retired.removeFirst(retired.count - 2048) }
        let current = Dictionary(uniqueKeysWithValues: selected.map { ($0.id, $0) })
        pending = pending.filter { current[$0.key] == $0.value.event }
        let known = active.union(retired)
        let reviewing = Set(selected.filter { $0.kind == .pullRequest }.compactMap(\.task_id))
        for event in selected where !known.contains(event.id) && baseline.includes(event) {
            if event.kind == .completion, let id = event.task_id, reviewing.contains(id) { continue }
            pending[event.id] = Pending(event: event, since: date)
        }
        active = ids
        baseline = preferences
        guard !busy, date >= nextPost, !preferences.isQuiet(date),
              pending.values.contains(where: { date.timeIntervalSince($0.since) >= 3 }) else { return }
        let batch = pending.values.filter { date.timeIntervalSince($0.since) >= 3 }
            .sorted { $0.since < $1.since }.prefix(8)
        send(Self.message(batch.map(\.event), preferences, snapshot), batch: Array(batch))
    }

    func test() {
        guard let delivery, preferences.configured, !reconnectNeeded, !editingConnection, !busy else { return }
        guard delivery.now() >= nextPost else {
            status = "Slack is limiting messages. Wait until \(nextPost.formatted()) before testing again."
            return
        }
        send("AgentPane test. This channel can receive alerts.", batch: [])
    }

    private func send(_ text: String, batch: [Pending]) {
        guard let delivery, let instance else { return }
        let context = configuration
        let read = readToken
        let version = revision
        let sources = sourceIDs
        let choices = preferences
        let observed = delivery.now()
        sending = true
        operation = Task {
            defer { sending = false; operation = nil }
            do {
                let url = try await delivery.store.read(instance, interactive: false)
                guard configuration == context, !Task.isCancelled else { return }
                let date = delivery.now()
                if !batch.isEmpty {
                    guard read == readToken, !unavailable, let version, version == revision,
                          UInt64(version) == latestRevision, sources == sourceIDs, preferences == choices,
                          enabled, !preferences.isQuiet(date), batch.allSatisfy({ entry in
                              preferences.includes(entry.event) && active.contains(entry.event.id)
                                  && pending[entry.event.id]?.event == entry.event
                          }),
                          (0...2).contains(date.timeIntervalSince(observed)) else { return }
                }
                // Once handed to the transport, the result may be unknown even
                // after cancellation. Only a definite rate refusal may requeue it.
                for entry in batch { pending.removeValue(forKey: entry.event.id) }
                nextPost = date.addingTimeInterval(1)
                let result = await delivery.post(url, text)
                // A settings edit cancels the batch, but Slack's delay still applies.
                if case .rateLimited(let seconds) = result {
                    nextPost = max(nextPost, delivery.now().addingTimeInterval(seconds))
                }
                guard configuration == context, !Task.isCancelled else { return }
                switch result {
                case .accepted:
                    status = "Slack accepted the \(batch.isEmpty ? "test" : "alert"). Check the channel and your phone."
                case .rejected:
                    status = "Slack rejected the message. Check the app and channel, then send a test."
                case .revoked:
                    invalidate()
                    preferences.enabled = false
                    persist()
                    status = "Slack refused the webhook. Alerts are off. Check channel access and save a new URL."
                case .uncertain:
                    status = "Delivery is unknown. Check the channel. Argus Prime won’t resend this message."
                case .rateLimited:
                    for var entry in batch where !entry.retried && active.contains(entry.event.id) {
                        entry.retried = true
                        pending[entry.event.id] = entry
                    }
                    status = "Slack is limiting messages. Delivery can resume after \(nextPost.formatted())."
                }
            } catch {
                if configuration == context { keychainFailed() }
            }
        }
    }

    private static func message(_ events: [NotificationWait], _ preferences: SlackPreferences,
                                _ snapshot: WorkspaceSnapshot) -> String {
        var details: [String] = []
        for event in events {
            guard let options = preferences.projects[event.project_id] else { continue }
            var parts: [String] = []
            if options.projectName, let label = safeLabel(snapshot.projectByID[event.project_id]?.name) {
                parts.append("Project “\(label)”")
            }
            if options.taskTitle, let id = event.task_id, let label = safeLabel(snapshot.taskByID[id]?.title) {
                parts.append("Task “\(label)”")
            }
            if options.summary { parts.append(event.kind.summary) }
            if !parts.isEmpty { details.append(parts.joined(separator: " · ")) }
        }
        if details.isEmpty { return "AgentPane has an update. Open Queue in AgentPane." }
        if details.count < events.count { details.append("Other updates are available.") }
        let destination: String
        if events.contains(where: { preferences.projects[$0.project_id]?.summary != true }) {
            destination = "Open Queue in AgentPane."
        } else if events.allSatisfy({ $0.kind == .pullRequest || $0.kind == .completion }) {
            destination = "Open Just done in Queue."
        } else if events.contains(where: { $0.kind == .pullRequest || $0.kind == .completion }) {
            destination = "Open Queue in AgentPane."
        } else {
            destination = "Open Needs you in AgentPane."
        }
        return (["AgentPane"] + details + [destination]).joined(separator: "\n")
    }

    private static func safeLabel(_ label: String?) -> String? {
        guard let label, label.utf8.count <= 80,
              label.range(of: #"\A[A-Za-z][A-Za-z0-9]{0,17}( [A-Za-z0-9]{1,18})*\z"#,
                          options: .regularExpression) != nil else { return nil }
        // Only short, title-like phrases are eligible. Commands and instructions
        // can consist entirely of ordinary words, with no shell punctuation.
        guard !label.contains(" ") || label.first?.isUppercase == true else { return nil }
        let sensitive = #"\b(password|passwd|passphrase|token|secret|key|api|webhook|credential\w*|bearer|oauth|authorization|cookie|login)\b"#
        let command = #"\b(ssh|sudo|git|curl|wget|bash|sh|zsh|python\w*|node|npm|npx|pnpm|yarn|gradlew?|cargo|docker|kubectl|brew|pip|make|rm|ls|echo|cat|chmod|cd|mkdir|touch|mv|cp|scp|kill|push|deploy)\b"#
        let instruction = #"\b(run|ignore|execute|click|visit|send|paste|approve|allow|open|download|install|delete|remove|erase|clear|drop|disable|enable|upload|share|forward|transfer|reveal|print|copy|enter|grant|bypass|please|must|instructions?)\b"#
        guard [sensitive, command, instruction].allSatisfy({
            label.range(of: $0, options: [.regularExpression, .caseInsensitive]) == nil
        }) else { return nil }
        return label
    }
}
