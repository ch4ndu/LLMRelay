import Foundation

struct BackgroundAttention {
    enum DeliveryState: String, Codable { case baseline, attempted, accepted, observed, failed }

    struct Delivery: Codable, Equatable {
        let attention: String
        let episode: String
        let requestID: String
        var state: DeliveryState
        var attempts: Int
        var updated: Date
        var incarnation: String?
        var targetHash: String?
    }

    struct Ledger: Codable {
        var needsBaseline = true
        var entries: [String: Delivery] = [:]
    }

    enum Decision: Equatable {
        case stale, unavailable, truncated, unchanged, save
        case deliver(Delivery)
    }

    private(set) var ledger: Ledger
    private var reconciled = false
    private var boot: String?
    private var revision: UInt64 = 0
    private var inFlight: Delivery?

    init(ledger: Ledger = Ledger()) {
        self.ledger = ledger
        self.ledger.needsBaseline = true
    }

    static func requestID(instanceKey: String, episode: String) -> String {
        "agentpane.\(desktopDigest(instanceKey + ":" + episode))"
    }

    mutating func reconcile(_ requestIDs: Set<String>) {
        // An attempted request absent from both system lists is ambiguous.
        for (key, var entry) in ledger.entries where entry.state == .attempted && requestIDs.contains(entry.requestID) {
            entry.state = .observed
            ledger.entries[key] = entry
        }
        reconciled = true
    }

    @discardableResult
    mutating func gap(afterWorkspaceFailure failure: BackgroundControl.Failure? = nil) -> Bool {
        switch failure {
        case .failed, .timedOut, .disconnected, .tooLarge, .workspaceTooLarge, .incompatible:
            // The preceding attention snapshot still covers this poll.
            return false
        case nil, .unsafeEndpoint, .changed, .protocolRefused, .invalid:
            let changed = !ledger.needsBaseline
            ledger.needsBaseline = true
            return changed
        }
    }

    @discardableResult
    mutating func observe(boot: String) -> Bool {
        guard self.boot != boot else { return false }
        self.boot = boot
        revision = 0
        inFlight = nil
        return gap()
    }

    mutating func accept(boot: String, revision: String) -> Bool {
        guard self.boot == boot, let value = UInt64(revision), String(value) == revision,
              value >= self.revision else { return false }
        self.revision = value
        return true
    }

    mutating func consume(_ snapshot: BackgroundControl.Attention, enabled: Bool, now: Date = Date()) -> Decision {
        observe(boot: snapshot.incarnation)
        if snapshot.state == "unavailable" {
            gap()
            return .unavailable
        }
        guard accept(boot: snapshot.incarnation, revision: snapshot.revision) else { return .stale }
        guard snapshot.state == "complete" else {
            gap()
            return .truncated
        }
        guard inFlight == nil else { return .unchanged }

        let active = Set(snapshot.entries.compactMap(\.episode_key))
        let overflow = ledger.entries.count + active.filter({ ledger.entries[$0] == nil }).count > 512
        if overflow {
            let retained = ledger.entries.values.sorted { $0.updated > $1.updated }
                .filter { !active.contains($0.episode) }.prefix(max(0, 512 - active.count))
            ledger.entries = ledger.entries.filter { active.contains($0.key) }
            for entry in retained { ledger.entries[entry.episode] = entry }
        }
        let quiet = overflow || ledger.needsBaseline || !enabled
        var changed = overflow || ledger.needsBaseline
        ledger.needsBaseline = overflow
        for entry in snapshot.entries {
            guard let episode = entry.episode_key else { continue }
            let previous = ledger.entries[episode]
            if quiet {
                if previous == nil {
                    let id = Self.requestID(instanceKey: snapshot.instance_key, episode: episode)
                    ledger.entries[episode] = Delivery(attention: entry.attention_id, episode: episode, requestID: id,
                                                      state: .baseline, attempts: 0, updated: now)
                    changed = true
                }
                continue
            }
            guard reconciled else { return .unchanged }
            if let previous {
                guard previous.state == .failed, previous.attempts == 1,
                      previous.incarnation == snapshot.incarnation else { continue }
            }
            guard let target = entry.target, let hash = DesktopActivation.fingerprint(target) else { continue }
            let id = Self.requestID(instanceKey: snapshot.instance_key, episode: episode)
            let delivery = Delivery(attention: entry.attention_id, episode: episode, requestID: id,
                                    state: .attempted, attempts: (previous?.attempts ?? 0) + 1, updated: now,
                                    incarnation: snapshot.incarnation, targetHash: hash)
            ledger.entries[episode] = delivery
            inFlight = delivery
            return .deliver(delivery)
        }
        return changed ? .save : .unchanged
    }

    mutating func complete(_ delivery: Delivery, accepted: Bool, now: Date = Date()) -> Bool {
        guard inFlight == delivery, delivery.incarnation == boot else { return false }
        inFlight = nil
        guard var recorded = ledger.entries[delivery.episode], recorded == delivery else { return false }
        recorded.state = accepted ? .accepted : .failed
        recorded.updated = now
        ledger.entries[delivery.episode] = recorded
        return true
    }
}
