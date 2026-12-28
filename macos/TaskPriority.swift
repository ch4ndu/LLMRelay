import Foundation

extension J {
    var prioritySummary: String {
        guard let value = self["priority"].number else { return "Priority unavailable" }
        return "Priority · " + priorityLabel(value)
    }
}

struct TaskAttentionRank: Comparable {
    enum Category: Int {
        case permission, decision, recovery, compatibility, blocked, awaitingAcceptance
    }

    let category: Category
    let serviceHold: Bool
    let priority: Int64
    let dependents: Int
    let requested: Date

    static func < (lhs: Self, rhs: Self) -> Bool {
        if lhs.category != rhs.category { return lhs.category.rawValue < rhs.category.rawValue }
        if lhs.serviceHold != rhs.serviceHold { return lhs.serviceHold }
        if lhs.priority != rhs.priority { return lhs.priority > rhs.priority }
        if lhs.dependents != rhs.dependents { return lhs.dependents > rhs.dependents }
        return lhs.requested < rhs.requested
    }
}

// Task cards summarize the first current action. Keep each request's own target and age.
struct TaskAttention {
    private let state: J
    private let queueReasons: [String: String]
    private var firstByTask = [String: J]()
    private var dependents = [String: Set<String>]()
    private let permissions: [String: J]

    init(state: J, tickets: [WorkspaceTicket], preview: QueuePreview? = nil) {
        self.state = state
        queueReasons = Dictionary((preview?.rows ?? []).map { ($0.id, $0.reason) },
                                  uniquingKeysWith: { first, _ in first })
        permissions = Dictionary(state["permission_requests"].items.map { ($0.id, $0) },
                                 uniquingKeysWith: { first, _ in first })
        let projects = Dictionary(tickets.map { ($0.id, $0.project.id) }, uniquingKeysWith: { first, _ in first })
        for item in state["attention"].items where !item.isAutomaticWait {
            let target = item["target"]
            let id = target["task_id"].text
            if projects[id] == target["project_id"].text && firstByTask[id] == nil {
                firstByTask[id] = item
            }
        }
        for ticket in tickets where ticket.task["lifecycle"].oneOf("backlog", "ready") {
            for link in ticket.task["dependencies"].items where link.fields["verified_at"] == J.null {
                let id = link["task_id"].text
                if id != ticket.id && projects[id] == ticket.project.id {
                    dependents[id, default: []].insert(ticket.id)
                }
            }
        }
    }

    func first(for ticket: WorkspaceTicket) -> J {
        firstByTask[ticket.id] ?? .null
    }

    private func permission(_ target: J) -> J? {
        guard target["kind"] == "permission_request", let request = permissions[target["request_id"].text],
              request["revision"] == target["request_revision"],
              request.matches(target, "project_id", "task_id", "attempt_id", "session_id") else { return nil }
        return request
    }

    func reason(for ticket: WorkspaceTicket) -> String? {
        let task = ticket.task
        if ticket.lane == .done || (ticket.lane == .running && task.automaticTaskStep != nil) { return nil }
        if task["lifecycle"] == "ending" {
            guard let end = state.taskEnd(for: task), end.phase == .held else { return nil }
            return end.row["reason"].text
        }
        if ticket.lane == .attention {
            let item = first(for: ticket)
            if let request = permission(item["target"]), let deadline = request["deadline_at"].timestampDate,
               deadline <= Date() {
                return "This permission request expired. Open the task to check for a new request."
            }
            if item["reason"].present { return item["reason"].text }
        }
        if let reason = queueReasons[ticket.id] { return reason }
        if ticket.lane == .draft, state.workspacePlan(for: task)["needs_review"].flag {
            return state.workspaceRunIssue(for: task) ?? "Review workspace changes"
        }
        return state.taskWait(task)
    }

    func rank(_ item: J, ticket: WorkspaceTicket?) -> TaskAttentionRank {
        let category: TaskAttentionRank.Category
        switch item["category"].text {
        case "permission": category = .permission
        case "decision": category = .decision
        case "recovery": category = .recovery
        case "compatibility": category = .compatibility
        case "awaiting_acceptance": category = .awaitingAcceptance
        default:
            let prompt = item.isNull && ticket?.sessions.contains {
                $0["status"] == "running" && !$0["native_prompt"].isNull &&
                    !$0["native_prompt"]["dismissed"].flag && $0.promptMatchesCurrentRun
            } == true
            category = prompt ? .decision : .blocked
        }
        let target = item["target"]
        let progress = ticket?.task["progress"] ?? .null
        let requested: Date?
        if let request = permission(target) {
            requested = request["created_at"].timestampDate
        } else {
            requested = progress["next_target"] == target ? progress["waiting_since"].timestampDate : nil
        }
        return TaskAttentionRank(category: category, serviceHold: item.id == "restore_hold" || item.id == "coordinator_deferred",
                                 priority: ticket?.task["priority"].number ?? 0,
                                 dependents: ticket.flatMap { dependents[$0.id]?.count } ?? 0,
                                 requested: requested ?? .distantFuture)
    }
}
