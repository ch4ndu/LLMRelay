import Foundation

@main
struct MacFixtures {
    @MainActor static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        do {
            if arguments == ["background"] {
                try await BackgroundFixture.run()
            } else if arguments == ["trip-roles"] {
                checkTripRoles()
            } else if arguments.count == 2, arguments[0] == "slack", !arguments[1].isEmpty {
                try await OfflineFixture.run(fixtureURL: URL(fileURLWithPath: arguments[1]))
            } else if arguments == ["queue"] {
                queue()
            } else {
                let usage = "Usage: check-macos-fixtures background | trip-roles | slack <fixture.json> | queue\n"
                FileHandle.standardError.write(Data(usage.utf8))
                exit(2)
            }
        } catch {
            let message = "check-macos-fixtures: \(error.localizedDescription)\n"
            FileHandle.standardError.write(Data(message.utf8))
            exit(1)
        }
    }

    @MainActor
    private static func checkTripRoles() {
        let manager: J = ["provider": "codex", "model": "example", "effort": "high", "trip_profile_issue": .null]
        var worker = manager
        worker["effort"] = "medium"
        let cli: J = ["provider": "codex", "executable_version": "1.0", "ready": false,
                      "trip_unavailable_reason": "Explorer unavailable", "manager_terminal_supported": false,
                      "trip_task_access": false, "trip_requires_worktree": true]

        func check(_ profile: J, only selected: String, version: J = "1.0", ordinal: J = 0) -> J {
            var result = profile
            result["ordinal"] = ordinal
            result["plan"] = "unavailable"
            result["trip_roles"] = .array(RunRole.tripOrder.reversed().map { role -> J in
                let eligible = role == selected
                return ["role": .string(role), "executable_version": version,
                        "profile_version": eligible ? "fixture" : .null, "issue": eligible ? .null : "Choose another tool.",
                        "requires_worktree": .bool(role != "manager"), "task_access": .bool(eligible && role == "manager"),
                        "manager_terminal_supported": .bool(eligible && role == "manager")]
            })
            return result
        }

        let first = check(manager, only: "manager"), second = check(worker, only: "explorer", ordinal: 1)
        func matches(_ a: J, _ b: J) -> Bool {
            let preview: J = ["model_calls_required": 0, "checks": [a, b], "installations": [cli]]
            return matchesLocalPreview(preview, [TicketRole(manager).config, TicketRole(worker).config], trip: true)
        }
        precondition(matches(second, first))
        var swapped = first, other = second
        swapped["ordinal"] = 1
        precondition(!matches(swapped, second))
        other["ordinal"] = 0
        precondition(!matches(swapped, other))
        swapped["ordinal"] = "0"
        precondition(!matches(swapped, second))

        let opus: J = ["provider": "claude", "model": "claude-opus-5-6", "effort": "high"]
        var claude = cli
        claude["provider"] = "claude"
        claude["writer_unavailable_reason"] = "Writer unavailable"
        let observed = ProviderObservation(installation: claude, checks: [check(opus, only: "manager")], hash: "fixture")
        precondition(observed.claudeSuggestions(for: "manager").choices == [TicketRole(opus)])
        precondition(observed.claudeSuggestions(for: "explorer").issue == "Choose another tool.")
        precondition(observed.claudeSuggestions(for: "single_agent").issue == "Unavailable · Writer unavailable")

        var refused = observed.checks[0]
        refused["trip_roles"] = .array(refused["trip_roles"].items.map { row in
            guard row["role"] == "manager" else { return row }
            var manager = row
            manager["issue"] = "Sign in through Claude Code."
            manager["task_access"] = false
            return manager
        })
        let setup = ProviderInspections(), standalone = ProviderInspections()
        setup.record(ProviderObservation(installation: claude, checks: [refused], hash: "signed-out"))
        let editor = ClaudeModelLookup(setup: setup, standalone: standalone)
        precondition(editor.suggestions(for: "manager")?.issue == "Sign in through Claude Code.")
        editor.inspections.record(observed)
        let recovered = editor.suggestions(for: "manager")
        precondition(recovered?.choices == [TicketRole(opus)] && recovered?.issue == nil)
        standalone.record(observed)
        setup.invalidateChecks()
        precondition(editor.suggestions(for: "manager") == nil)
        let outside = ClaudeModelLookup(setup: nil, standalone: standalone)
        precondition(outside.suggestions(for: "manager")?.choices == [TicketRole(opus)])

        func inspect(_ checks: [J], tools: [J]? = nil) -> RuntimeInspection {
            RuntimeInspection(preview: ["checks": .array(checks), "installations": .array(tools ?? [cli])])
        }
        let mixed = inspect([second, first])
        checkFreshRetry(mixed, worker: TicketRole(worker).config)
        precondition(mixed.issue(manager, role: "manager", main: true) == nil)
        precondition(mixed.issue(manager, role: "manager", fullAccess: true) == nil)
        precondition(mixed.issue(manager, role: "explorer") == "Choose another tool.")
        precondition(mixed.issue(worker, role: "explorer") == nil)
        precondition(mixed.issue(worker, role: "manager") != nil)
        precondition(mixed.issue(worker, role: "explorer", main: true) != nil)
        precondition(mixed.issue(worker, role: "explorer", fullAccess: true) != nil)
        precondition(mixed.issue(manager, role: "manager", expectedVersion: "2.0") != nil)
        var wrong = manager
        wrong["model"] = "other"
        precondition(mixed.issue(wrong, role: "manager") != nil)
        precondition(inspect([first]).issue(worker, role: "manager") != nil)

        var old = cli
        old["ready"] = true
        old["trip_unavailable_reason"] = .null
        old["trip_supported_versions"] = ["1.0"]
        old["manager_terminal_supported"] = true
        precondition(inspect([manager], tools: [old]).issue(manager, role: "manager") == nil)
        precondition(inspect([manager]).issue(manager, role: "manager") == "Explorer unavailable")
        precondition(inspect([first], tools: [old, old]).issue(manager, role: "manager") != nil)
        for checks in [[first, first], [first, worker], [manager, second]] {
            precondition(inspect(checks, tools: [old]).issue(manager, role: "manager") != nil)
        }
        let rows = first["trip_roles"].items
        var broken = first
        let remaining = Array(rows.dropFirst())
        for value in [J.null, .array(remaining), .array([rows[1]] + remaining)] {
            broken["trip_roles"] = value
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }
        let changes: [(String, J?)] = [("executable_version", "2.0"), ("profile_version", .null),
                                       ("task_access", 1), ("issue", " "), ("issue", nil),
                                       ("requires_worktree", nil), ("manager_terminal_supported", false)]
        guard let index = rows.firstIndex(where: { $0["role"] == "manager" }) else { preconditionFailure() }
        for (key, value) in changes {
            var changed = rows
            var fields = rows[index].fields
            fields[key] = value
            changed[index] = .object(fields)
            broken["trip_roles"] = .array(changed)
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }

        let agy: J = ["provider": "agy", "model": "example", "effort": "high"]
        func agyIssue(_ version: J, installed: J, signIn: J) -> String? {
            let status: J = ["state": "installed", "version": installed, "runtime": "unqualified", "sign_in": signIn]
            let preview: J = ["model_calls_required": 0, "checks": [first, check(agy, only: "explorer", version: version, ordinal: 1)],
                              "installations": [["provider": "agy", "executable_version": version, "ready": false], cli]]
            precondition(matchesLocalPreview(preview, [TicketRole(manager).config, agy], trip: true))
            return RuntimeInspection(preview: preview, agyStatus: status).issue(agy, role: "explorer")
        }
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "cli_available") == nil)
        precondition(agyIssue("1.6.0", installed: "1.6.1", signIn: "cli_available") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "authentication_required") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "unchecked") != nil)
        precondition(agyIssue("1.5.20", installed: "1.5.20", signIn: "cli_available") != nil)
        print("TRIP role inspection checks passed")
    }

    private static func checkFreshRetry(_ inspection: RuntimeInspection, worker: J) {
        var session: J = ["role": "explorer", "provider": worker["provider"], "launch": worker]
        session["launch"]["role"] = "explorer"
        var task: J = ["workspace_mode": "isolated_worktree", "task_access": .null]
        guard let ordinary = TripSessionProbe(retrying: session, task: task) else { preconditionFailure() }
        precondition(ordinary.issue(in: inspection) == nil)
        task["task_access"] = ["state": "active", "grant_id": "fixture"]
        let granted = TripSessionProbe(retrying: session, task: task)
        precondition(granted?.issue(in: inspection)?.contains("usual prompts") == true)
        task["task_access"]["state"] = "blocked"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
        task["task_access"] = .null
        task["workspace_mode"] = "main_checkout"
        task["workflow"] = ["family": "trip", "workspace_mode": "main_checkout"]
        let original = TripSessionProbe(retrying: session, task: task)
        precondition(original?.issue(in: inspection)?.contains("Separate workspace") == true)
        session["launch"]["role"] = "manager"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
    }

    private static func queue() {
        let identity = DesktopIdentity(instanceKey: "local", incarnation: "one")
        let early: J = "2026-12-01T01:00:00Z", middle: J = "2026-12-01T02:00:00Z"
        let late: J = "2026-12-01T03:00:00Z", newest: J = "2026-12-01T04:00:00Z"
        let heartbeat: J = "2026-12-01T09:00:00Z"
        let session: J = ["id": "session", "task_id": "live", "attempt_id": "run", "role_generation_id": "g",
                          "status": "running", "updated_at": heartbeat]
        let original: J = ["kind": "permission_request", "request_id": "z-original", "request_revision": 3,
                           "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run"]
        func ticket(_ id: J, _ priority: J, _ date: J, project: J = "a", accepted: Bool = false,
                    next: J = .null, since: J = .null) -> WorkspaceTicket {
            let progress: J = ["last_meaningful_at": date, "last_meaningful_event": "attempt.attention.changed",
                               "next_target": next, "waiting_since": since,
                               "last_agent_activity_at": heartbeat, "responsible": "agent", "reason_code": "review"]
            let attempt: J = ["id": "run", "human_acceptance_at": accepted ? date : .null]
            let task: J = ["id": id, "title": "Long task title", "project_id": project, "priority": priority,
                           "version": 1, "lifecycle": accepted ? "done" : "running", "active_attempt": attempt,
                           "workflow": ["family": "trip"], "progress": accepted ? .null : progress]
            return WorkspaceTicket(task: task, project: ["id": project], sessions: id == "live" ? [session] : [], action: .null)
        }
        func task(_ ticket: WorkspaceTicket, _ group: QueueGroup = .running) -> QueueEntry {
            QueueEntry(identity: identity, group: group, focus: .task(ticket.id), project: ticket.project,
                       ticket: ticket, item: .null, summary: ticket.status)
        }
        func request(_ id: String, _ date: J, _ ticket: WorkspaceTicket) -> QueueEntry {
            let target: J = ["kind": "permission_request", "request_id": .string(id), "request_revision": 3,
                             "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run"]
            let permission: J = ["id": .string(id), "revision": 3, "created_at": date, "actionable": true,
                                 "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run",
                                 "role_generation_id": "g", "state": "pending", "native_resolution": .null,
                                 "delivery_state": "not_reserved", "deadline_at": id == "z-original" ? newest : heartbeat]
            let item: J = ["id": .string("permission_request:" + id), "target": target, "category": "permission",
                           "action": ["kind": "review_request", "label": "Review request"]]
            return .request(item, identity: identity, project: ticket.project, ticket: ticket, session: session, permission: permission)
        }
        let decision: J = ["subject": ["task_id": "live", "project_id": "a", "attempt_id": "run"],
                           "reason_code": "review", "disposition": "waiting",
                           "primary_blocker": ["code": "review", "owner": "provider", "message": "Awaiting review"]]
        func rows(_ date: J) -> [QueueEntry] {
            let live = ticket("live", -1, date, next: original)
            var rows: [QueueEntry] = [task(ticket("waiting", 0, .null), .waiting), task(ticket("bad", 1, "invalid")),
                task(ticket("b", 0, middle)), task(ticket("0", 0, middle, project: "b")),
                task(ticket("a", 0, middle)), task(ticket("high", 1, middle)), task(ticket("recent", -1, late)),
                task(ticket("accepted", -1, early, accepted: true), .done), .live(live, identity: identity),
                request("z-original", middle, live), request("a-later", late, live)]
            for index in rows.indices {
                if let task = rows[index].ticket?.task { rows[index].progress = QueueProgress(task: task, decisions: [decision]) }
            }
            return rows
        }
        let attention = TaskAttention(state: .null, tickets: [])
        let initial = rows(early)
        let ordered = attention.orderedQueue(initial)
        let updated = attention.orderedQueue(rows(newest))
        let requests = ["request:permission_request:a-later", "request:permission_request:z-original"]
        let expected = ["task:recent", "task:high", "task:a", "task:b", "task:0", "live:live", "task:bad"] +
            requests + ["task:waiting", "task:accepted"]
        precondition(ordered.map(\.id) == expected && attention.orderedQueue(initial.reversed()).map(\.id) == expected)
        precondition(ordered[5].progress?.change == "Attention changed" && ordered[5].progress?.owner == .unknown)
        precondition(ordered[5].progress?.reason == "Awaiting review" && ordered[6].changeDate == nil)
        var assigned = ticket("live", -1, early).task
        assigned["progress"]["responsible_role"] = "code_reviewer"
        precondition(QueueProgress(task: assigned, decisions: [decision]).owner == .code)
        let review: J = ["id": "R1", "kind": "code", "attempt_id": "run", "session_id": "session",
                         "role_generation_id": "g", "delivery_state": "finished", "verdict": "approved"]
        func matchesReview(binding: J = "R1", blocker: J = "R1", kind: J = "code") -> Bool {
            var bound = decision
            bound["ownership"] = ["owner": "provider", "binding": ["review_request_id": binding]]
            bound["primary_blocker"]["evidence"] = ["review_request_id": blocker, "kind": kind]
            return QueueProgress(task: assigned, decisions: [bound]).matchesReviewer(review, task: assigned)
        }
        precondition(matchesReview() && !matchesReview(binding: "R2") && !matchesReview(blocker: "R2") && !matchesReview(kind: "final"))
        assigned["active_attempt"]["progression"]["latest_review"] = ["id": "R2", "kind": "code"]
        precondition(!matchesReview())
        precondition(ordered.last?.progress?.change == "Result accepted" && ordered.last?.changeDate == early.timestampDate)
        var filters = QueueFilters(search: "Long task", workflow: "TRIP", priority: -1, status: .needsYou)
        for result in [ordered, updated] {
            let matches = result.filter(filters.matches)
            precondition(matches.map(\.id) == requests && matches.compactMap(\.requestNumber) == [2, 1])
            precondition(matches.compactMap(\.requestDate) == [late, middle].compactMap(\.timestampDate))
            precondition(matches.allSatisfy { $0.step(at: .distantPast).owner == .you && $0.step(at: .distantFuture).owner == .unknown })
        }
        precondition(updated.first?.id == "live:live" && updated.filter(filters.matches).allSatisfy { $0.changeDate == newest.timestampDate })
        filters.search = "z-original"
        precondition(updated.filter(filters.matches).map(\.focus) == [.request("permission_request:z-original", original)])
        func nextRequests(_ rows: [QueueEntry], _ actions: [J]) -> [String: QueueEntry] {
            let state: J = ["incarnation": "one", "attention": .array(rows.filter(\.isRequest).map(\.item)),
                            "task_actions": .array(actions)]
            return QueueEntry.nextRequests(rows, in: state, identity: identity)
        }
        let permission: J = ["task_id": "live", "item_id": "permission_request:z-original",
                             "item_ids": ["permission_request:z-original", "permission_request:a-later"],
                             "action": ["kind": "review_request", "label": "Review request"]]
        let next = nextRequests(ordered, [permission])
        let owner = ordered[5].ownerRow(next)
        guard let deadline = newest.timestampDate else { preconditionFailure("Missing deadline") }
        let before = owner.step(at: deadline.addingTimeInterval(-1)), expired = owner.step(at: deadline)
        precondition(owner.id == requests[1] && before.owner == .you && before.next == "Review permission")
        precondition(expired.owner == .unknown && expired.reason == "Permission expired" && expired.next != before.next)
        precondition(ordered[7].ownerRow(next).step(at: deadline).owner == .you && ordered[5].id == "live:live")
        let recovery: J = ["kind": "recovery_record", "project_id": "a", "task_id": "live", "attempt_id": "run", "recovery_id": "R2"]
        let held = ticket("live", 0, .null, next: recovery, since: middle)
        func issue(_ id: String, _ target: J) -> QueueEntry {
            let item: J = ["id": .string(id), "target": target, "action": ["kind": "resolve_issue"]]
            let record: J = ["id": target["recovery_id"], "attempt_id": "run", "state": "attention_required"]
            var row = QueueEntry.request(item, identity: identity, project: held.project, ticket: held,
                                         session: .null, permission: .null, recovery: record)
            row.progress = QueueProgress(task: held.task, decisions: [decision])
            return row
        }
        var earlier = recovery
        earlier["recovery_id"] = "R1"
        let holds = [issue("R2", recovery), issue("R1", earlier)]
        precondition(holds.allSatisfy { $0.requestVerified && $0.progress?.waitingSince == middle.timestampDate && $0.changeDate == nil })
        for rows in [holds, Array(holds.reversed())] {
            precondition(attention.orderedQueue(rows).map(\.id) == ["request:R1", "request:R2"])
        }
        let retry = issue("coordinator_deferred:live", ["kind": "task", "project_id": "a", "task_id": "live", "task_version": 1])
        precondition(retry.step(at: deadline).owner == .service)

        let project: J = ["id": "a", "version": 2]
        func pending(_ task: J, _ item: J, _ state: J) -> QueueEntry {
            let ticket = WorkspaceTicket(task: task, project: project, sessions: [], action: item)
            var row = QueueEntry.request(item, identity: identity, project: project, ticket: ticket,
                                         session: .null, permission: .null, evidence: QueueRequestEvidence(state))
            row.progress = QueueProgress(task: task, decisions: state["decisions"].items)
            return row
        }
        let target: J = ["kind": "attempt", "project_id": "a", "task_id": "live", "attempt_id": "run",
                         "phase": "implementation", "plan_hash": "plan", "candidate_hash": .null]
        let approval: J = ["id": "continuation:authorize_additional_explorer:run", "category": "decision", "target": target,
                           "action": ["kind": "review_request", "label": "Review request"]]
        var exploring = ticket("live", 0, early, next: target).task
        exploring["active_attempt"] = ["id": "run", "status": "running", "phase": "implementation",
                                       "plan_hash": "plan", "candidate_hash": .null]
        exploring["progress"]["responsible"] = "agentpane"
        exploring["progress"]["reason_code"] = "workflow.activated_explorer_evidence"
        exploring["progress"]["next_operation"] = "Review request"
        let wait: J = ["subject": decision["subject"], "reason_code": exploring["progress"]["reason_code"], "disposition": "waiting",
                       "primary_blocker": ["owner": "service", "code": exploring["progress"]["reason_code"]]]
        func explorer(attempt: J = "run", version: J = 1, enabled: J = true,
                      operation: J = "authorize_additional_explorer", authorization: J = .null) -> QueueEntry {
            let rescue: J = ["attempt_id": "run", "stage": "rescue", "activated": true, "additional_authorization": authorization]
            let binding: J = ["task_id": "live", "attempt_id": attempt, "expected_task_version": version, "stage": "rescue"]
            let action: J = ["kind": "authorize_additional_explorer", "operation": operation,
                             "enabled": enabled, "owner": "human", "binding": binding]
            return pending(exploring, approval, ["decisions": [wait], "continuation_actions": [action], "trip_explorer": [rescue]])
        }
        let prompt = explorer()
        guard let current = prompt.ticket else { preconditionFailure("Missing Explorer task") }
        var grid = QueueEntry.live(current, identity: identity)
        grid.progress = prompt.progress
        var primary: J = ["task_id": "live", "item_id": approval["id"], "item_ids": [approval["id"]], "action": approval["action"]]
        precondition(prompt.progress?.owner == .service && prompt.step(at: deadline).owner == .you)
        precondition(grid.ownerRow(nextRequests([prompt], [primary])).step(at: deadline).owner == .you && grid.id == "live:live")
        for stale in [explorer(attempt: "other"), explorer(version: 0), explorer(authorization: ["authorized_at": early]),
                      explorer(enabled: false), explorer(operation: "migrate_attempt")] {
            precondition(stale.step(at: deadline).owner == .unknown)
        }

        let notice: J = ["id": "continuation:refresh_and_reconcile:switch", "category": "recovery", "target": target,
                         "action": ["kind": "resolve_issue", "label": "Resolve issue"]]
        func reconcile(_ binding: J, enabled: J = true, owner: J = "human", operation: J = "refresh_and_reconcile") -> J {
            ["kind": "refresh_and_reconcile", "operation": operation, "enabled": enabled, "owner": owner, "binding": binding]
        }
        let switchBinding: J = ["attempt_id": "run", "switch_intent_id": "switch"]
        let switchAction = reconcile(switchBinding)
        let sibling = pending(exploring, notice, ["decisions": [wait], "continuation_actions": [switchAction]])
        primary["item_ids"] = [approval["id"], notice["id"]]
        for rows in [[prompt, sibling], [sibling, prompt]] {
            let resolved = nextRequests(rows, [primary])
            let selected = grid.ownerRow(resolved)
            precondition(selected.focus == .request(approval.id, target) && selected.step(at: deadline).owner == .you)
            precondition(sibling.ownerRow(resolved).focus == .request(notice.id, target) && grid.id == "live:live")
            precondition(sibling.progress?.owner == .service && sibling.ownerRow(resolved).step(at: deadline).owner == .you)
            precondition(sibling.step(at: deadline).next == "Resolve issue" && selected.step(at: deadline).next == "Review request")
        }
        var conflict = primary, wrongID = primary, repeated = primary, malformed = primary, missingID = primary
        conflict["action"] = notice["action"]
        wrongID["item_id"] = notice["id"]
        repeated["item_ids"] = [approval["id"], approval["id"]]
        malformed["action"] = ["kind": "review_request"]
        missingID["item_id"] = .null
        let differentStep: J = ["task_id": "live", "item_id": notice["id"], "item_ids": [notice["id"], approval["id"]],
                                "action": notice["action"]]
        for facts in [[], [primary, primary], [conflict], [wrongID], [repeated], [malformed], [missingID], [differentStep]] {
            let unresolved = nextRequests([sibling, prompt], facts)
            precondition(unresolved.isEmpty && grid.ownerRow(unresolved).step(at: deadline).owner == .unknown)
        }
        precondition(nextRequests([explorer(version: 0), sibling], [primary]).isEmpty)

        var recovering = exploring, control = notice
        recovering["progress"]["next_operation"] = "Resolve issue"
        control["id"] = "continuation:refresh_and_reconcile:control"
        let controlAction = reconcile(["attempt_id": "run", "control_id": "control"])
        func rejection(_ item: J, _ actions: [J]) -> QueueEntry {
            pending(recovering, item, ["decisions": [wait], "continuation_actions": .array(actions)])
        }
        let promoted: J = ["task_id": "live", "item_id": notice["id"], "item_ids": [notice["id"]], "action": notice["action"]]
        let rejected = rejection(notice, [switchAction])
        precondition(rejected.step(at: deadline).owner == .you)
        precondition(nextRequests([rejected], [promoted])["live"]?.step(at: deadline).owner == .you)
        let both: J = ["task_id": "live", "item_id": control["id"], "item_ids": [control["id"], notice["id"]],
                       "action": control["action"]]
        for actions in [[controlAction, switchAction], [switchAction, controlAction]] {
            let controlRow = rejection(control, actions), switchRow = rejection(notice, actions)
            guard let ticket = controlRow.ticket else { preconditionFailure("Missing recovery task") }
            let live = QueueEntry.live(ticket, identity: identity)
            let selected = live.ownerRow(nextRequests([switchRow, controlRow], [both]))
            precondition(controlRow.progress?.owner == .service && controlRow.step(at: deadline).owner == .you)
            precondition(switchRow.step(at: deadline).owner == .you && selected.step(at: deadline).owner == .you)
            precondition(selected.focus == .request(control.id, target) && live.id == "live:live")
        }
        let collision = reconcile(["attempt_id": "run", "control_id": "switch"])
        let disabled = reconcile(switchBinding, enabled: false)
        let invalidActions: [[J]] = [
            [], [controlAction], [switchAction, switchAction], [switchAction, collision], [disabled], [switchAction, disabled],
            [reconcile(switchBinding, owner: "service")], [reconcile(switchBinding, operation: "migrate_attempt")],
            [reconcile(["attempt_id": "run", "switch_intent_id": "other"])],
            [reconcile(["attempt_id": "old", "switch_intent_id": "switch"])],
            [reconcile(["attempt_id": "run", "switch_intent_id": "switch", "control_id": "control"])],
            [reconcile(["attempt_id": "run", "session_id": "switch"])], [reconcile(["attempt_id": "run", "recovery_id": "switch"])]
        ]
        for actions in invalidActions {
            let invalid = rejection(notice, actions)
            precondition(invalid.step(at: deadline).owner == .unknown && nextRequests([invalid], [promoted]).isEmpty)
        }

        let ready: J = ["id": "live", "project_id": "a", "version": 1, "lifecycle": "ready", "attention": "none",
                        "workspace_mode": "main_checkout", "active_attempt": .null, "progress": .null]
        let blocked: J = ["id": "task:live:decision", "category": "blocked", "target": retry.item["target"],
                          "action": ["kind": "resolve_issue"]]
        let binding: J = ["project_id": "a", "task_id": "live", "expected_task_version": 1]
        let blocker: J = ["owner": "human", "code": "scheduler.chat_folder", "state": "pending", "evidence": ["project_id": "a"]]
        let hold: J = ["subject": ["task_id": "live", "project_id": "a"], "observed_revision": ["task_version": 1],
                       "reason_code": "scheduler.chat_folder", "disposition": "waiting", "primary_blocker": blocker,
                       "ownership": ["owner": "human", "state": "ready", "binding": binding]]
        let chat = pending(ready, blocked, ["decisions": [hold]])
        precondition(chat.progress?.date == nil && chat.step(at: deadline).owner == .you)
        precondition(pending(ready, blocked, ["decisions": [hold, hold]]).step(at: deadline).owner == .unknown)
        var staleTask = hold, staleProject = hold, automatic = hold
        staleTask["observed_revision"]["task_version"] = 0
        staleProject["observed_revision"]["project_version"] = 1
        automatic["primary_blocker"]["owner"] = "service"
        for other in [staleTask, staleProject, automatic] {
            precondition(pending(ready, blocked, ["decisions": [other]]).step(at: deadline).owner == .unknown)
        }
        print("Queue fixture passed")
    }
}
