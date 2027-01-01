import SwiftUI

enum QueueGroup: String, CaseIterable {
    case running = "Running", needsYou = "Needs you", waiting = "Waiting", done = "Just done"
}

struct QueueRun: Equatable {
    let identity: DesktopIdentity
    let project, task, attempt: String
    let repository: J
}

// The selected request and the task's live grid are distinct destinations, even for the same task.
enum QueueFocus: Equatable {
    case list
    case request(String, J)
    case reviewer(String, J, J)
    case serviceCheck(String, J)
    case providerCheck(String, String)
    case prompt(String, J)
    case folder(String)
    case task(String)
    case live(QueueRun)
}

struct QueueEntry: Identifiable {
    let identity: DesktopIdentity
    let group: QueueGroup
    let focus: QueueFocus
    let project: J
    let ticket: WorkspaceTicket?
    let item: J
    let summary: String
    var requestDate: Date?
    var requestNumber: Int?
    var deadline: Date?
    var waitReason: String?
    var progress: QueueProgress?
    var requestVerified = false
    var requestOwner: QueueProgress.Owner?
    var coversPrompt = false

    var id: String {
        switch focus {
        case .list: return "list"
        case .request(let id, _): return "request:" + id
        case .reviewer(let task, let saved, _): return "reviewer:\(task):\(saved["failed_request_id"].text)"
        case .serviceCheck(let task, let check): return "check:\(task):\(check["attempt_id"].text):\(check["check_id"].text)"
        case .providerCheck(let batch, let id): return "provider:\(batch):\(id)"
        case .folder(let id): return "folder:" + id
        case .task(let id): return "task:" + id
        case .prompt(let id, _): return "prompt:" + id
        case .live(let run): return "live:" + run.task
        }
    }

