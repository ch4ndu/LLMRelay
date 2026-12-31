import Foundation

struct QueueRequestEvidence {
    private let decisions, actions, rescues, reconciliations: [String: [J]]

    // Sibling requests can share a target. Only the host assigns precedence to their IDs.
    static func primaryItems(in state: J) -> [String: J] {
        let items = Dictionary(grouping: state["attention"].items) { $0["target"]["task_id"].text }
        let actions = Dictionary(grouping: state["task_actions"].items) { $0["task_id"].text }
        return actions.compactMapValues { records in
            guard records.count == 1, let record = records.first, record.has("task_id", "item_id"),
                  record["action"].has("kind", "label"), let siblings = items[record["task_id"].text] else { return nil }
            let ids = record["item_ids"].items
            let listed = Set(ids.map(\.text))
            guard ids.first == record["item_id"], ids.allSatisfy(\.present), listed.count == ids.count,
                  listed.count == siblings.count, listed == Set(siblings.map(\.id)) else { return nil }
            guard let item = siblings.first(where: { $0.id.utf8.elementsEqual(record["item_id"].text.utf8) }),
                  item["action"] == record["action"],
                  item["target"]["task_id"].matchesIdentifier(record["task_id"]) else { return nil }
            return item
        }
    }

    init(_ state: J) {
        decisions = Dictionary(grouping: state["decisions"].items) { $0["subject"]["task_id"].text }
        let continuations = state["continuation_actions"].items
        actions = Dictionary(grouping: continuations) { $0["binding"]["task_id"].text }
        // Controls and switch intents share an attention ID namespace and omit the task ID.
        var byID = [String: [J]]()
        for action in continuations {
            let binding = action["binding"]
            for key in ["control_id", "switch_intent_id"] where binding[key].present {
                byID[binding[key].text, default: []].append(action)
            }
        }
        reconciliations = byID
        rescues = Dictionary(grouping: state["trip_explorer"].items.filter {
            $0["stage"] == "rescue" && $0["activated"].flag
        }) { $0["attempt_id"].text }
    }

    func owner(for item: J, ticket: WorkspaceTicket) -> QueueProgress.Owner? {
        let task = ticket.task
        let target = item["target"]
        let action = item["action"]["kind"]
        let prefix = "continuation:refresh_and_reconcile:"
        if target["kind"] == "attempt", item.id.hasPrefix(prefix) {
            let id = String(item.id.dropFirst(prefix.count))
            guard item["category"] == "recovery", action == "resolve_issue",
                  target.fields["session_id"] == nil, target.fields["recovery_id"] == nil,
                  humanReconciliation(id, task: task) else { return .unknown }
            return .you
        }
        if item.id.hasPrefix("continuation:authorize_additional_explorer:") || action == "review_request" {
            guard action == "review_request", item["category"] == "decision", target["kind"] == "attempt",
                  item.id == "continuation:authorize_additional_explorer:" + target["attempt_id"].text,
                  additionalExplorer(task) else { return .unknown }
            return .you
        }
        guard target["kind"] == "task", task.fields["active_attempt"] == .null else { return nil }
        if item.id == "task:\(ticket.id):decision" {
            return action == "resolve_issue" && item["category"] == "blocked" && humanHold(ticket) ? .you : .unknown
        }
        if item.id == "continuation:normalize_legacy_task:" + ticket.id {
            let legacy = task["legacy"]
            let status = legacy.fields["source_status"] ?? legacy["frontmatter"]["status"]
            guard action == "resolve_issue", item["category"] == "compatibility",
                  status.oneOf("in_progress", "implemented"), legacy["agentpane_normalization"]["state"].isNull,
                  task["lifecycle"].oneOf("backlog", "in_progress", "awaiting_review"),
                  offered("start_managed_legacy_attempt", operation: "normalize_legacy_task", task: task,
                          binding: ["task_id": task["id"], "expected_task_version": task["version"], "source_status": status])
            else { return .unknown }
            return .you
        }
        return nil
    }

