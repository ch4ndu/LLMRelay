import Darwin
import Foundation

private final class PendingRead {
    let done = DispatchSemaphore(value: 0)
    var reply: BackgroundControl.Reply?
}

struct BackgroundFixture {
    @MainActor static func run() async throws {
        alarm(30)
        try await Task.detached { try exercise() }.value
        verifyReleaseHold()
        try verifyPermissionRecovery()
        try await verifyBackgroundInstallation()
        print("Background control, attention and installation checks passed")
    }

    private static func exercise() throws {
        let root = "/private/tmp/agentpane-read-\(UUID().uuidString)"
        let key = desktopDigest(root)
        let directory = "/private/tmp/agentpane-\(key.prefix(20))"
        let path = directory + "/control.sock"
        let control = BackgroundControl(root: root, instanceKey: key)
        let boot = UUID().uuidString, next = UUID().uuidString
        let attention = BackgroundControl.Request.attention(incarnation: boot)
        let workspace = BackgroundControl.Request.workspace(incarnation: boot)

        func read(_ request: BackgroundControl.Request, timeout: TimeInterval = 15,
                  serve: () throws -> Void = {}) throws -> BackgroundControl.Reply {
            let pending = PendingRead()
            DispatchQueue.main.async {
                control.read(request, deadline: .now() + timeout) { reply in
                    dispatchPrecondition(condition: .onQueue(.main))
                    pending.reply = reply
                    pending.done.signal()
                }
            }
            try serve()
            precondition(pending.done.wait(timeout: .now() + 3) == .success)
            guard let reply = pending.reply else { preconditionFailure() }
            return reply
        }

        precondition(mkdir(directory, 0o700) == 0)
        defer { rmdir(directory) }
        guard case .missing = try read(.status) else { preconditionFailure() }
        precondition(mkdir(root, 0o700) == 0)
        defer { rmdir(root) }
        let listener = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        precondition(listener >= 0)
        defer { Darwin.close(listener) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        withUnsafeMutableBytes(of: &address.sun_path) { target in
            path.utf8CString.withUnsafeBytes { target.copyBytes(from: $0) }
        }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        precondition(bound == 0)
        defer { unlink(path) }
        precondition(chmod(path, 0o600) == 0)
        guard case .refused = try read(.status) else { preconditionFailure() }
        precondition(Darwin.listen(listener, 2) == 0)

        var peer: Int32 = -1
        var connections = 0, operations = [String]()
        func drop() {
            if peer >= 0 { Darwin.close(peer) }
            peer = -1
        }
        defer { drop() }
        func expect(_ kind: String, _ response: String = "") throws {
            if kind == "hello" {
                drop()
                peer = Darwin.accept(listener, nil, nil)
                precondition(peer >= 0)
                connections += 1
            }
            var byte: UInt8 = 0, request = Data()
            while Darwin.recv(peer, &byte, 1, 0) == 1, byte != 10 {
                request.append(byte)
                precondition(request.count <= 512)
            }
            precondition(byte == 10)
            let message = try JSONDecoder().decode(J.self, from: request)
            if kind == "hello" {
                precondition(message == ["kind": "hello", "generation": 6, "client_kind": "human_cli",
                                         "required_features": ["control_requests_v1", "single_agent_presets_v1", "native_companion_v1"]])
            } else {
                precondition(message == ["kind": .string(kind)])
            }
            operations.append(kind)
            if !response.isEmpty {
                let handle = FileHandle(fileDescriptor: peer, closeOnDealloc: false)
                let bytes = Data(response.utf8)
                if let split = bytes.firstIndex(of: 0xe2) {
                    try handle.write(contentsOf: bytes[...split])
                    try handle.write(contentsOf: bytes[(split + 1)...])
                } else {
                    try handle.write(contentsOf: bytes)
                }
            }
        }

        let hello = #"{"ok":true,"descriptor":{"generation":6,"instance_id":"fixture","server_version":"1","supported_features":["control_requests_v1","single_agent_presets_v1","native_companion_v1"]}}"# + "\n"
        func result(_ json: String) -> String { #"{"ok":true,"result":\#(json),"error":null}"# + "\n" }
        func status(_ id: String, draining: Bool = false) -> String {
            result(#"{"instance":{"instance_id":"fixture","boot_id":"\#(id)","data_dir":"\#(root)","control_socket":"\#(path)"},"coordinator":{"draining":\#(draining)}}"#)
        }
        let identity = #""instance_key":"\#(key)","incarnation":"\#(boot)","revision":"7""#
        let snapshot = result(#"{\#(identity),"projects":[],"tasks":[],"attention":[],"sessions":[]}"#)
        let empty = result(#"{\#(identity),"count":0,"state":"complete","entries":[]}"#)
        let digest = desktopDigest("first target")
        let observed = #"{\#(identity),"count":0,"state":"complete","entries":[],"target_observation":"\#(digest)"}"#
        let episode = "v1:" + String(repeating: "a", count: 64)
        func padded(_ size: Int) -> String {
            let body = #"{\#(identity),"count":1,"state":"complete","entries":[{"attention_id":"item…","category":"decision","episode_key":"\#(episode)","target":{"kind":"diagnostics"}}]"#
            return result(body + String(repeating: " ", count: size - body.utf8.count - 1) + "}")
        }

        func freshStatus(_ id: String, draining: Bool = false) throws {
            try expect("hello", hello)
            try expect("status", status(id, draining: draining))
        }
        let initial = try read(.status) { try freshStatus(boot) }
        guard case .status(let first) = initial, first.incarnation == boot, !first.draining else { preconditionFailure() }
        guard case .attention(let baseline) = try read(attention, serve: { try expect("attention_snapshot", empty) }),
              case .status = try read(.status, serve: { try expect("status", status(boot)) }),
              case .attention(let repeated) = try read(attention, serve: { try expect("attention_snapshot", result(observed)) }),
              case .workspace(let loaded) = try read(workspace, serve: { try expect("desktop_workspace", snapshot) })
        else { preconditionFailure() }
        precondition(connections == 1 && operations == [
            "hello", "status", "attention_snapshot", "status", "attention_snapshot", "desktop_workspace"
        ])

        var alerts = BackgroundAttention()
        alerts.observe(boot: first.incarnation)
        alerts.reconcile([])
        precondition(alerts.consume(baseline, enabled: true) == .save)
        precondition(alerts.consume(repeated, enabled: true) == .unchanged)
        try verifyTargetObservation(baseline, repeated, payload: observed)
        precondition(alerts.accept(boot: loaded.incarnation, revision: loaded.revision))
        drop()
        let recovered = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(128 * 1024))
        }
        guard case .attention(let current) = recovered, current.entries.first?.episode_key == episode,
              current.incarnation == boot, current.revision == baseline.revision, connections == 2,
              case .deliver(let delivery) = alerts.consume(current, enabled: true),
              delivery.episode == episode, delivery.incarnation == boot, delivery.attempts == 1,
              delivery.state == .attempted, alerts.ledger.entries[episode] == delivery else { preconditionFailure() }
        drop()
        let refreshed = try read(.status) { try freshStatus(boot) }
        guard case .status(let again) = refreshed, again == first,
              connections == 3, operations.count == 11 else { preconditionFailure() }
        precondition(!alerts.observe(boot: again.incarnation))
        drop()
        let changed = try read(workspace) { try freshStatus(next) }
        guard case .status(let new) = changed, new.incarnation == next, !new.draining else { preconditionFailure() }
        try verifyEpisodes(alerts, first: delivery, current: current, nextBoot: new.incarnation)
        drop()
        let stopping = try read(.attention(incarnation: next)) {
            try freshStatus(next, draining: true)
        }
        guard case .status(let draining) = stopping, draining.draining else { preconditionFailure() }
        let oversized = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(128 * 1024 + 1))
        }
        guard case .failure(.tooLarge) = oversized else { preconditionFailure() }
        let denied = try read(.status) { try expect("hello", #"{"ok":false,"protocol_error":{"reason":"refused"}}"# + "\n") }
        guard case .failure(.protocolRefused) = denied else { preconditionFailure() }

        var workspaceAlerts = BackgroundAttention()
        workspaceAlerts.reconcile([])
        let good = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(512))
        }
        guard case .attention(let before) = good else { preconditionFailure() }
        precondition(workspaceAlerts.consume(before, enabled: true) == .save)
        let refusals: [(String, BackgroundControl.Failure, String)] = [
            ("snapshot unavailable", .failed, "c"),
            ("This workspace is too large to load. Open Diagnostics and check the service data size.", .workspaceTooLarge, "d"),
            ("malformed control request", .incompatible, "e")
        ]
        for (message, expected, digit) in refusals {
            let failedWorkspace = try read(workspace) {
                try expect("desktop_workspace", #"{"ok":false,"result":null,"error":"\#(message)"}"# + "\n")
            }
            guard case .failure(let failure) = failedWorkspace, failure == expected else { preconditionFailure() }
            switch (failure, failure.problem) {
            case (.failed, _): break
            case (.workspaceTooLarge, .tooLarge), (.incompatible, .incompatible):
                precondition(!failure.problem.invalidatesStatus)
            default: preconditionFailure()
            }
            precondition(!workspaceAlerts.gap(afterWorkspaceFailure: failure))
            let newEpisode = "v1:" + String(repeating: digit, count: 64)
            let following = try read(attention) {
                try freshStatus(boot)
                try expect("attention_snapshot", padded(512).replacingOccurrences(of: episode, with: newEpisode))
            }
            guard case .attention(let after) = following, after.incarnation == before.incarnation,
                  after.revision == before.revision, case .deliver(let eligible) = workspaceAlerts.consume(after, enabled: true),
                  eligible.episode == newEpisode else { preconditionFailure() }
            precondition(workspaceAlerts.ledger.entries[episode]?.state == .baseline)
            precondition(workspaceAlerts.complete(eligible, accepted: true))
        }
        let wrongWorkspace = try read(workspace) {
            try expect("desktop_workspace", snapshot.replacingOccurrences(of: boot, with: next))
        }
        guard case .failure(let mismatch) = wrongWorkspace, case .changed = mismatch else { preconditionFailure() }
        precondition(workspaceAlerts.gap(afterWorkspaceFailure: mismatch))
        precondition(workspaceAlerts.ledger.needsBaseline)

        let wrong = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", empty.replacingOccurrences(of: boot, with: next))
        }
        guard case .failure(.changed) = wrong else { preconditionFailure() }
        let reopened = try read(.status) { try freshStatus(boot) }
        guard case .status = reopened else { preconditionFailure() }
        let partial = try read(attention) {
            try expect("attention_snapshot", "{\"ok\":")
            drop()
        }
        guard case .failure(.invalid) = partial else { preconditionFailure() }
        let timeout = try read(.status, timeout: 1) {
            try expect("hello", hello)
            try expect("status")
        }
        guard case .failure(.timedOut) = timeout else { preconditionFailure() }

        DispatchQueue.main.async {
            control.read(.status) { _ in preconditionFailure("Cancelled callback") }
            control.read(attention) { _ in preconditionFailure("Cancelled queued read") }
        }
        try expect("hello", hello)
        try expect("status")
        DispatchQueue.main.async { control.cancel() }
        var closed = pollfd(fd: peer, events: Int16(POLLIN), revents: 0)
        var byte: UInt8 = 0
        precondition(Darwin.poll(&closed, 1, 1500) == 1 && Darwin.recv(peer, &byte, 1, 0) == 0)
        let replacement = try read(.status) { try freshStatus(next) }
        guard case .status(let renewed) = replacement, renewed.incarnation == next else { preconditionFailure() }
        precondition(connections == 16 && operations.count == 47)
        guard case .failure(.invalid) = try read(.workspace(incarnation: next), serve: {
            try expect("desktop_workspace", #"{"ok":false,"error":"malformed control request"}"# + "\n")
        }) else { preconditionFailure() }
        precondition(chmod(path, 0o666) == 0)
        guard case .failure(.unsafeEndpoint) = try read(.status) else { preconditionFailure() }
        precondition(chmod(path, 0o600) == 0)
        let previous = directory + "/previous"
        precondition(rename(root, previous) == 0)
        defer { rmdir(previous) }
        precondition(mkdir(root, 0o700) == 0)
        guard case .failure(.changed) = try read(.status) else { preconditionFailure() }
        var pending = pollfd(fd: listener, events: Int16(POLLIN), revents: 0)
        precondition(Darwin.poll(&pending, 1, 0) == 0)
    }

    private static func verifyTargetObservation(_ baseline: BackgroundControl.Attention,
                                                _ repeated: BackgroundControl.Attention, payload: String) throws {
        var body = try JSONDecoder().decode(J.self, from: Data(payload.utf8))
        let digest = body["target_observation"]
        precondition(baseline.revision == repeated.revision && repeated.target_observation == digest.text)
        let missing = TargetObservation(digest: baseline.target_observation)
        let first = TargetObservation(digest: repeated.target_observation)
        let next = desktopDigest("second target")
        let second = TargetObservation(digest: next)
        var displayed: J = ["revision": .string(baseline.revision)]
        precondition(displayed.validTargetNotices && !missing.needsRefresh(in: displayed))
        precondition(first.needsRefresh(in: displayed))
        displayed["target_observation"] = digest
        precondition(displayed.validTargetNotices && !first.needsRefresh(in: displayed))
        precondition(second.needsRefresh(in: displayed) && missing.needsRefresh(in: displayed))
        displayed["target_observation"] = .string(next)
        precondition(!second.needsRefresh(in: displayed) && first.needsRefresh(in: displayed))
        for invalid in [J.null, .string("v1:" + digest.text), .string(digest.text.uppercased())] {
            displayed["target_observation"] = invalid
            precondition(!displayed.validTargetNotices)
            body["target_observation"] = invalid
            let bytes = try JSONEncoder().encode(body)
            precondition((try? JSONDecoder().decode(BackgroundControl.Attention.self, from: bytes)) == nil)
        }
    }

    private static func verifyPermissionRecovery() throws {
        let identity = DesktopIdentity(instanceKey: desktopDigest("fixture"), incarnation: UUID().uuidString)
        let command = DesktopRequest(path: "/api/command", body: ["kind": "decide_permission", "operation_id": "op",
            "request_id": "a", "expected_revision": 1, "decision": "deny", "reason": "private"])
        let client = NativeClient(identity: identity) { _, _ in preconditionFailure() }
        let conflict: J = ["error": "refused", "operation_id": "op", "outcome_unknown": false]
        let cases: [(J, J, Bool)] = [(409, conflict, true), (422, ["error": "invalid"], true), (422, conflict, false),
            (409, ["error": "refused", "operation_id": "op"], false), (409, ["error": "refused"], false)]
        for (status, body, refused) in cases {
            let reply: J = ["status": status, "body": body, "instance_key": .string(identity.instanceKey),
                            "incarnation": .string(identity.incarnation)]
            do {
                _ = try client.decode(JSONEncoder().encode(reply), for: command)
                preconditionFailure()
            } catch DesktopError.refused(false) { precondition(refused) }
            catch DesktopError.uncertain { precondition(!refused) }
        }
        var session: J = ["id": "s", "role": "manager", "role_generation_id": "g", "task_id": "t", "attempt_id": "x",
            "provider": "codex", "launch": ["cwd": "/work", "provider": "codex"], "native_session_id": "n",
            "status": "running", "generation_status": "running", "has_newer_generation": false, "transcript_epoch": "e",
            "permission_coverage": ["transcript_epoch": "e", "actionable_count": 1, "pending_delivery_count": 0, "unverified_ids": []]]
        let row: J = ["id": "a", "session_id": "s", "task_id": "t", "project_id": "p", "attempt_id": "x",
            "role_generation_id": "g", "native_session_id": "n", "actor": "manager", "provider": "codex", "tool_name": "tool",
            "revision": 1, "deadline_at": "2099-01-01T00:00:00Z", "native_resolution": .null, "state": "pending",
            "actionable": true, "delivery_state": "not_reserved"]
        let task: J = ["id": "t", "project_id": "p", "active_attempt": ["id": "x"], "version": 1]
        var state: J = ["projects": [["id": "p", "repository_path": "/work"]], "tasks": [task], "revision": "7",
            "incarnation": .string(identity.incarnation), "active_sessions": [session], "permission_requests": [row]]
        let saved = try SavedMutation(identity: identity, revision: "7", projectID: "", taskID: "", request: command,
                                      title: "private", detail: "private", snapshot: state)
        let bytes = try JSONEncoder().encode(saved)
        let decoded = try JSONDecoder().decode(SavedMutation.self, from: bytes)
        precondition(decoded == saved && decoded.request == nil && decoded.permissionInspection?.request == "a")
        var record = try JSONDecoder().decode(J.self, from: bytes).fields
        let legacy = try JSONEncoder().encode(record.filter { $0.key != "ticketReview" })
        guard try JSONDecoder().decode(SavedMutation.self, from: legacy).permissionInspection == nil else { preconditionFailure() }
        record["paneGeneration"] = "other"
        precondition((try? JSONDecoder().decode(SavedMutation.self, from: JSONEncoder().encode(record))) == nil)
        session["permission_coverage"]["pending_delivery_count"] = 201
        state["active_sessions"] = [session]
        precondition(PermissionCoverage(session: session, in: state)?.outstanding == .multiple)
        session["transcript_epoch"] = "new"
        state["active_sessions"] = [session]
        precondition(state.permissionOwner(row) == nil)
        let first: J = ["id": "a", "target": ["project_id": "p", "task_id": "t", "request_id": "a"]]
        let second: J = ["id": "b", "target": ["project_id": "p", "task_id": "t", "request_id": "b"]]
        state["attention"] = [first, second]
        let index = WorkspaceIndex(state)
        precondition(index.attentionCounts["p"] == 2)
        let marker = AwayMarker(index.tickets, date: Date())
        state["attention"] = [second, first]
        precondition(marker.changes(WorkspaceIndex(state).tickets).isEmpty)
        state["attention"] = [second]
        precondition(marker.changes(WorkspaceIndex(state).tickets).count == 1)
    }

    private static func verifyReleaseHold() {
        let scope: J = ["project_id": "project", "task_id": "task", "attempt_id": "attempt", "task_version": 3]
        let key = J.string(desktopDigest("fixture"))
        let base = J.string(String(repeating: "a", count: 40)), head = J.string(String(repeating: "b", count: 40))
        let tree = J.string(String(repeating: "c", count: 40))
        let source: J = [
            "task_id": "task", "attempt_id": "attempt", "task_version": 3, "workspace_id": "workspace",
            "workspace_generation": key, "branch": .string("agentpane/task-" + String(desktopDigest("task").prefix(20))),
            "branch_generation": "generation", "base": base, "head": head, "round_id": "round", "snapshot_id": "snapshot",
            "candidate_hash": key, "accepted_snapshot_id": .null, "review": ["request_id": "review", "verdict": "request_changes"],
            "cleared": true, "prior_hold": "needs_input"
        ]
        let target: J = ["registration": key, "branch": "main", "local": base, "remote": .null]
        let point: J = ["source": source, "target": target, "method": "merge", "git_hash": key, "configuration_hash": key,
                        "selected_input_hash": .null, "checks": [], "combined_tree": tree]
        let comparison: J = ["target_changes": [], "task_changes": [], "affected_inputs": [],
                             "original": [["parent": base, "commit": head, "tree": tree, "changes": []]],
                             "combined": ["clean": ["tree": tree, "changes": []]]]
        let report: J = [
            "target": scope, "stage": "held", "reason": .null, "actions": [["action": "release_hold", "blocked": .null]],
            "live_blocked": .null, "active_operation_id": .null, "proposal_id": .string(UUID().uuidString.lowercased()),
            "approval_id": .null, "observed": .null, "checkpoint": point, "commands": [], "selected_input": .null,
            "comparison": comparison, "evidence": .null, "quote": .null, "changed_scope": true, "replay_options": [],
            "replacement": .null, "inspection": .null
        ]
        let offer: J = ["kind": "target_review", "authorization": key, "report": report, "receipt": .null]
        var view = offer
        let command = view.targetReviewCommand(["action": "release_hold"])
        precondition(view.matchesTargetReviewView(scope.targetReviewQuery()) && view.permitsTargetReview(command))
        precondition(view["report"].rejectedOnOriginalTarget)
        precondition(!view.targetReviewCommand(["action": "release_hold", "live": false]).validTargetReviewCommand)
        view["report"]["checkpoint"]["target"]["local"] = head
        precondition(!view.matchesTargetReviewView(scope.targetReviewQuery()))
        view["report"] = report
        view["report"]["checkpoint"]["selected_input_hash"] = key
        precondition(!view.matchesTargetReviewView(scope.targetReviewQuery()))
        view["report"] = report
        view["receipt"] = ["request": command, "state": "refused", "reason": "refresh_comparison"]
        precondition(view.matchesTargetReviewView(command) && !view.permitsTargetReview(command))
        view["receipt"] = ["request": command, "state": "applied", "reason": .null]
        precondition(!view.matchesTargetReviewView(command))
        view["report"]["actions"] = [["action": "release_hold", "blocked": "check_status"]]
        precondition(view.matchesTargetReviewView(command))
        view["report"]["actions"] = [["action": "hold", "blocked": .null]]
        precondition(view.matchesTargetReviewView(command))
        precondition(view.matchesTargetReviewView(scope.targetReviewQuery(lookup: command["operation_id"])))
        view["report"]["proposal_id"] = .string(UUID().uuidString.lowercased())
        precondition(!view.matchesAppliedTargetReview(command))

        let approved: J = ["request_id": "review", "verdict": "approved"]
        for review in [approved, .null] {
            var current = offer
            current["report"]["checkpoint"]["source"]["review"] = review
            precondition(!current.matchesTargetReviewView(scope.targetReviewQuery()))
            current["report"]["checkpoint"]["source"]["cleared"] = false
            if review == approved {
                current["report"]["checkpoint"]["source"]["prior_hold"] = .null
                current["report"]["changed_scope"] = false
            }
            let release = current.targetReviewCommand(["action": "release_hold"])
            precondition(current.matchesTargetReviewView(scope.targetReviewQuery()) && current.permitsTargetReview(release))
            precondition(!current["report"].rejectedOnOriginalTarget)
            current["report"]["actions"] = [["action": "hold", "blocked": .null]]
            precondition(!current.permitsTargetReview(release))
            if review == approved { current["report"]["stage"] = "idle" }
            current["receipt"] = ["request": release, "state": "applied", "reason": .null]
            precondition(current.matchesTargetReviewView(release))
            precondition(current.matchesTargetReviewView(scope.targetReviewQuery(lookup: release["operation_id"])))
            precondition(!current.matchesTargetReviewView(scope.targetReviewQuery(lookup: release["proposal_id"])))
            precondition(current.matchesAppliedTargetReview(release))
        }
    }

    private static func verifyEpisodes(_ pending: BackgroundAttention, first: BackgroundAttention.Delivery,
                                       current: BackgroundControl.Attention, nextBoot: String) throws {
        let secondKey = "v1:" + String(repeating: "b", count: 64)
        let second = BackgroundControl.Attention.Entry(attention_id: "second", category: "decision",
                                                       episode_key: secondKey, target: ["kind": "diagnostics"])
        let pair = BackgroundControl.Attention(instance_key: current.instance_key, incarnation: current.incarnation,
                                               revision: current.revision, count: 2, state: "complete",
                                               entries: current.entries + [second])
        var active = pending
        precondition(active.consume(pair, enabled: true) == .unchanged)
        var stalled = pending
        guard case .deliver(let later) = stalled.consume(pair, enabled: true, now: first.updated.addingTimeInterval(30)),
              later.episode == secondKey, !stalled.complete(first, accepted: true),
              stalled.complete(later, accepted: true) else { preconditionFailure() }
        precondition(stalled.consume(pair, enabled: true) == .unchanged)
        precondition(active.ledger.entries[secondKey] == nil)
        precondition(active.complete(first, accepted: true))
        precondition(active.ledger.entries[first.episode]?.state == .accepted)
        try verifyHistory(active, current: current)
        verifyGap(active, pair: pair, secondKey: secondKey)

        guard case .deliver(let attempt) = active.consume(pair, enabled: true),
              attempt.episode == secondKey, attempt.attempts == 1 else { preconditionFailure() }
        precondition(active.complete(attempt, accepted: false))
        precondition(active.ledger.entries[secondKey]?.state == .failed)
        guard case .deliver(let retry) = active.consume(pair, enabled: true),
              retry.requestID == attempt.requestID, retry.attempts == 2 else { preconditionFailure() }
        precondition(!active.complete(attempt, accepted: true))
        precondition(active.complete(retry, accepted: false))
        precondition(active.ledger.entries[secondKey]?.state == .failed && active.ledger.entries[secondKey]?.attempts == 2)
        precondition(active.consume(pair, enabled: true) == .unchanged)

        // Restart with the first attempt saved and its outcome unknown.
        var restored = BackgroundAttention(ledger: pending.ledger)
        precondition(restored.consume(current, enabled: true) == .save)
        precondition(restored.consume(pair, enabled: true) == .unchanged)
        restored.reconcile([])
        precondition(restored.consume(current, enabled: true) == .unchanged)
        precondition(restored.ledger.entries[first.episode] == first)
        guard case .deliver(let delayed) = restored.consume(pair, enabled: true),
              delayed.episode == secondKey else { preconditionFailure() }
        precondition(restored.observe(boot: nextBoot))
        precondition(!restored.complete(delayed, accepted: true))
        precondition(restored.ledger.entries[secondKey] == delayed)
        precondition(!restored.accept(boot: current.incarnation, revision: "9"))
        precondition(restored.accept(boot: nextBoot, revision: "1"))
    }

    private static func verifyHistory(_ afterFirst: BackgroundAttention, current: BackgroundControl.Attention) throws {
        var alerts = afterFirst
        let now = Date()
        func episode(_ index: Int) -> String { String(format: "v1:%064x", UInt32(index)) }
        func snapshot(_ index: Int) -> BackgroundControl.Attention {
            let entry = BackgroundControl.Attention.Entry(attention_id: "item-\(index)", category: "decision",
                                                          episode_key: episode(index), target: ["kind": "diagnostics"])
            return BackgroundControl.Attention(instance_key: current.instance_key, incarnation: current.incarnation,
                                                revision: current.revision, count: 2, state: "complete",
                                                entries: [entry] + current.entries)
        }

        for index in 1...1024 {
            let next = snapshot(index)
            guard case .deliver(let attempt) = alerts.consume(next, enabled: true, now: now),
                  attempt.episode == next.entries.first?.episode_key,
                  attempt.attempts == 1 else { preconditionFailure() }
            precondition(alerts.ledger.entries.count == min(512, index + 1))
            if index == 511 {
                // Restart with a full ledger before the last attempt's callback.
                let data = try JSONEncoder().encode(alerts.ledger)
                let saved = try JSONDecoder().decode(BackgroundAttention.Ledger.self, from: data)
                alerts = BackgroundAttention(ledger: saved)
                precondition(alerts.consume(next, enabled: true) == .save)
                precondition(alerts.consume(snapshot(index + 1), enabled: true) == .unchanged)
                precondition(alerts.ledger.entries.count == 512)
                alerts.reconcile([])
            } else {
                precondition(alerts.complete(attempt, accepted: true, now: now))
            }
            if index == 512 { precondition(alerts.ledger.entries[episode(1)] == nil) }
            precondition(alerts.consume(next, enabled: true) == .unchanged)
        }
        precondition(alerts.ledger.entries[episode(511)]?.state == .attempted)
        precondition(alerts.gap())
        let resumed = snapshot(1025)
        precondition(alerts.consume(resumed, enabled: true) == .save)
        precondition(alerts.ledger.entries[episode(1025)]?.state == .baseline)
        precondition(alerts.ledger.entries.count == 512 && !alerts.ledger.needsBaseline)
        precondition(alerts.consume(resumed, enabled: true) == .unchanged)
    }

    private static func verifyGap(_ afterFirst: BackgroundAttention, pair: BackgroundControl.Attention, secondKey: String) {
        var interrupted = afterFirst
        precondition(interrupted.gap())
        precondition(interrupted.consume(pair, enabled: true) == .save)
        precondition(interrupted.ledger.entries[secondKey]?.state == .baseline)
        interrupted = afterFirst
        precondition(interrupted.accept(boot: pair.incarnation, revision: "8"))
        let unavailable = BackgroundControl.Attention(instance_key: pair.instance_key, incarnation: pair.incarnation,
                                                      revision: "0", count: 0, state: "unavailable", entries: [])
        precondition(interrupted.consume(unavailable, enabled: true) == .unavailable)
        precondition(interrupted.consume(pair, enabled: true) == .stale)
        precondition(!interrupted.ledger.needsBaseline)
        let recovered = BackgroundControl.Attention(instance_key: pair.instance_key, incarnation: pair.incarnation,
                                                    revision: "8", count: 2, state: "complete", entries: pair.entries)
        precondition(interrupted.consume(recovered, enabled: nil) == .unchanged)
        precondition(interrupted.ledger.entries[secondKey] == nil)
        guard case .deliver(let attempt) = interrupted.consume(recovered, enabled: true),
              attempt.episode == secondKey, interrupted.complete(attempt, accepted: true) else { preconditionFailure() }
        precondition(interrupted.consume(recovered, enabled: true) == .unchanged)
        precondition(!interrupted.ledger.needsBaseline)
    }
}