    var taskID: String { ticket?.id ?? "" }
    var projectID: String { project.id }
    var title: String {
        if let ticket { return ticket.task["title"].text }
        if case .providerCheck = focus { return WorkspaceTicket.providerName(item["provider"].text) + " check" }
        if item["title"].present { return item["title"].text }
        return project["display_name"].text
    }
    var subtitle: String {
        let name = project["display_name"].text
        return [name == title ? "" : name, summary].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    func belongs(to scope: String) -> Bool {
        scope.isEmpty || projectID.isEmpty || projectID == scope
    }

    var isRequest: Bool {
        switch focus {
        case .request, .prompt, .serviceCheck, .reviewer: return true
        default: return false
        }
    }

    var waitDate: Date? {
        switch focus {
        case .task, .live: return progress?.waitingSince
        case .request(_, let target) where requestVerified && target["kind"].oneOf("task", "attempt"):
            guard let task = ticket?.task, !task["permission_waiting"].flag, task["progress"]["next_target"] == target else { return nil }
            return progress?.waitingSince
        default: return nil
        }
    }

    var changeDate: Date? {
        if case .providerCheck = focus { return item["updated_at"].timestampDate }
        return [progress?.date, requestDate, waitDate].compactMap { $0 }.max()
    }

    static func matchesNextTarget(_ target: J, task: J) -> Bool {
        let attempt = task["active_attempt"]["id"]
        return attempt.present && target["task_id"].matchesIdentifier(task["id"]) &&
            target["project_id"].matchesIdentifier(task["project_id"]) &&
            (target["attempt_id"].isNull || target["attempt_id"].matchesIdentifier(attempt)) &&
            target == task["progress"]["next_target"]
    }

    static func nextRequests(_ entries: [Self], in state: J, identity: DesktopIdentity?) -> [String: Self] {
        guard let identity, identity.incarnation == state["incarnation"].text else { return [:] }
        let primary = QueueRequestEvidence.primaryItems(in: state)
        let matches = entries.filter { row in
            guard case .request(let id, let target) = row.focus, row.identity == identity,
                  let ticket = row.ticket, ticket.project == row.project, primary[ticket.id] == row.item,
                  id == row.item.id, target == row.item["target"], target["project_id"].matchesIdentifier(row.project["id"])
            else { return false }
            let task = ticket.task
            if task.fields["active_attempt"] == .null, task.fields["progress"] == .null {
                return target["kind"] == "task" && target.fields["session_id"] == nil && row.requestOwner == .you
            }
            guard matchesNextTarget(target, task: task) else { return false }
            if target["kind"] == "attempt" {
                guard row.requestVerified, row.requestOwner != .unknown, target.fields["session_id"] == nil,
                      task["progress"]["next_operation"] == row.item["action"]["label"] else { return false }
            }
            return true
        }
        return Dictionary(grouping: matches, by: \.taskID).compactMapValues { $0.count == 1 ? $0.first : nil }
    }

    func ownerRow(_ requests: [String: Self]) -> Self {
        guard case .live(let run) = focus, let request = requests[run.task], request.identity == run.identity,
              request.projectID == run.project, request.ticket?.task["active_attempt"].id == run.attempt,
              request.ticket?.task == ticket?.task, request.project == project else { return self }
        return request
    }

    // Queue order puts a live run before the task's requests, so a single next step has to look past it.
    static func nextRow(for ticket: WorkspaceTicket, in entries: [Self], state: J, identity: DesktopIdentity?, at now: Date) -> Self? {
        guard let identity, identity.incarnation == state["incarnation"].text else { return nil }
        let rows = entries.filter {
            $0.identity == identity && $0.project == ticket.project && $0.ticket?.task == ticket.task
        }
        if let request = nextRequests(rows, in: state, identity: identity)[ticket.id] { return request }
        let needed = rows.filter { $0.group == .needsYou }
        return needed.first { $0.step(at: now).owner == .you } ?? needed.first ?? rows.first
    }

    static let openTask = "Open task"

    var requestAction: String {
        let target = item["target"]
        if target["kind"] == "permission_request" { return "Review permission" }
        switch item["action"]["kind"].text {
        case "answer_question": return "Review and reply"
        case "review_plan":
            return target["phase"] == "awaiting_implementation_authorization" ? "Review file access" : "Review plan"
        case "review_result": return target["phase"] == "awaiting_checks" ? "Review checks" : "Review result"
        default: return item["action"]["label"].text
        }
    }

    func step(at now: Date) -> (owner: QueueProgress.Owner, reason: String?, next: String) {
        var owner = progress?.owner ?? .unknown
        let reason = item["reason"].present ? item["reason"].text : nil
        switch focus {
        case .request(_, let target):
            if target["kind"] == "permission_request" {
                if let waitReason { return (.unknown, waitReason, "Check request status") }
                if let deadline, deadline <= now {
                    return (.unknown, "Permission expired", "Check for a new request")
                }
                if !requestVerified || deadline == nil {
                    return (.unknown, "Permission status unconfirmed", "Check request status before answering")
                }
            }
            if target.isNull { return (.unknown, reason, "Open Diagnostics") }
            if !requestVerified { return (.unknown, reason, "Check request details") }
            if target["kind"] == "task", item.id == "coordinator_deferred:" + taskID {
                return (.service, reason, "Retrying automatically")
            }
            if let requestOwner { return (requestOwner, reason, requestAction) }
            if item["action"]["kind"] == "review_plan", target["phase"] == "awaiting_plan_approval" {
                return (.you, reason, summary)
            }
            let decision = target["kind"] == "permission_request" || item.id.hasPrefix("native_prompt:") ||
                item["action"]["kind"].oneOf("review_plan", "review_result", "answer_question", "open_agent_settings")
            return (decision ? .you : owner, reason, requestAction)
        case .reviewer: return (.you, summary, "Review in Decisions")
        case .serviceCheck:
            let attempt = ticket?.task["active_attempt"] ?? .null
            guard attempt["id"].matchesIdentifier(item["attempt_id"]), attempt["phase"] == "checks",
                  item["selected_revision"].number != nil, attempt["selected_checks_revision"] == item["selected_revision"],
                  item["candidate_hash"].present, attempt["candidate_hash"] == item["candidate_hash"],
                  item["authorization"]["state"] == "pending" else {
                return (.unknown, "Check status unconfirmed", "Review service check")
            }
            return (.you, "A check needs permission", "Review service check")
        case .prompt: return (.you, summary, "Open waiting session")
        case .folder: return (.you, summary, "Review project folder")
        case .providerCheck:
            if item["state"] == "delivery_unknown" { return (.unknown, "Delivery unconfirmed", "Open Agent checks") }
            return (group == .needsYou ? .you : .service, reason, "Open Agent checks")
        case .live, .task, .list:
            let fallback = group == .needsYou ? "Open Decisions" : group == .running ? "Open Sessions" : Self.openTask
            if case .live = focus, let ticket, let progress { owner = progress.ownerWithoutRequest(for: ticket.task) }
            return (owner, waitReason ?? progress?.reason, progress?.nextOperation(for: ticket) ?? fallback)
        }
    }

    static func request(_ item: J, identity: DesktopIdentity, project: J, ticket: WorkspaceTicket?,
                        session: J, permission: J, recovery: J = .null,
                        evidence: QueueRequestEvidence = QueueRequestEvidence(.null)) -> Self {
        let target = item["target"]
        let task = ticket?.task ?? .null
        let attempt = task["active_attempt"]
        var summary = ticket == nil ? item["action"]["label"].text : item["title"].text
        if let ticket, item["action"]["kind"] == "review_plan", target["phase"] == "awaiting_plan_approval" {
            summary = task.targetPlanLabel(ticket.targetNotice)
        }
        var row = Self(identity: identity, group: .needsYou, focus: .request(item.id, target),
                       project: project, ticket: ticket, item: item, summary: summary)
        let current = task["id"].matchesIdentifier(target["task_id"]) && task["project_id"].matchesIdentifier(target["project_id"])
        switch target["kind"].text {
        case "permission_request":
            let status = permissionStatus(target: target, request: permission, task: task, session: session)
            row.deadline = status.deadline
            row.coversPrompt = status.coversPrompt
            row.requestDate = status.created
            if permission["id"].matchesIdentifier(target["request_id"]), permission["revision"] == target["request_revision"],
               permission["delivery_state"].oneOf("unknown", "reserved", "deny_required") {
                row.waitReason = "Delivery unconfirmed · Don’t answer again"
            }
            row.requestVerified = status.coversPrompt && session["status"] == "running" && permission["role_generation_id"].present &&
                permission["state"] == "pending" && permission["delivery_state"] == "not_reserved" &&
                permission.fields["native_resolution"] == .null
        case "attempt":
            row.requestVerified = current && attempt["id"].matchesIdentifier(target["attempt_id"]) &&
                target["phase"].present && attempt.matches(target, "phase", "plan_hash", "candidate_hash")
        case "task":
            row.requestVerified = current && task["version"].number != nil && task["version"] == target["task_version"]
        case "session":
            row.requestVerified = current && attempt["id"].matchesIdentifier(target["attempt_id"]) && target["role_generation_id"].present &&
                session["id"].matchesIdentifier(target["session_id"]) && session.matches(target, "task_id", "attempt_id", "role_generation_id")
            if item.id.hasPrefix("native_prompt:") {
                let prompt = session["native_prompt"]
                row.requestVerified = row.requestVerified && session["status"] == "running" && session.promptMatchesCurrentRun &&
                    !prompt["dismissed"].flag && prompt["hook_event_id"].present && item.id == "native_prompt:" + prompt["hook_event_id"].text
                if row.requestVerified { row.requestDate = prompt["observed_at"].timestampDate }
            }
        case "role_settings":
            row.requestVerified = current && target["settings_revision"].number != nil && target["role"].present &&
                task["role_settings"].items.contains { $0["role"] == target["role"] && $0["revision"] == target["settings_revision"] }
        case "recovery_record":
            row.requestVerified = current && attempt["id"].matchesIdentifier(target["attempt_id"]) &&
                recovery["id"].matchesIdentifier(target["recovery_id"]) && recovery["state"] == "attention_required" &&
                recovery["attempt_id"] == target["attempt_id"] && (recovery["task_id"].isNull || recovery["task_id"] == task["id"])
        case "project_setup":
            row.requestVerified = project["id"].matchesIdentifier(target["project_id"]) && target.fields["setup_operation_id"] != nil &&
                project["trip"]["setup_operation_id"] == target["setup_operation_id"]
        case "diagnostics": row.requestVerified = true
        default: break
        }
        if row.requestVerified, target["kind"] != "permission_request", let ticket {
            row.requestOwner = evidence.owner(for: item, ticket: ticket)
        }
        return row
    }

    static func permissionStatus(target: J, request: J, task: J, session: J) -> (created: Date?, deadline: Date?, coversPrompt: Bool) {
        guard target["kind"] == "permission_request", request["id"].matchesIdentifier(target["request_id"]),
              (target["request_revision"].number ?? -1) >= 0, request["revision"] == target["request_revision"],
              request.matches(target, "project_id", "task_id", "attempt_id", "session_id") else { return (nil, nil, false) }
        let deadline = request["deadline_at"].timestampDate
        let created = request["created_at"].timestampDate
        guard request["actionable"].flag,
              task["id"].matchesIdentifier(target["task_id"]), task["project_id"].matchesIdentifier(target["project_id"]),
              task["active_attempt"]["id"].matchesIdentifier(target["attempt_id"]),
              session["id"].matchesIdentifier(target["session_id"]), session.matches(target, "task_id", "attempt_id")
        else { return (created, deadline, false) }
        let generation = request["role_generation_id"]
        return (created, deadline, request.fields["role_generation_id"] == .null || session["role_generation_id"].matchesIdentifier(generation))
    }

    static func live(_ ticket: WorkspaceTicket, identity: DesktopIdentity) -> Self {
        let run = QueueRun(identity: identity, project: ticket.project.id, task: ticket.id,
                           attempt: ticket.task["active_attempt"].id, repository: ticket.project["repository_identity"])
        return Self(identity: identity, group: .running, focus: .live(run), project: ticket.project,
                    ticket: ticket, item: .null, summary: ticket.teamLabel)
    }
}

extension QueueProgress.Owner {
    var displayName: String { self == .service ? "Argus Prime" : rawValue }
}

struct QueueFilters: Equatable {
    var search = ""
    var workflow = ""
    var priority: Int64?
    var status: QueueGroup?

