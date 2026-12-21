import Foundation

@MainActor
func nextCheckoutPreparation(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
    let checkout = TaskCheckoutPreparation(scope: scope)
    // A queued or running check needs only the state snapshot. Avoid polling the CLIs while waiting.
    if let step = try checkout.next() { return step }
    let profiles = RunRole.tripOrder.compactMap { scope.roles[$0]?.config }
    let preview = try await RuntimeInspection.inspect(profiles, model: model)
    try Task.checkCancellation()
    if let agy = profiles.first(where: { $0["provider"] == "agy" }) {
        let local = RuntimeInspection(preview: preview, fullAccess: false)
        let status = try await model.read("/api/providers/agy/installation")
        try Task.checkCancellation()
        if let issue = agyProbeIssue(local.installation(agy), status: status) { return .blocked(issue) }
    }
    guard let step = try checkout.next(preview: preview) else { throw DesktopError.stale }
    return step
}

struct TaskCheckoutPreparation {
    private let scope: PreparationScope
    private var task: J { scope.task }
    private var workflow: J { task["workflow"] }
    private var checkout: J { workflow["checkout_scope"] }
    private var attempt: J { task["active_attempt"] }
    private let order = RunRole.tripOrder
    private let review = PreparationStep.blocked("Original folder checks stopped. Review the task and its sessions before continuing.")

    init(scope: PreparationScope) { self.scope = scope }

    private var checks: [J] {
        let active = scope.state["controls"].items.filter {
            $0["kind"] == "main_checkout_verify" && $0["payload"]["task_id"] == task["id"] &&
                (attempt.id.isEmpty || $0["attempt_id"] == attempt["id"])
        }
        return workflow["completed_checkout_checks"].items + active
    }

    private var bound: Bool {
        guard scope.main, scope.writer == nil, !task.id.isEmpty, !task["archived"].flag,
              task["project_id"] == scope.project["id"], task["version"].number != nil,
              workflow["family"] == "trip", workflow["checkout_authorized"].flag,
              [task, workflow, checkout].allSatisfy({ $0["workspace_mode"] == "main_checkout" }),
              checkout["task_id"] == task["id"], checkout["project_id"] == task["project_id"],
              checkout["selection_revision"].number != nil, checkout["selection_revision"] == workflow["selection_revision"],
              checkout["repository_identity"] == scope.project["repository_identity"],
              checkout["checkout_root"] == scope.project["repository_path"], checkout["checkout_root"].text.hasPrefix("/"),
              checkout["checkout_root"] != "/", checkout.has("scope_hash", "selection_hash", "configuration_hash",
                                                          "writer_policy_hash", "repository_identity"),
              scope.roles.count == order.count, order.allSatisfy({ role in
                  let setting = task.setting(role)
                  return setting["revision"].number != nil && scope.roles[role]?.complete == true &&
                      TicketRole(setting["config"]) == scope.roles[role]
              }) else { return false }
        guard let queue = scope.replies["queue"]?["result"] else { return true }
        return queue["entity_id"] == task["id"] && queue["detail"]["checkout_authorization"] == checkout
    }

    private func matches(_ payload: J, role: String) -> Bool {
        let settings = payload["actor_settings"]
        return payload["actor"].text == role && payload["task_id"] == task["id"] &&
            payload["authorization"] == checkout && payload["publish_functional"].flag &&
            payload["qualification_contract"] == "functional-v2" && !payload["probe_id"].text.isEmpty &&
            payload["max_turns"].number == (role == "final_verifier" ? 1 : 2) &&
            settings["settings_revision"] == task.setting(role)["revision"] && TicketRole(settings) == scope.roles[role]
    }

    private func published(_ payload: J) -> Bool {
        guard payload.has("session_id", "role_generation_id", "transcript_epoch", "executable_version", "capability_key")
        else { return false }
        return scope.state["capabilities"].items.contains {
            let proof = $0["proof"]
            return $0["mode"] == "main_checkout" && $0["status"] == "supported" &&
                $0["role"] == payload["actor"] && $0["provider"] == payload["actor_settings"]["provider"] &&
                $0["config_hash"] == payload["capability_key"] && $0["version"] == payload["executable_version"] &&
                proof["qualification_contract"] == "functional-v2" && proof["authorization"] == checkout &&
                proof["actor"] == payload["actor"] && proof["session_id"] == payload["session_id"]
        }
    }

