import Foundation

struct ReviewReplacement {
    let action: J
    var binding: J { action["replacement"] }

    init?(task: J, in state: J) {
        let attempt = task["active_attempt"]
        let view = attempt["progression"]
        let offers = view["actions"].items.filter { $0["action"] == "replace_reviewer" }
        guard offers.count == 1, let offer = offers.first,
              offer["potential_paid_work"] == "One new independent review delivery",
              task.has("id", "project_id"), !task["archived"].flag, task["workflow"]["family"] != "single_agent",
              !task["lifecycle"].oneOf("done", "cancelled", "failed"), attempt["id"].present,
              attempt["status"].oneOf("running", "needs_input"),
              view["status"] == attempt["status"], view["phase"] == attempt["phase"],
              view["live"].flag || view["live"] == 1, view["current_policy"].flag,
              view["task_id"] == task["id"], view["attempt_id"] == attempt["id"],
              view["expected_version"] == task["version"], (task["version"].number ?? -1) >= 0,
              Self.digest(view["revision"]), Self.hasCapacity(view, gate: offer["gate"]) else { return nil }

        let saved = offer["replacement"]
        guard Self.validBinding(saved), saved["role"] == Self.role(for: offer["gate"]),
              saved["dedicated"].flag == (offer["gate"] == "final_repair"),
              !saved["dedicated"].flag || (attempt["phase"] == "needs_input" && view["attention"] == "needs_input"),
              Self.matchesFailure(saved, task: task, state: state),
              view["candidate"]["manifest_hash"] == saved["candidate_hash"],
              view["candidate"]["snapshot_id"] == saved["snapshot_id"],
              view.matches(saved, "candidate_hash", "plan_hash", "checks_revision"),
              attempt["candidate_hash"] == saved["candidate_hash"], attempt["plan_hash"] == saved["plan_hash"],
              attempt["selected_checks_revision"] == saved["checks_revision"] else { return nil }
        action = offer
    }

    private static func role(for gate: J) -> J {
        switch gate.text {
        case "code_review", "final_repair": return "code_reviewer"
        case "final_review": return "final_verifier"
        default: return .null
        }
    }

    private static func matchesFailure(_ saved: J, task: J, state: J) -> Bool {
        let attempt = task["active_attempt"]
        let view = attempt["progression"]
        let latest = view["latest_review"]
        guard latest["id"] == saved["failed_request_id"], latest.fields["verdict"] == .null,
              latest["candidate_hash"] == saved["candidate_hash"], latest["generation_id"] == saved["generation_id"],
              latest["session_id"] == saved["session_id"], latest["settings_revision"] == saved["settings_revision"],
              latest.fields["closed_reason"] == nil || latest["closed_reason"] == saved["reason"],
              !view["decisions"].items.contains(where: {
                  $0["decision"]["failed_request_id"] == saved["failed_request_id"]
              }) else { return false }
        let prior = task.row("reviews", saved["failed_request_id"].text)
        if !prior.isNull {
            guard prior["verdict"].isNull, prior["session_id"] == saved["session_id"],
                  prior["role_generation_id"] == saved["generation_id"], prior["candidate_hash"] == saved["candidate_hash"],
                  prior.fields["closed_reason"] == nil || prior["closed_reason"] == saved["reason"],
                  prior.fields["attempt_id"] == nil || prior["attempt_id"] == attempt["id"] else { return false }
        }
        // The session list is bounded. A known live or mismatched session contradicts the offer.
        let session = state.row("active_sessions", saved["session_id"].text)
        return session.isNull || (session["status"] != "running" && session["task_id"] == task["id"] &&
            session["attempt_id"] == attempt["id"] && session["role_generation_id"] == saved["generation_id"] &&
            session["transcript_epoch"] == saved["transcript_epoch"])
    }

    private static func hasCapacity(_ view: J, gate: J) -> Bool {
        guard let spent = view["spent"].number, spent >= 0, let reserved = view["reserved"].number,
              reserved >= 0, case .array = view["budgets"] else { return false }
        if gate != "final_repair" {
            let budget = view["budgets"].items.first { $0["kind"].text + "_review" == gate.text }
            guard let remaining = budget?["remaining"].number, remaining > 0 else { return false }
        }
        if view.fields["delivery_cap"] == .null { return view.fields["delivery_remaining"] == .null }
        guard let cap = view["delivery_cap"].number, cap > spent, cap - spent > reserved else { return false }
        return view["delivery_remaining"].number == cap - spent - reserved
    }