    func matches(_ row: QueueEntry) -> Bool {
        if let status, status != row.group { return false }
        if let priority, row.ticket?.task["priority"].number != priority { return false }
        if !workflow.isEmpty, row.ticket?.workflow != workflow { return false }
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        if query.isEmpty || row.ticket?.matches(query) == true { return true }
        if case .live = row.focus, row.ticket?.sessions.contains(where: { $0.id.localizedCaseInsensitiveContains(query) }) == true {
            return true
        }
        let target = row.item["target"]
        return [row.title, row.subtitle, row.waitReason ?? "", row.id, row.item.id, row.item["reason"].text,
                row.project["repository_path"].text, row.item["check_id"].text, row.item["failed_request_id"].text,
                row.item["session_id"].text, row.ticket?.task["active_attempt"].id ?? "",
                target["request_id"].text, target["session_id"].text, target["recovery_id"].text]
            .contains { $0.localizedCaseInsensitiveContains(query) }
    }
}

extension WorkspaceTicket {
    var runSummary: String {
        let attempt = task["active_attempt"]
        if task["lifecycle"] == "done" && lane == .queued { return "Repair pending" }
        if task["lifecycle"] == "done" { return "Finished" }
        if !attempt.id.isEmpty { return "Attempted" }
        if task.fields["active_attempt"] == J.null && task["lifecycle"].oneOf("backlog", "ready", "cancelled", "ended") {
            return "Never started"
        }
        return "Run status unavailable"
    }
}

// Resolve the same start and scheduler evidence as taskWait without scanning the whole snapshot per row.
private struct QueueWaits {
    let starts, decisions, plans, ends, deliveries: [String: [J]]