    // A nil result requests a live, free version/sign-in check before the next paid action.
    func next(preview: J? = nil) throws -> PreparationStep? {
        guard bound else { return .blocked("The original folder or team changed. Review the task’s folder access.") }
        if scope.replies["checkout:start"] != nil { return .ready }
        let controls = checks
        if task["lifecycle"] == "ready" {
            guard attempt.isNull, controls.isEmpty else { return review }
            if workflow["queued_checkout_actor"] == "manager" {
                return .wait(scope.project["queue_paused"].flag
                    ? "Folder checks are waiting. On the board, set Start queued tasks to Automatic to run them."
                    : "Folder checks will start when this task reaches the front of the queue.")
            }
            guard workflow["queued_checkout_actor"].isNull, scope.replies["checkout:manager"] == nil else { return review }
        } else {
            guard task["lifecycle"] == "in_progress", !attempt.id.isEmpty, attempt["phase"] == "planning",
                  !controls.isEmpty, controls.count <= order.count,
                  !scope.state["recovery"].items.contains(where: {
                      $0["attempt_id"] == attempt["id"] && $0["state"] == "attention_required"
                  }),
                  !scope.state["controls"].items.contains(where: {
                      $0["attempt_id"] == attempt["id"] && ["requested", "draining"].contains($0["state"].text) &&
                          ["cancel", "pause_now", "pause_after_role", "manager_stop", "manager_change"].contains($0["kind"].text)
                  }) else { return review }
        }

        // Only a contiguous sequence of service-owned checks may be continued after restart.
        // Never infer success from an exited process, a terminal message or a missing control.
        for (index, control) in controls.enumerated() {
            let role = order[index], payload = control["payload"]
            guard !control.id.isEmpty, control["kind"] == "main_checkout_verify",
                  control["attempt_id"] == attempt["id"], matches(payload, role: role),
                  payload["publication_error"].isNull, payload["artifact_cleanup_error"].isNull,
                  payload["stop_error"].isNull else { return review }
            if let receipt = scope.replies["checkout:" + role]?["result"] {
                guard receipt["operation_id"] == control["id"], receipt["detail"]["probe_id"] == payload["probe_id"]
                else { return review }
            }
            switch control["state"].text {
            case "native_requested", "native_running", "native_stopping", "awaiting_native_evidence":
                guard index == controls.count - 1 else { return review }
                let status = "Checking \(role.roleTitle) access in the original folder · \(index + 1) of \(order.count)"
                let live = scope.state["active_sessions"].items.filter {
                    $0["status"] == "running" && $0["role"].text == role && $0["task_id"] == task["id"] &&
                        $0["attempt_id"] == attempt["id"] && (payload["session_id"].isNull || $0["id"] == payload["session_id"])
                }
                guard live.count == 1, let session = live.first else { return .wait(status) }
                return .session(session.id, status)
            case "finished":
                guard payload["publication_complete"].flag else { return .wait("Finishing the \(role.roleTitle) check…") }
                guard published(payload) else { return review }
            default: return review
            }
        }
        if !attempt.id.isEmpty {
            guard ["running", "needs_input"].contains(attempt["status"].text),
                  ["none", "needs_input"].contains(task["attention"].text),
                  !scope.state["active_sessions"].items.contains(where: {
                      $0["attempt_id"] == attempt["id"] && ($0["status"] != "exited" ||
                          !($0["process_group_quiescent"].flag || $0["process_group_quiescent"] == 1))
                  }) else { return review }
            if scope.project["queue_paused"].flag {
                return .wait("The queue is set to Manual. On the board, set Start queued tasks to Automatic to continue.")
            }
        }
        if controls.count == order.count {
            // Every access check is already published. Resume only the bound
            // Manager, with consent scoped to the versions that actually ran.
            let checked = Dictionary(uniqueKeysWithValues: zip(order, controls.map { $0["payload"]["executable_version"] }))
            return resumeManager(controls[0]["payload"], grant: try consent(controls, versions: checked))
        }
        guard let preview else { return nil }
        var versions: [String: J] = [:]
        for (index, role) in order.enumerated() {
            guard let selected = scope.roles[role],
                  let check = preview["checks"].items.first(where: { TicketRole($0) == selected }),
                  let cli = preview["installations"].items.first(where: { $0["provider"].text == selected.provider })
            else { return .blocked("Check the \(role.roleTitle) provider before continuing.") }
            if let issue = try mainCheckoutIssue(cli, check: check, single: false) {
                return .blocked("\(role.roleTitle) · " + issue)
            }
            if index < controls.count && controls[index]["payload"]["executable_version"] != cli["executable_version"] {
                return .blocked("The \(role.roleTitle) provider changed. Review the task before continuing.")
            }
            versions[role] = cli["executable_version"]
        }
        let grant = try consent(controls, versions: versions)
        let role = order[controls.count], key = "checkout:" + role
        guard scope.replies[key] == nil else { return review }
        let request = task.taskCommand("verify_main_checkout", ["role": .string(role), "publish_functional": true])
        return .send(PreparationCommand(key, "Checking \(role.roleTitle) access in the original folder",
            ["kind": "workflow", "command": request], operation: true, grant: grant) { response in
                let result = response["result"]
                return result["entity_id"] == task["id"] && result["state"] == "main_verification_requested" &&
                    result["version"] == task["version"] && !result["operation_id"].text.isEmpty &&
                    matches(result["detail"], role: role)
            })
    }

