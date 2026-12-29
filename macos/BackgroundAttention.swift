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
            interrupt()
            let changed = !ledger.needsBaseline
            ledger.needsBaseline = true
            return changed
        }
    }

    mutating func interrupt() {
        inFlight = nil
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

    // nil means the latest system authorization check hasn't returned yet.
    mutating func consume(_ snapshot: BackgroundControl.Attention, enabled: Bool?, now: Date = Date()) -> Decision {
        observe(boot: snapshot.incarnation)
        if snapshot.state == "unavailable" {
            interrupt()
            return .unavailable
        }
        guard accept(boot: snapshot.incarnation, revision: snapshot.revision) else { return .stale }
        guard snapshot.state == "complete" else {
            interrupt()
            return .truncated
        }
        if let inFlight, now.timeIntervalSince(inFlight.updated) >= 30 { interrupt() }
        guard let enabled else { return .unchanged }
        if !enabled { interrupt() }
        guard inFlight == nil else { return .unchanged }

        let quiet = ledger.needsBaseline || !enabled
        var changed = ledger.needsBaseline
        ledger.needsBaseline = false
        for entry in snapshot.entries {
            guard let episode = entry.episode_key else { continue }
            let previous = ledger.entries[episode]
            if quiet {
                if var previous, previous.state == .failed {
                    previous.state = .baseline
                    record(previous, in: snapshot)
                    changed = true
                } else if previous == nil {
                    let id = Self.requestID(instanceKey: snapshot.instance_key, episode: episode)
                    let baseline = Delivery(attention: entry.attention_id, episode: episode, requestID: id,
                                            state: .baseline, attempts: 0, updated: now)
                    record(baseline, in: snapshot)
                    changed = true
                }
                continue
            }
            guard reconciled else { return .unchanged }
            guard let target = entry.target, let hash = DesktopActivation.fingerprint(target) else { continue }
            if let previous {
                guard previous.state == .failed, previous.attempts == 1,
                      previous.attention == entry.attention_id, previous.targetHash == hash,
                      previous.incarnation == snapshot.incarnation else { continue }
            }
            let id = Self.requestID(instanceKey: snapshot.instance_key, episode: episode)
            let delivery = Delivery(attention: entry.attention_id, episode: episode, requestID: id,
                                    state: .attempted, attempts: (previous?.attempts ?? 0) + 1, updated: now,
                                    incarnation: snapshot.incarnation, targetHash: hash)
            record(delivery, in: snapshot)
            inFlight = delivery
            return .deliver(delivery)
        }
        return changed ? .save : .unchanged
    }

    private mutating func record(_ delivery: Delivery, in snapshot: BackgroundControl.Attention) {
        if ledger.entries.count == 512, ledger.entries[delivery.episode] == nil {
            // A complete snapshot has at most 100 entries, so a full ledger always has inactive history.
            let active = Set(snapshot.entries.compactMap(\.episode_key))
            let oldest = ledger.entries.lazy.filter { !active.contains($0.key) }.min { lhs, rhs in
                let leftPending = lhs.value.state == .attempted
                let rightPending = rhs.value.state == .attempted
                if leftPending != rightPending { return !leftPending }
                return (lhs.value.updated, lhs.key) < (rhs.value.updated, rhs.key)
            }
            if let oldest { ledger.entries.removeValue(forKey: oldest.key) }
        }
        ledger.entries[delivery.episode] = delivery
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