    init(_ state: J) {
        starts = Dictionary(grouping: state["start_requests"].items) { $0["task_id"].text }
        decisions = Dictionary(grouping: state["decisions"].items) { $0["subject"]["task_id"].text }
        plans = Dictionary(grouping: state["workspace_plans"].items) { $0["task_id"].text }
        ends = Dictionary(grouping: state["task_end"].items) { $0["task_id"].text }
        deliveries = Dictionary(grouping: state["deliveries"].items) { $0["target"]["task_id"].text }
    }

    func plan(for task: J) -> J {
        plans[task.id]?.first {
            $0["task_id"].text.utf8.elementsEqual(task.id.utf8) && $0["version"] == task["version"]
        } ?? .null
    }

    func reason(for ticket: WorkspaceTicket, progress: QueueProgress) -> String? {
        let task = ticket.task
        if let rows = ends[ticket.id], rows.count == 1, let end = TaskEnd(rows[0], task: task), end.phase == .held {
            return end.row["reason"].text
        }
        if let start = starts[ticket.id]?.first, start["version"] == task["version"], start["reason"].present {
            return start["reason"].text
        }
        if let reason = progress.reason { return reason }
        if task.fields["active_attempt"] == .null {
            let decision = TicketQueueState(task: task, project: ticket.project, decisions: decisions[ticket.id] ?? []).decision
            let blocker = decision["primary_blocker"]
            if decision["disposition"] != "ready", blocker["code"].present,
               blocker["code"] == decision["reason_code"], blocker["message"].present { return blocker["message"].text }
        }
        let target = task.acceptedDeliveryTarget
        if target.deliveryTargetValid,
           let delivery = deliveries[ticket.id]?.first(where: { $0["target"].sameDeliveryTarget(target) }),
           delivery["state"] == "rework", delivery["reason"].present { return delivery["reason"].text }
        return nil
    }
}

@MainActor
extension DesktopModel {
    var queueRequests: [QueueEntry] {
        guard let identity else { return [] }
        let tickets = workspaceIndex.tickets
        let byID = Dictionary(tickets.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let projects = state["projects"].items
        let projectByID = Dictionary(projects.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let sessions = Dictionary(state["active_sessions"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let requests = Dictionary(state["permission_requests"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let recoveries = Dictionary(state["recovery"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let evidence = QueueRequestEvidence(state)
        var entries = [QueueEntry]()
        for item in state["attention"].items {
            let target = item["target"]
            let project = projectByID[target["project_id"].text] ?? .null
            let task = target["task_id"].text
            let ticket: WorkspaceTicket? = byID[task].flatMap { $0.project.id == project.id ? $0 : nil }
            if let ticket, item.isAutomaticWait || (item["action"]["kind"] == "review_plan" && ticket.task.automaticTaskStep != nil) {
                continue
            }
            let session = sessions[target["session_id"].text] ?? .null
            let row = QueueEntry.request(item, identity: identity, project: project, ticket: ticket,
                                         session: session, permission: requests[target["request_id"].text] ?? .null,
                                         recovery: recoveries[target["recovery_id"].text] ?? .null, evidence: evidence)
            entries.append(row)
        }
        return entries
    }

    var queueEntries: [QueueEntry] {
        guard let identity else { return [] }
        let tickets = workspaceIndex.tickets
        let projects = state["projects"].items
        var entries = queueRequests
        var covered = Set(entries.compactMap { $0.ticket?.id })
        var prompts = Set<String>()
        for row in entries {
            let target = row.item["target"]
            if row.coversPrompt || (row.ticket != nil && target["kind"] == "session") {
                prompts.insert(target["session_id"].text)
            }
        }
        let checkNames = Dictionary(state["trip_checks"].items.map { ($0.id, $0["check_key"].text) },
                                    uniquingKeysWith: { first, _ in first })
        let checks = Dictionary(grouping: state["trip_task_verification"].items.filter {
            $0.has("attempt_id", "check_id") && $0["authorization"]["source"] == "service_check" &&
                $0["authorization"]["action_state"] == "actionable" &&
                ($0["authorization"]["authorized"] == false || $0["authorization"]["state"] == "pending")
        }, by: { $0["attempt_id"].text })
        for batch in state["provider_validation"]["batches"].items {
            for check in batch["checks"].items {
                let status = check["state"]
                let group: QueueGroup
                if status.oneOf("delivery_unknown", "failed") { group = .needsYou }
                else if status == "running" { group = .running }
                else if status.oneOf("pending", "reserved", "cancel_requested") { group = .waiting }
                else { continue }
                let label = [check["model"].text, desktopWords(status.text)].filter { !$0.isEmpty }.joined(separator: " · ")
                entries.append(QueueEntry(identity: identity, group: group, focus: .providerCheck(batch.id, check.id),
                                          project: .null, ticket: nil, item: check, summary: label))
            }
        }
        for project in projects {
            let original = workspaceIndex.byProject[project.id]?.contains { $0.originalFolder && $0.column == .todo } == true
            if let issue = teamAccess(project, original: original).folderIssue {
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .folder(project.id),
                                          project: project, ticket: nil, item: .null, summary: issue))
            }
        }
        let waits = QueueWaits(state)
        var progress = [String: QueueProgress]()
        for ticket in tickets {
            let status = QueueProgress(task: ticket.task, decisions: waits.decisions[ticket.id] ?? [])
            progress[ticket.id] = status
            if let replacement = ReviewReplacement(task: ticket.task, in: state) {
                let revision = ticket.task["active_attempt"]["progression"]["revision"]
                let focus = QueueFocus.reviewer(ticket.id, replacement.binding, revision)
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: focus, project: ticket.project,
                                          ticket: ticket, item: replacement.binding, summary: replacement.stage + " · No verdict"))
                covered.insert(ticket.id)
            }
            for check in checks[ticket.task["active_attempt"].id] ?? [] {
                guard check.fields["task_id"] == nil || check["task_id"] == ticket.task["id"] else { continue }
                let name = checkNames[check["check_id"].text] ?? ""
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .serviceCheck(ticket.id, check),
                                          project: ticket.project, ticket: ticket, item: check,
                                          summary: name.isEmpty ? "Service check" : "Service check · " + name))
                covered.insert(ticket.id)
            }
            for session in ticket.sessions where session["status"] == "running" && !prompts.contains(session.id) &&
                !session["native_prompt"].isNull && !session["native_prompt"]["dismissed"].flag && session.promptMatchesCurrentRun {
                let prompt = session["native_prompt"]
                let run: J = [session["role_generation_id"], session["attempt_id"], session["transcript_epoch"],
                              prompt["hook_event_id"], prompt["observed_at"]]
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .prompt(session.id, run),
                                          project: ticket.project, ticket: ticket, item: session,
                                          summary: "Check the \(desktopWords(session["role"].text)) terminal",
                                          requestDate: prompt["observed_at"].timestampDate))
                covered.insert(ticket.id)
            }
            if ticket.lane == .attention && !covered.contains(ticket.id) {
                entries.append(QueueEntry(identity: identity, group: .needsYou, focus: .task(ticket.id),
                                          project: ticket.project, ticket: ticket, item: .null, summary: ticket.status,
                                          waitReason: waits.reason(for: ticket, progress: status)))
                covered.insert(ticket.id)
            }
            if hasQueueTerminal(ticket) {
                entries.append(.live(ticket, identity: identity))
                continue
            }
            guard !covered.contains(ticket.id) else { continue }
            let group: QueueGroup
            switch ticket.lane {
            case .attention: continue
            case .draft, .queued: group = .waiting
            case .done: group = .done
            case .running:
                group = status.reason != nil || status.waitingSince != nil ? .waiting : .running
            }
            var wait = group == .waiting ? waits.reason(for: ticket, progress: status) : nil
            var summary = wait ?? ticket.status
            if group == .waiting, ticket.task.isolatedTask {
                let plan = waits.plan(for: ticket.task)
                if ticket.task["lifecycle"].oneOf("backlog", "ready") && plan["reserved_base"].present {
                    if let issue = state.workspaceRunIssue(for: ticket.task) {
                        wait = issue
                        summary = issue + " · " + summary
                    } else {
                        summary = "Fresh plan · " + summary
                    }
                } else if plan["needs_review"].flag {
                    wait = plan.workspaceReason ?? "Review workspace changes"
                    summary = "Review workspace changes · " + summary
                }
                if plan["branch"].present { summary += " · Starting branch · " + plan["branch"].text }
            }
            entries.append(QueueEntry(identity: identity, group: group, focus: .task(ticket.id),
                                      project: ticket.project, ticket: ticket, item: .null, summary: summary, waitReason: wait))
        }
        for index in entries.indices {
            entries[index].progress = progress[entries[index].taskID]
        }
        return TaskAttention(state: state, tickets: tickets).orderedQueue(entries)
    }