    private func consent(_ controls: [J], versions: [String: J]) throws -> PreparationGrant {
        // An existing session's completed paid actions remain in its consent. After restart, the
        // app has no such grant, so request only the remaining checks and the Manager handoff.
        let prior = controls.filter { scope.replies["checkout:" + $0["payload"]["actor"].text] == nil }
        let remaining = order.dropFirst(prior.count)
        let roles: [J] = order.map { [.string($0), task.setting($0)["config"], task.setting($0)["revision"]] }
        let binding: J = [checkout, .array(roles), .object(versions), .array(prior.map { $0["id"] })]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let key = desktopDigest(String(decoding: try encoder.encode(binding), as: UTF8.self))
        var lines = [task["title"].text, checkout["checkout_root"].text]
        if !remaining.isEmpty {
            let turns = remaining.reduce(0) { $0 + ($1 == "final_verifier" ? 1 : 2) }
            let count = turns == 1 ? "one paid access check here" : "\(remaining.count) paid access checks here, up to \(turns) turns"
            lines.append("Run \(count). AgentPane creates temporary files, saves passed checks and removes their test files.")
        }
        lines.append("When the queue is set to Automatic and it’s this task’s turn, resume the Manager once to begin work. This can make paid requests. Tool permissions still apply.")
        for role in order where remaining.contains(role) || role == "manager" {
            lines.append("\(role.roleTitle) · \(scope.roles[role]?.summary ?? "") · \(versions[role]?.text ?? "")")
        }
        let title = remaining.isEmpty ? "Start with the Manager" : "Check original folder access"
        let hint = PreparationPresentation(
            heading: remaining.isEmpty ? "Let the Manager begin work?" : "Test access in your original folder?",
            button: title, usage: "Uses your AI accounts’ allowance", explainTrip: true
        )
        return PreparationGrant("checkout:" + key, title, lines.joined(separator: "\n"), presentation: hint)
    }

    private func resumeManager(_ payload: J, grant: PreparationGrant) -> PreparationStep {
        let session = scope.state.row("active_sessions", payload["session_id"].text)
        guard session["task_id"] == task["id"], session["attempt_id"] == attempt["id"], session["role"] == "manager",
              session["role_generation_id"] == payload["role_generation_id"],
              session["transcript_epoch"] == payload["transcript_epoch"], session["capability_key"] == payload["capability_key"],
              session["launch"]["executable_version"] == payload["executable_version"],
              session["capability_current"].flag, session["status"] == "exited",
              TicketRole(session["launch"]) == scope.roles["manager"],
              scope.state["continuation_actions"].items.contains(where: {
                  let binding = $0["binding"]
                  return $0["kind"] == "exact_resume" && $0["operation"] == "role_resume" && $0["enabled"].flag &&
                      binding["session_id"] == session["id"] && ["task_id", "attempt_id", "role", "role_generation_id", "transcript_epoch"]
                        .allSatisfy { binding[$0] == session[$0] }
              }) else { return review }
        let body: J = ["kind": "role_resume", "session_id": session["id"], "expected_epoch": session["transcript_epoch"], "prompt": ""]
        return .send(PreparationCommand("checkout:start", "Starting the Manager", body, operation: true, grant: grant) { response in
            let result = response["result"]
            return result["session_id"] == session["id"] && result["task_id"] == task["id"] &&
                result["attempt_id"] == attempt["id"] && result["role_generation_id"] == session["role_generation_id"] &&
                result["launch"]["role"] == "manager" && TicketRole(result["launch"]) == scope.roles["manager"]
        })
    }
}