    private static func digest(_ value: J) -> Bool {
        let bytes = value.text.utf8
        return bytes.count == 64 && bytes.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    private static func validBinding(_ value: J) -> Bool {
        guard value.fields.count == 22, value["version"] == 1,
              value.has("failed_request_id", "generation_id", "session_id", "transcript_epoch", "capability_key", "snapshot_id", "plan_hash"),
              value["reason"].oneOf("reviewer_exited_without_result", "delivery_failed"),
              value["role"].oneOf("code_reviewer", "final_verifier"),
              case .bool(let dedicated) = value["dedicated"], !dedicated || value["role"] == "code_reviewer",
              let remaining = value["remaining"].number, remaining >= 0, dedicated || remaining > 0,
              (value["settings_revision"].number ?? -1) >= 0, (value["checks_revision"].number ?? -1) >= 0,
              (value["repair_round"].number ?? -1) >= 0 else { return false }
        return ["profile_hash", "adapter_hash", "candidate_hash", "handoff_hash",
                "prompt_hash", "scope_hash", "consent_hash"].allSatisfy { digest(value[$0]) }
    }

    static func validCommand(_ command: J) -> Bool {
        let note = command["note"]
        let operation = command["operation_id"].text.utf8
        return command.fields.count == 11 && command["kind"] == "replace_reviewer" &&
            command.has("task_id", "attempt_id", "operation_id", "failed_request_id") &&
            operation.count <= 128 && !operation.contains(0) &&
            (command["expected_version"].number ?? -1) >= 0 &&
            command["reason"].oneOf("reviewer_exited_without_result", "delivery_failed") &&
            digest(command["revision"]) && digest(command["handoff_hash"]) && digest(command["consent_hash"]) &&
            note.present && note.text.utf8.count <= 4096 && !note.text.utf8.contains(0)
    }

    static func matches(_ value: J, command: J) -> Bool {
        validBinding(value) && value.matches(command, "failed_request_id", "reason", "handoff_hash", "consent_hash")
    }

    static func matchesEffect(_ effect: J, command: J) -> Bool {
        effect["version"] == 1 && effect["outcome"] == "reviewer_replacement_reserved" &&
            effect["request_id"].present && effect["request_id"] != command["failed_request_id"] &&
            matches(effect["replacement"], command: command)
    }

    static func reviewed(in snapshot: J, projectID: String, taskID: String, command: J) -> J? {
        let task = snapshot.row("tasks", taskID)
        let view = task["active_attempt"]["progression"]
        guard task["project_id"].text == projectID, let offer = Self(task: task, in: snapshot),
              view.matches(command, "task_id", "attempt_id", "expected_version", "revision"),
              matches(offer.binding, command: command),
              !view["decisions"].items.contains(where: { $0["decision"]["operation_id"] == command["operation_id"] })
        else { return nil }
        return offer.binding
    }

    func command(in view: J, note: String) -> J {
        ["kind": "replace_reviewer", "task_id": view["task_id"], "attempt_id": view["attempt_id"],
         "expected_version": view["expected_version"], "revision": view["revision"],
         "failed_request_id": binding["failed_request_id"], "reason": binding["reason"],
         "handoff_hash": binding["handoff_hash"], "consent_hash": binding["consent_hash"], "note": .string(note)]
    }

    var stage: String {
        if binding["dedicated"].flag { return "Repair recheck" }
        return binding["role"] == "final_verifier" ? "Final verification" : "Code review"
    }

    var failure: String {
        binding["reason"] == "delivery_failed" ? "The review delivery failed without a verdict." :
            "The reviewer exited without returning a verdict."
    }

    var consequence: String {
        let charge = binding["dedicated"].flag
            ? "Authorize one recheck delivery. If needed, this adds one separately recorded recheck. Ordinary review and repair allowances stay unchanged."
            : "Use one remaining review delivery. Increasing the allowance requires a separate decision."
        return "Reserve one new independent reviewer to continue this stage with read-only access to the same saved result and approved scope. The coordinator handles dispatch.\n" +
            charge + " The task limit still applies. Restarting review can use provider credits. Past charges and history remain."
    }

    var evidence: String {
        let labels = [("Failed request", "failed_request_id"), ("Reviewer", "role"), ("Generation", "generation_id"),
                      ("Session", "session_id"), ("Transcript epoch", "transcript_epoch"), ("Snapshot", "snapshot_id"),
                      ("Result", "candidate_hash"), ("Handoff", "handoff_hash"), ("Plan", "plan_hash"),
                      ("Approved scope", "scope_hash"), ("Prompt", "prompt_hash"), ("Capability", "capability_key"),
                      ("Profile", "profile_hash"), ("Adapter", "adapter_hash"), ("Consent", "consent_hash")]
        var lines = labels.map { $0.0 + " · " + binding[$0.1].text }
        for (label, key) in [("Checks revision", "checks_revision"), ("Settings revision", "settings_revision"),
                             ("Repair round", "repair_round"), ("Remaining", "remaining")] {
            if let number = binding[key].number { lines.append("\(label) · \(number)") }
        }
        return lines.joined(separator: "\n")
    }
}