    func hasQueueTerminal(_ ticket: WorkspaceTicket) -> Bool {
        ticket.sessions.contains {
            $0["status"] == "running" && $0["setup_operation_id"].isNull &&
                preparationWatch($0, projectID: ticket.project.id) != nil
        }
    }
}

@MainActor
struct FocusQueue: View {
    @ObservedObject var model: DesktopModel
    let connected: Bool
    @Environment(\.studio) private var studio
    @State private var sidebarHidden = false
    @MacSetting("queue.sidebar.width.comfortable") private var comfortableWidth: Double?
    @MacSetting("queue.sidebar.width.trim") private var trimWidth: Double?
    @MacSetting("queue.sidebar.width.compact") private var compactWidth: Double?
    @MacSetting("queue.sidebar.width.dense") private var denseWidth: Double?

    private var savedWidth: Binding<Double?> {
        switch studio.density {
        case .comfortable: return $comfortableWidth
        case .trim: return $trimWidth
        case .compact: return $compactWidth
        case .dense: return $denseWidth
        }
    }

    private var filters: QueueFilters { model.ticketFilters.queue }

    var body: some View {
        let entries = model.queueEntries
        let nextRequests = QueueEntry.nextRequests(entries, in: model.state, identity: model.identity)
        let visible = entries.filter { $0.belongs(to: model.workspaceProjectID) && filters.matches($0) }
        let selected = visible.first {
            $0.focus == model.queueFocus && $0.taskID == model.taskID && $0.projectID == model.projectID
        }
        let origin = model.binding
        let overview = studio.reading != nil && selected == nil && !visible.isEmpty
        WorkspaceSplit(name: "Queue sidebar", fraction: studio.metrics.queueSidebarFraction,
                       bounds: studio.metrics.queueSidebarBounds, minimumDetail: 480,
                       savedWidth: savedWidth, hidden: $sidebarHidden, controlsDisabled: !model.terminalOwner.isEmpty,
                       sidebarOnly: overview) {
            QueueSidebar(model: model, rows: visible, nextRequests: nextRequests, total: entries.count,
                         selected: selected, overview: overview, hidden: $sidebarHidden, origin: origin)
        } detail: {
            if let selected {
                QueueDetail(model: model, row: selected, revision: origin.revision)
                    .id(selected.id)
            } else {
                empty(visible: visible, total: entries.count)
            }
        }
        .foregroundColor(studio.colors.text).background(studio.colors.paper)
        .reviewTicketFolder(model, project: model.project)
        .onChange(of: model.workspaceProjectID) { _ in sidebarHidden = false }
        .onChange(of: model.queueFocus) { focus in
            if focus == .list { sidebarHidden = false }
        }
        .onChange(of: selected?.focus) { focus in
            if focus == nil, model.binding == origin, origin.queue != nil, origin.queue != .list {
                model.clearQueueSelection()
            }
        }
    }