    private func humanReconciliation(_ id: String, task: J) -> Bool {
        let attempt = task["active_attempt"]
        guard !task["archived"].flag, task["lifecycle"].present, !task["lifecycle"].oneOf("done", "cancelled", "ending", "ended"),
              attempt["status"].present, !attempt["status"].oneOf("done", "cancelled", "failed"),
              let matches = reconciliations[id], matches.count == 1, let action = matches.first,
              action["kind"] == "refresh_and_reconcile", action["operation"] == "refresh_and_reconcile",
              action["enabled"].flag, action["owner"] == "human" else { return false }
        let binding = action["binding"]
        let key = binding.fields["control_id"] == nil ? "switch_intent_id" : "control_id"
        return binding.fields.count == 2 && binding["attempt_id"].matchesIdentifier(attempt["id"]) &&
            binding[key].matchesIdentifier(.string(id))
    }

    private func offered(_ kind: J, operation: J, task: J, binding: J) -> Bool {
        let matches = actions[task.id]?.filter { $0["kind"] == kind } ?? []
        guard matches.count == 1, let action = matches.first, task["version"].number != nil,
              !task["archived"].flag, !task["lifecycle"].oneOf("done", "cancelled", "ending", "ended") else { return false }
        return action["operation"] == operation && action["enabled"].flag && action["owner"] == "human" &&
            action["binding"] == binding
    }

    private func additionalExplorer(_ task: J) -> Bool {
        let attempt = task["active_attempt"]
        let operation: J = "authorize_additional_explorer"
        let migration = actions[task.id]?.contains {
            $0["kind"] == "migrate_attempt" && $0["binding"]["attempt_id"] == attempt["id"]
        }
        guard task["workflow"]["family"] != "single_agent", migration != true,
              attempt["phase"].oneOf("implementation", "code_review", "checks"),
              !attempt["status"].oneOf("done", "cancelled", "failed"),
              let rows = rescues[attempt.id], rows.count == 1, let rescue = rows.first,
              rescue["attempt_id"].matchesIdentifier(attempt["id"]), rescue.fields["additional_authorization"] == .null
        else { return false }
        return offered(operation, operation: operation, task: task,
                       binding: ["task_id": task["id"], "attempt_id": attempt["id"],
                                 "expected_task_version": task["version"], "stage": "rescue"])
    }

    private func humanHold(_ ticket: WorkspaceTicket) -> Bool {
        let task = ticket.task
        guard task["lifecycle"] == "ready", task["attention"] == "none", !task["archived"].flag else { return false }
        let decision = TicketQueueState(task: task, project: ticket.project, decisions: decisions[ticket.id] ?? []).decision
        let code = decision["reason_code"]
        let blocker = decision["primary_blocker"]
        let binding = decision["ownership"]["binding"]
        guard decision["subject"].fields["attempt_id"] == nil, decision["disposition"].oneOf("waiting", "held"),
              !code.oneOf("scheduler.queue_paused", "scheduler.run_paused", "scheduler.start_limit", "scheduler.failure_limit"),
              blocker["code"] == code, blocker["owner"] == "human", decision["ownership"]["owner"] == "human",
              binding["task_id"].matchesIdentifier(task["id"]), binding["project_id"].matchesIdentifier(task["project_id"]),
              binding["expected_task_version"] == task["version"] else { return false }
        return code != "scheduler.chat_folder" || (ticket.originalFolder && blocker["state"] == "pending" &&
            blocker["evidence"]["project_id"].matchesIdentifier(task["project_id"]))
    }
}

struct QueueProgress {
    enum Owner: String {
        case you = "You", service = "AgentPane", external = "External service", unknown = "Unknown"
        case manager = "Manager", explorer = "Explorer", implementer = "Implementer", single = "Single agent"
        case plan = "Plan reviewer", code = "Code reviewer", final = "Final verifier"
    }

    let change: String
    let date: Date?
    private(set) var owner = Owner.unknown
    private(set) var reason: String?
    private(set) var waitingSince: Date?
    private(set) var next: String?
    private var decision = J.null

