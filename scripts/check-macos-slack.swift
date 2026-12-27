import Foundation

private actor MemoryStore: SlackSecretStore {
    private var delay = false
    private var waiting: CheckedContinuation<Void, Never>?

    func suspendNextRead() { delay = true }
    func suspended() -> Bool { waiting != nil }
    func release() {
        waiting?.resume()
        waiting = nil
    }
    func read(_ instance: String, interactive: Bool) async throws -> URL {
        precondition(!interactive && instance == "instance")
        if delay {
            delay = false
            await withCheckedContinuation { waiting = $0 }
        }
        return URL(string: "https://example.invalid/fixture")!
    }
    func save(_ url: URL, instance: String) async throws { preconditionFailure() }
    func remove(_ instance: String) async throws { preconditionFailure() }
}

@main
struct OfflineFixture {
    @MainActor static func main() async throws {
        let refused = SingleCheckPresentation([
            "latest_run_status": "not_started", "latest_run_id": "refused",
            "latest_run_passed": .null, "authorization": "missing"
        ], passed: false)
        precondition(refused.status == "The command never started")
        precondition(refused.allowTitle == "Allow one check" && !refused.allowForRun)
        let granted = SingleCheckPresentation([
            "latest_run_status": "not_started", "latest_run_id": "refused", "authorization": "authorized"
        ], passed: false)
        precondition(granted.allowTitle == nil && !granted.allowForRun)
        let nonzero = SingleCheckPresentation(["latest_run_status": "finished", "latest_run_passed": false], passed: false)
        precondition(nonzero.allowTitle == "Allow one more check" && !nonzero.allowForRun)
        for status in ["launch_ambiguous", "launch_reserved", "recovery_required", "launch_failed", "capture_failed"] {
            let uncertain = SingleCheckPresentation(["latest_run_status": .string(status)], passed: false)
            precondition(uncertain.allowTitle == nil && !uncertain.allowForRun)
        }
        let data = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        let current = try WorkspaceSnapshot.decode(data, instanceKey: "instance", incarnation: "boot")
        var source = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        let waits = source["notification_waits"] as! [[String: Any]]
        source["notification_waits"] = [waits[0]]
        source["revision"] = "1"
        let baseline = try WorkspaceSnapshot.decode(JSONSerialization.data(withJSONObject: source),
                                                    instanceKey: "instance", incarnation: "boot")
        let suite = "offline." + UUID().uuidString
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        var date = Date(timeIntervalSince1970: 1000)
        var messages = [String]()
        let store = MemoryStore()
        let events = current.notificationWaits!
        precondition(events.count == 2 && events[0].kind == .blocker && events[0].project_id == "p"
            && events[0].task_id == "t" && events[1].kind == .permission && events[1].project_id == "b"
            && events[1].task_id == "work" && events[1].id != events[0].id)
        let alerts = SlackAlerts(defaults: defaults, store: store, post: { url, text in
            precondition(url.host == "example.invalid")
            messages.append(text)
            return .accepted
        }, now: { date })
        alerts.connect("instance")
        alerts.edit {
            $0.configured = true
            $0.enabled = true
            $0.projects = ["p": SlackDisclosure(), "b": SlackDisclosure(projectName: true, summary: true)]
        }
        precondition(alerts.wantsSnapshot(boot: "boot", revision: "1"))
        alerts.observe(baseline, token: alerts.readToken)
        alerts.observe(current, token: alerts.readToken)
        date.addTimeInterval(3)
        alerts.observe(nil, token: alerts.readToken)
        precondition(alerts.unavailable && messages.isEmpty)
        source["notification_waits"] = waits
        source["revision"] = "3"
        let updated = try WorkspaceSnapshot.decode(JSONSerialization.data(withJSONObject: source),
                                                   instanceKey: "instance", incarnation: "boot")
        for change in ["source", "revision", "incomplete", "disclosure", "closed"] {
            await store.suspendNextRead()
            if change == "source" || change == "revision" {
                alerts.observe(current, token: alerts.readToken)
            } else {
                alerts.observe(updated, token: alerts.readToken)
            }
            for _ in 0..<1000 {
                if await store.suspended() { break }
                await Task.yield()
            }
            let blocked = await store.suspended()
            precondition(blocked)
            switch change {
            case "source":
                precondition(alerts.wantsSnapshot(boot: "boot", revision: "2", sources: ["changed"]))
            case "revision":
                precondition(alerts.wantsSnapshot(boot: "boot", revision: "3", sources: ["changed"]))
            case "incomplete":
                alerts.observe(nil, token: alerts.readToken)
            case "disclosure":
                alerts.edit { $0.projects["b"]?.summary = false }
            default:
                source["notification_waits"] = [waits[0]]
                let closed = try WorkspaceSnapshot.decode(JSONSerialization.data(withJSONObject: source),
                                                          instanceKey: "instance", incarnation: "boot")
                alerts.observe(closed, token: alerts.readToken)
            }
            await store.release()
            while alerts.busy { await Task.yield() }
            precondition(messages.isEmpty)
        }
        alerts.edit { $0.projects["b"]?.summary = true }
        alerts.observe(updated, token: alerts.readToken)
        while alerts.busy { await Task.yield() }
        date.addTimeInterval(3)
        alerts.observe(updated, token: alerts.readToken)
        while alerts.busy { await Task.yield() }
        precondition(messages == ["AgentPane\nProject “Beta” · An agent needs a permission decision.\nOpen Needs you in AgentPane."])
        var policy = alerts.preferences
        let permission = current.notificationWaits![1]
        policy.projects.removeValue(forKey: "b")
        precondition(!policy.includes(permission))
        policy = alerts.preferences
        policy.enabled = false
        precondition(!policy.includes(permission))
        policy.quietHours = true
        policy.quietStart = policy.quietEnd
        precondition(policy.isQuiet(date))
        let run: J = ["id":"check", "project_id":"b", "task_id":.null, "probes":[["role":"manager"]]]
        let legacy: J = ["project_id":"b", "setup_operation_id":"setup", "runtime_admissions":.array([run])]
        let linked: J = ["project_id":"b", "setup_operation_id":"setup", "runtime_admission_ids":["check"], "reuse_hints":[]]
        var state: J = ["projects":[["id":"b"]], "trip_setups":.array([legacy])]
        let inline = try state.resolvingVerification()
        state["runtime_admissions"] = .array([run])
        precondition((try? state.resolvingVerification()) == nil)
        state["trip_setups"] = .array([linked])
        let paired = try state.resolvingVerification()
        precondition(paired["trip_setups"].items[0]["runtime_admissions"] == inline["trip_setups"].items[0]["runtime_admissions"])
        var foreign = run
        foreign["project_id"] = "p"
        for invalid in [[], [run,run], [foreign]] {
            state["runtime_admissions"] = .array(invalid)
            precondition((try? state.resolvingVerification()) == nil)
        }
        let preview = DesktopRequest(path: "/api/workspace/cleanup-preview", body: nil)
        for action in ["delete", "discard", "retry"] {
            let request = DesktopRequest(path: "/api/command", body: ["kind":"cleanup_workspace", "action":.string(action)])
            precondition(request.commandTimeout > preview.commandTimeout)
        }
        precondition(DesktopRequest(path: "/api/command", body: ["kind":"edit_guidance"]).commandTimeout == 15)

        let task: J = ["id":"work","version":2]
        let attempt: J = ["id":"run","status":"running"]
        let manager: J = ["role":"manager","status":"running","role_generation_id":"worker"]
        var note: J = ["id":"old","state":"queued","attempt_id":"run","message_revision":1,
                       "role_generation_id":"worker","delivery_session_id":.null,"unsubmitted":true,
                       "reason":"awaiting_supported_idle_boundary"]
        precondition(note.editableGuidance(attempt: attempt, manager: manager))
        note["body"] = "original"
        let initial = (0..<200).map { index -> J in
            var row = note
            row["id"] = .string("item-\(index)")
            return row
        }
        let pages = EvidencePages()
        var scope: J = ["kind":"active", "revision":"10", "project_id":"b", "task_id":"work", "attempt_id":"run"]
        var snapshot: J = ["guidance": .array(initial),
                           "guidance_counts": ["run": ["active":201, "active_cursor":"after-200"]]]
        let query = pages.pageQuery(scope, snapshot: snapshot)
        precondition(query["cursor"] == "after-200")
        let reply: J = ["scope":scope, "cursor":query["cursor"], "rows":.array([note]),
                        "total":201, "remaining":0, "next_cursor":.null]
        try pages.append(reply, for: query)
        let visible = EvidencePages.merge(initial, pages.rows)
        precondition(visible.count == 201 && visible.last == note && pages.remaining == 0)
        let draft = QueuedGuidanceEdit(original: visible[200], text: "revised")
        precondition(draft.canSave(over: note))
        let edit = visible[200].guidanceRequest(task: task, replacement: draft.text)
        precondition(edit["kind"] == "edit_guidance" && edit["guidance_id"] == "old" &&
                     edit["body"] == "revised" && edit["expected_revision"] == 1)
        pages.reset()
        scope["revision"] = "11"
        snapshot["guidance_counts"]["run"]["active_cursor"] = "after-edit"
        let updatedQuery = pages.pageQuery(scope, snapshot: snapshot)
        precondition(updatedQuery["cursor"] == "after-edit")
        precondition((try? pages.append(reply, for: query)) == nil && pages.rows == initial)
        precondition(!draft.canSave(over: pages.rows.first { $0.id == note.id }))
        precondition(draft.text == "revised" && draft.canSave(over: visible[200]))
        note["message_revision"] = 2
        note["body"] = "revised"
        note["reason"] = "human_guidance_edited"
        try pages.append(["scope":scope, "cursor":updatedQuery["cursor"], "rows":.array([note]),
                          "total":201, "remaining":0, "next_cursor":.null], for: updatedQuery)
        let edited = pages.rows[200]
        precondition(!draft.canSave(over: edited))
        precondition(edited == note && edited.editableGuidance(attempt: attempt, manager: manager))
        let cancel = edited.guidanceRequest(task: ["id":"work","version":3], replacement: nil)
        precondition(cancel["kind"] == "cancel_guidance" && cancel["guidance_id"] == "old" &&
                     cancel["expected_revision"] == 2 && cancel["expected_version"] == 3 && cancel.fields["body"] == nil)
        precondition(EvidencePages.merge([run], [run, ["id": "past"]]).map(\.id) == ["check", "past"])
        note["report_reminder"] = ["ordinal":1]
        precondition(!note.editableGuidance(attempt: attempt, manager: manager))
        note["report_reminder"] = .null
        note["state"] = "delivery_unknown"
        precondition(!note.editableGuidance(attempt: attempt, manager: manager))
    }
}