    private func empty(visible: [QueueEntry], total: Int) -> some View {
        ScrollView {
            emptyActions(visible: visible, total: total)
        }
    }

    private func emptyActions(visible: [QueueEntry], total: Int) -> some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if connected, total == 0, filters == QueueFilters(), model.identity != nil,
               !model.reconnecting, model.pending == nil, !model.hasOlderJournal,
               model.storageAvailable, model.formsAvailable, !model.workspaceIndex.restoreHeld {
                StudioArtwork(artwork: .lookout, size: 76)
            }
            if model.state["projects"].items.isEmpty {
                Text("Add your first project").font(studio.title)
                Text("Choose a Git folder on this Mac to review its branch and local changes.")
                Button("Add project…") { model.addProject() }.desktopAction(.primary)
            } else if !visible.isEmpty {
                Text("Choose an item").font(studio.title)
                Text("Select a request or task to see its details.")
            } else if total > 0 || filters != QueueFilters() {
                Text("No matching items").font(studio.title)
                Button("Show all projects and clear filters") {
                    model.openQueue(project: "")
                    if model.workspaceProjectID.isEmpty && model.queueFocus == .list {
                        model.ticketFilters.queue = QueueFilters()
                    }
                }.desktopAction(.secondary)
            } else {
                Text("Queue").font(studio.title)
                Text("No tasks or requests are listed. Review projects, drafts and setup in Tasks.")
                Button("Open Tasks") { model.filterWorkspace(model.visibleProjectID) }.desktopAction(.secondary)
            }
            Button("Sessions and permissions") {
                model.openOverview(.sessions, revision: model.state["revision"].text, project: model.visibleProjectID)
            }.desktopAction(.navigation)
        }.padding(studio.inset).frame(maxWidth: .infinity, alignment: .topLeading)
    }
}