    init(task: J, decisions: [J]) {
        let attempt = task["active_attempt"]
        let progress = task["progress"]
        let recorded = attempt["id"].present ? progress["last_meaningful_at"].timestampDate : nil
        if attempt["id"].present, let accepted = attempt["human_acceptance_at"].timestampDate,
           recorded.map({ accepted >= $0 }) ?? true {
            change = "Result accepted"
            date = accepted
        } else if let accepted = task.serviceAcceptanceDate, recorded.map({ accepted >= $0 }) ?? true {
            change = "Argus Prime accepted the result on this Mac"
            date = accepted
        } else {
            change = recorded == nil ? "Last step unavailable" : Self.event(progress["last_meaningful_event"].text)
            date = recorded
        }
        guard task.has("id", "project_id"), attempt["id"].present, progress["reason_code"].present,
              !task["lifecycle"].oneOf("done", "cancelled", "ended"), !task["archived"].flag else { return }
        let matches = decisions.filter {
            let subject = $0["subject"]
            let observed = $0["observed_revision"]
            return subject["task_id"].matchesIdentifier(task["id"]) && subject["project_id"].matchesIdentifier(task["project_id"]) &&
                subject["attempt_id"].matchesIdentifier(attempt["id"]) && $0["reason_code"] == progress["reason_code"] &&
                (observed.fields["task_version"] == nil || observed["task_version"] == task["version"]) &&
                (observed.fields["attempt_phase"] == nil || observed["attempt_phase"] == attempt["phase"]) &&
                (observed.fields["plan_hash"] == nil || observed["plan_hash"] == attempt["plan_hash"]) &&
                (observed.fields["candidate_hash"] == nil || observed["candidate_hash"] == attempt["candidate_hash"])
        }
        guard matches.count == 1, let decision = matches.first else { return }
        self.decision = decision
        let blocker = decision["primary_blocker"]
        let ready = decision["disposition"] == "ready" && blocker.isNull
        if !ready {
            guard decision["disposition"].oneOf("waiting", "held", "retry_deferred"),
                  blocker["code"] == progress["reason_code"] else { return }
            let message = blocker["message"].present ? blocker["message"] : progress["waiting_reason"]
            if message.present { reason = message.text }
            waitingSince = progress["waiting_since"].timestampDate
        }
        let role = progress["responsible_role"]
        let evidence = blocker["evidence"]["role"]
        guard !evidence.present || evidence == role else { return }
        switch (progress["responsible"].text, blocker["owner"].text) {
        case ("you", "human"): owner = .you
        case ("agentpane", "service"): owner = .service
        case ("agentpane", "") where ready: owner = .service
        case ("external", "external"): owner = .external
        case ("agent", "provider"):
            if task["workflow"]["family"] == "single_agent" {
                guard task["workflow"]["run"]["attempt_id"] == attempt["id"], role.isNull || role == "single_agent" else { return }
                owner = .single
            } else {
                switch role.text {
                case "manager": owner = .manager
                case "explorer": owner = .explorer
                case "implementer": owner = .implementer
                case "plan_reviewer": owner = .plan
                case "code_reviewer": owner = .code
                case "final_verifier": owner = .final
                default: return
                }
            }
        default: return
        }
        if progress.fields["next_target"] == .null, progress["next_operation"].present,
           attempt["phase"] != "awaiting_plan_approval" {
            next = progress["next_operation"].text
        }
    }

    func nextOperation(for ticket: WorkspaceTicket?) -> String? {
        guard let ticket, owner == .you, ticket.task.automaticTaskStep == nil,
              ticket.task["active_attempt"]["phase"] == "awaiting_plan_approval",
              ticket.task["progress"].fields["next_target"] == .null else { return next }
        return ticket.task.targetPlanLabel(ticket.targetNotice)
    }

    func ownerWithoutRequest(for task: J) -> Owner {
        task["progress"]["next_target"]["kind"] == "attempt" && task.automaticTaskStep == nil ? .unknown : owner
    }

    var reviewKind: String? {
        switch owner {
        case .plan: return "plan"
        case .code: return "code"
        case .final: return "final"
        default: return nil
        }
    }