@MainActor
private struct QueueDetail: View {
    @ObservedObject var model: DesktopModel
    let row: QueueEntry
    let revision: String
    @Environment(\.studio) private var studio

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        if let task = model.queueWatchTaskID, task == row.taskID, case .live = row.focus {
            VStack(alignment: .leading, spacing: studio.gap) {
                heading.padding(.horizontal, studio.inset).padding(.top, studio.gap)
                RunningTerminals(model: model, taskID: task)
            }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else if let ticket = row.ticket, let target = context.queueReviewTarget(row) {
            QueueReview(context: context, row: row, target: target) {
                heading
            } details: {
                TaskPlaces(state: model.state, task: ticket.task)
                LocalReviewCommits(model: model, task: ticket.task)
                if case .request(let id, _) = row.focus {
                    requestDetails(id)
                }
                taskLinks(ticket)
            }.id(target.key)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: studio.inset) {
                    heading
                    if let ticket = row.ticket {
                        taskDetail(ticket)
                    } else if case .providerCheck(let batch, let id) = row.focus {
                        Text(verbatim: row.summary).font(.headline)
                        if row.item["reason"].present { Text(verbatim: row.item["reason"].text).textSelection(.enabled) }
                        Text(verbatim: "Batch \(batch)\nCheck \(id)").font(.callout.monospaced()).textSelection(.enabled)
                        Text("Open Earlier checks that need attention to refresh a check or review cancellation.")
                        Button("Open Agent checks") {
                            model.openOverview(.diagnostics, revision: revision, project: "")
                            if model.page == .diagnostics { model.diagnosticSection = .agents }
                        }.desktopAction(.primary)
                        Button("AI tools") { model.openSettings(.tools) }.desktopAction(.navigation)
                    } else if case .folder = row.focus {
                        Text(verbatim: row.summary).textSelection(.enabled)
                        Button("Review project folder") {
                            model.openOverview(.projects, revision: revision, project: row.projectID)
                            if model.page == .projects && model.projectID == row.projectID {
                                model.projectSetupPanel = "Repository"
                            }
                        }.desktopAction(.primary)
                    } else {
                        ProjectNotice(model: model, item: row.item, revision: revision, focused: true)
                        if row.item["target"].isNull {
                            Button("Open Diagnostics") { model.navigate(.diagnostics) }.desktopAction(.secondary)
                        }
                    }
                }.padding(studio.inset + 6).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var heading: some View {
        let owner = row.project["display_name"].text
        let agent = row.ticket?.teamLabel ?? ""
        let label = [owner, agent].filter { !$0.isEmpty }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                if studio.reading != nil {
                    Button { model.clearQueueSelection() } label: {
                        Label("Full queue", systemImage: "chevron.left")
                    }.desktopAction(.navigation).fixedSize().disabled(!model.terminalOwner.isEmpty)
                        .help("Close this item and show the full-width Queue list")
                }
                Text(verbatim: label.isEmpty ? "Argus Prime" : label).foregroundColor(studio.muted)
                    .lineLimit(model.queueWatchTaskID == nil ? nil : 2)
                Spacer()
                if row.ticket != nil {
                    Menu("Task") {
                        Button("Open task") { open(.inbox) }
                        Button("Decisions") { open(.decisions) }
                        Button("Sessions and permissions") { open(.sessions) }
                        Button("Task settings") { open(.tickets) }
                        Button("History") { open(.history) }
                        Button("Copy task ID") {
                            model.preferences.copy(row.taskID)
                        }
                    }.fixedSize().disabled(!model.terminalOwner.isEmpty)
                }
            }
            Text(verbatim: row.title).font(studio.title).accessibilityAddTraits(.isHeader)
                .lineLimit(model.queueWatchTaskID == nil ? nil : 2).textSelection(.enabled).help(row.title)
            if let ticket = row.ticket {
                TargetReviewEntry(model: model, task: ticket.task)
                if model.queueWatchTaskID == nil {
                    VStack(alignment: .leading, spacing: 8) {
                        if let number = row.requestNumber { Text("Request \(number)").fontWeight(.medium) }
                        if let date = row.requestDate { Text(verbatim: "Requested " + date.formatted()) }
                        if let deadline = row.deadline {
                            PermissionDeadline(deadline: deadline) { now in
                                Text(verbatim: (deadline <= now ? "Expired · " : "Permission deadline · ") + deadline.formatted())
                            }
                        }
                        TaskOwner(context: DecisionContext(model, page: .inbox), row: row)
                    }.folioPanel()
                }
            }
            if case .live = row.focus, let ticket = row.ticket {
                HStack {
                    Text(verbatim: ticket.status).foregroundColor(studio.muted).lineLimit(2)
                    Spacer()
                    Button("Session details") { open(.sessions) }.disabled(!model.terminalOwner.isEmpty)
                    Button("Task controls") { open(.decisions) }.disabled(!model.terminalOwner.isEmpty)
                    if model.queueWatchTaskID == ticket.id, let end = model.state.taskEnd(for: ticket.task),
                       end.review(in: model.state, task: ticket.task, project: ticket.project) != nil {
                        EndTaskControls(model: model, task: ticket.task, project: ticket.project).reviewButton(end)
                            .help(model.endEditBlock ?? "Review ending this task")
                    }
                }
            }
        }
    }

    @ViewBuilder private func taskDetail(_ ticket: WorkspaceTicket) -> some View {
        if row.group == .waiting || ticket.task["lifecycle"] == "ready" {
            WorkspacePlanSummary(model: model, task: ticket.task)
        } else {
            TaskPlaces(state: model.state, task: ticket.task)
        }
        switch row.focus {
        case .request(let id, let target):
            if row.group != .waiting && ticket.task["lifecycle"] != "ready" {
                LocalReviewCommits(model: model, task: ticket.task)
            }
            Text(verbatim: row.summary).font(.title3.bold()).textSelection(.enabled)
            if row.item["action"]["kind"] == "answer_question", target["kind"] == "session",
               model.state.resolves(target), target["attempt_id"] == ticket.task["active_attempt"]["id"] {
                QueueQuestion(model: model, target: target)
                    .id([target["attempt_id"].text, target["session_id"].text, target["role_generation_id"].text])
            }
            if row.item["action"]["kind"] == "review_result" {
                Text("The current result can’t be verified here. Refresh or open Decisions to review the saved evidence.")
                    .foregroundColor(studio.colors.warning)
            }
            if !target.isNull && model.state.resolves(target) {
                Button(row.requestAction) {
                    model.openQueueDecision(row.item, revision: revision)
                }.desktopAction(.primary).disabled(!model.terminalOwner.isEmpty)
            } else {
                Label("This request has no current action. Refresh or inspect its history.", systemImage: "info.circle")
            }
            requestDetails(id)
        case .reviewer(_, let binding, let saved):
            if let replacement = ReviewReplacement(task: ticket.task, in: model.state), replacement.binding == binding,
               ticket.task["active_attempt"]["progression"]["revision"] == saved {
                Label(replacement.stage, systemImage: "exclamationmark.triangle").font(.title3.bold())
                Text(verbatim: replacement.failure)
                Text("You can wait or review the cost and authorize one independent reviewer for the saved result.")
                Text(verbatim: "Failed request · " + row.item["failed_request_id"].text).textSelection(.enabled)
                ReviewReplacementLink(context: DecisionContext(model, page: .inbox), binding: binding, revision: saved)
            }
        case .serviceCheck:
            Text(verbatim: row.summary).font(.title3.bold())
            Text("Argus Prime runs this check. Review the command and folder before you decide.")
            Text(verbatim: row.item["check_id"].text).font(.callout.monospaced()).textSelection(.enabled)
            Button("Review service check") { open(.decisions) }.desktopAction(.primary)
        case .prompt:
            Text(verbatim: row.summary).font(.title3.bold())
            Button("Open waiting session") {
                guard model.state.row("active_sessions", row.item.id) == row.item else {
                    model.showError(DesktopError.stale.localizedDescription)
                    return
                }
                model.openOverview(.sessions, revision: revision, project: row.projectID, task: ticket.id, session: row.item.id)
            }.desktopAction(.primary)
        case .task:
            Text(verbatim: ticket.status).font(.title3.bold())
            if let end = model.state.taskEnd(for: ticket.task), end.hasIntent {
                if end.row["reason"].present { Text(verbatim: end.row["reason"].text).textSelection(.enabled) }
            } else if ticket.task["lifecycle"] == "ready" {
                waiting(ticket)
            } else if ticket.task["description"].present {
                Text(verbatim: ticket.task["description"].text).textSelection(.enabled)
            }
            if row.group == .needsYou {
                Button("Open Decisions") { open(.decisions) }.desktopAction(.primary)
            } else {
                Button("Open task") { open(.inbox) }.desktopAction(.primary)
            }
        case .live, .folder, .list, .providerCheck:
            Text("Live output is unavailable. Open Sessions to check recorded activity.")
        }
        taskLinks(ticket)
    }

    @ViewBuilder private func requestDetails(_ id: String) -> some View {
        HeldTasks(model: model, item: row.item, revision: revision)
        StudioDisclosure("Request details") {
            Text(verbatim: id).font(.callout.monospaced()).textSelection(.enabled)
            let target = row.item["target"]
            if target["request_id"].present {
                Text(verbatim: "Request · " + target["request_id"].text).textSelection(.enabled)
            }
            if target["session_id"].present {
                Text(verbatim: "Session · " + target["session_id"].text).textSelection(.enabled)
            }
            if row.item["reason"].present && row.item["action"]["kind"] == "review_result" {
                Text(verbatim: row.item["reason"].text).textSelection(.enabled)
            }
            if row.item["details"].present {
                Text(verbatim: row.item["details"].text).textSelection(.enabled)
            }
        }
    }

    @ViewBuilder private func taskLinks(_ ticket: WorkspaceTicket) -> some View {
        Divider()
        let plan = model.state.workspacePlan(for: ticket.task)
        let run = ticket.task["lifecycle"].oneOf("backlog", "ready") && plan["reserved_base"].present
            ? "Previous run in History" : ticket.runSummary
        Text(verbatim: run + " · " + ticket.location).foregroundColor(studio.muted)
        HStack {
            if row.group == .needsYou {
                Button("Open task") { open(.inbox) }.desktopAction(.navigation)
            }
            Button("Sessions and permissions") { open(.sessions) }.desktopAction(.navigation)
            Button("History") { open(.history) }.desktopAction(.navigation)
        }
    }

    @ViewBuilder private func waiting(_ ticket: WorkspaceTicket) -> some View {
        let tickets = model.workspaceIndex.byProject[ticket.project.id] ?? []
        let queue = ProjectQueue(tickets)
        let preview = QueuePreview(model: model, project: ticket.project)
        if let row = preview.rows.first(where: { $0.id == ticket.id }) {
            Text(verbatim: row.reason).textSelection(.enabled)
        }
        if let earlier = queue.earlierTask(for: ticket, decisions: model.state["decisions"].items) {
            Button("Open earlier task · \(earlier.task["title"].text)") {
                model.openOverview(.inbox, revision: revision, project: ticket.project.id, task: earlier.id)
            }.desktopAction(.navigation)
        }
    }

    private func open(_ page: DesktopPage) {
        guard row.identity == model.identity, row.focus == model.queueFocus, row.taskID == model.taskID,
              row.projectID == model.projectID else { model.showError(DesktopError.stale.localizedDescription); return }
        model.openOverview(page, revision: revision, project: row.projectID, task: row.taskID)
        if page == .sessions, model.page == .sessions, model.taskID == row.taskID,
           model.projectID == row.projectID, model.sessionID.isEmpty, model.target.isNull {
            model.sessionTab = 1
        }
    }
}

@MainActor
private struct QueueQuestion: View {
    @ObservedObject var model: DesktopModel
    let target: J
    @State private var report: J = .null
    @State private var unavailable = false

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        let input = report["current_input"]
        let current = report["content_revision"] == context.attempt["content_revision"] &&
            report["attempt_id"] == target["attempt_id"] && report["task_id"] == target["task_id"]
        Group {
            if current && input["state"] == "available" && input["kind"] == "question" &&
                (input["role"] != "manager" || input["role_generation_id"] == target["role_generation_id"]) {
                Text(verbatim: input["report"]["summary"].text).font(.title3).textSelection(.enabled)
            } else if unavailable || current || context.attempt["id"] != target["attempt_id"] {
                Text("Open Decisions to check the saved question and available replies.")
            } else {
                ProgressView("Loading the question…").controlSize(.small)
            }
        }
        .task(id: context.state["revision"].text) {
            guard !current, context.attempt.id == target["attempt_id"].text else { return }
            do {
                report = try await context.readReports()
                unavailable = false
            } catch {
                if !Task.isCancelled { unavailable = true }
            }
        }
    }
}