    func matchesReviewer(_ review: J, task: J) -> Bool {
        let attempt = task["active_attempt"]
        let subject = decision["subject"]
        let binding = decision["ownership"]["binding"]
        let evidence = decision["primary_blocker"]["evidence"]
        guard let reviewKind, review["kind"].text == reviewKind, review["attempt_id"].matchesIdentifier(attempt["id"]),
              decision["ownership"]["owner"] == "provider",
              binding["review_request_id"].matchesIdentifier(review["id"]),
              evidence["review_request_id"].matchesIdentifier(review["id"]), evidence["kind"] == review["kind"],
              binding.fields["expected_task_version"] == nil || binding["expected_task_version"] == task["version"],
              binding.fields["role"] == nil || binding["role"] == task["progress"]["responsible_role"] else { return false }
        for key in ["project_id", "task_id", "attempt_id"] where binding.fields[key] != nil {
            guard binding[key].matchesIdentifier(subject[key]) else { return false }
        }
        for key in ["candidate_hash", "plan_hash"] where binding.fields[key] != nil {
            guard binding[key].present, binding[key] == attempt[key] else { return false }
        }
        for source in [subject, binding, evidence] {
            for key in ["session_id", "role_generation_id"] where source.fields[key] != nil {
                guard source[key].matchesIdentifier(review[key]) else { return false }
            }
        }
        let latest = attempt["progression"]["latest_review"]
        guard !latest.isNull else { return true }
        guard latest["id"].matchesIdentifier(review["id"]), latest["kind"] == review["kind"],
              latest.fields["generation_id"] == nil || latest["generation_id"].matchesIdentifier(review["role_generation_id"])
        else { return false }
        return ["session_id", "candidate_hash", "delivery_state", "verdict"].allSatisfy {
            latest.fields[$0] == nil || latest[$0] == review[$0]
        }
    }

    private static func event(_ code: String) -> String {
        switch code {
        case "attempt.attention.changed", "attempt.attention.superseded": return "Attention changed"
        case "attempt.phase.changed": return "Stage changed"
        case "task.profile.materialized_at_safe_boundary": return "Agent settings applied"
        case "session.launch.proven_nondelivery": return "Launch did not reach the agent"
        case "provider.codex_stop_idle.reconciled": return "Agent stop checked"
        case "guidance_submitted": return "Guidance sent"
        case "guidance_acknowledged": return "Guidance acknowledged"
        case "review_finished": return "Review finished"
        case "your_decision": return "Your decision was recorded"
        case "permission_approved_once", "permission_approved_rule": return "Permission recorded"
        case "permission_denied": return "Permission denied"
        case "permission_expired": return "Permission expired"
        case "report_needs_input": return "Agent asked for input"
        case "report_handoff_ready": return "Handoff recorded"
        case "report_blocked": return "Agent reported a blocker"
        case "snapshot_candidate": return "Changes saved for review"
        case "snapshot_accepted": return "Result saved"
        case "recovery_resolved": return "Recovery recorded"
        default: return "Task updated"
        }
    }

    var lastStep: String {
        guard let date else { return change }
        return change + " · " + date.formatted(date: .abbreviated, time: .shortened)
    }
}

extension TaskAttention {
    func orderedQueue(_ entries: [QueueEntry]) -> [QueueEntry] {
        let groups = Dictionary(grouping: entries, by: \.group)
        return QueueGroup.allCases.flatMap { group -> [QueueEntry] in
            let rows = groups[group] ?? []
            let numbers = group == .needsYou ? requestNumbers(rows) : [:]
            let keyed = rows.map { row in
                (row: row, date: row.changeDate, priority: row.ticket?.task["priority"].number ?? 0,
                 project: row.projectID, task: row.taskID, id: row.id)
            }
            return keyed.sorted { lhs, rhs in
                if lhs.date != rhs.date {
                    guard let left = lhs.date else { return false }
                    guard let right = rhs.date else { return true }
                    return left > right
                }
                if lhs.priority != rhs.priority { return lhs.priority > rhs.priority }
                return (lhs.project, lhs.task, lhs.id) < (rhs.project, rhs.task, rhs.id)
            }.map { entry in
                var row = entry.row
                row.requestNumber = numbers[entry.id]
                return row
            }
        }
    }

    private func requestNumbers(_ rows: [QueueEntry]) -> [String: Int] {
        let requests = rows.filter { $0.isRequest && !$0.taskID.isEmpty }
        let byTask = Dictionary(grouping: requests) { [$0.projectID, $0.taskID] }
        var numbers = [String: Int]()
        for siblings in byTask.values where siblings.count > 1 {
            let ordered = siblings.map { (id: $0.id, date: $0.requestDate) }.sorted { lhs, rhs in
                if lhs.date == rhs.date { return lhs.id < rhs.id }
                guard let left = lhs.date else { return false }
                guard let right = rhs.date else { return true }
                return left < right
            }
            for (index, request) in ordered.enumerated() { numbers[request.id] = index + 1 }
        }
        return numbers
    }
}
