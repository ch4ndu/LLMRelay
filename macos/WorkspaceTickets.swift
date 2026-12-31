import SwiftUI

enum TicketLane {
    case draft, queued, running, attention, done

    var symbol: String {
        switch self {
        case .draft: return "square.and.pencil"
        case .queued: return "clock"
        case .running: return "play.circle"
        case .attention: return "bell"
        case .done: return "checkmark.circle"
        }
    }

    var color: Color {
        switch self {
        case .draft, .queued: return .secondary
        case .running: return .blue
        case .attention: return .orange
        case .done: return .green
        }
    }
}

let teamSetupHint = "Ready to check the team."

func unfinishedTeamSetup(task: J, project: J, decision: J) -> Bool {
    guard !project.id.isEmpty, task["project_id"].text == project.id, task["lifecycle"] == "backlog",
          task["workflow"]["family"] != "single_agent" else { return false }
    if project["trip"]["readiness"] != "ready" { return true }
    let observed = decision["observed_revision"]
    return decision["subject"]["task_id"].text == task.id && decision["subject"]["project_id"].text == project.id &&
        observed["task_version"] == task["version"] &&
        (observed["project_version"].isNull || observed["project_version"] == project["version"]) &&
        decision["primary_blocker"]["code"] == "task.project_ready"
}

// Build the two views from one service revision. A ticket can have multiple
// decisions, in service precedence order, and a notice may have no ticket.
struct WorkspaceIndex {
    let tickets: [WorkspaceTicket]
    let access: [String: TeamAccess]
    let notices: [J]
    let byProject: [String: [WorkspaceTicket]]
    let attentionCounts: [String: Int]
    let runningProjects: Set<String>
    let restoreHeld: Bool

    init(_ state: J) {
        restoreHeld = state["decisions"].items.contains {
            $0["subject"]["recovery_id"] == "database-restore-hold" && $0["disposition"] != "terminal"
        }
        let projects = Dictionary(state["projects"].items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let sessions = state["active_sessions"].items
        let attempts = Dictionary(grouping: sessions, by: { $0["attempt_id"].text })
        let decisions = Dictionary(grouping: state["decisions"].items, by: { $0["subject"]["task_id"].text })
        let items = state["attention"].items
        let starts = Dictionary(grouping: state["start_requests"].items, by: { $0["task_id"].text })
        let ends = Dictionary(grouping: state["task_end"].items, by: { $0["task_id"].text })
        // Keep the provider’s disposable test out of the user's queue. Its
        // permission requests remain visible in notices and session controls.
        let probes = state.agentCheckTaskIDs
        let rows = state["tasks"].items.filter { !$0["archived"].flag && !probes.contains($0.id) }
        let tasks = Dictionary(rows.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var actions = [String: [J]]()
        var other = [J]()
        for item in items {
            let target = item["target"]
            guard let task = tasks[target["task_id"].text], task["project_id"] == target["project_id"],
                  projects[task["project_id"].text] != nil else {
                other.append(item)
                continue
            }
            if item.isAutomaticWait || (item["action"]["kind"] == "review_plan" && task.automaticTaskStep != nil) { continue }
            actions[task.id, default: []].append(item)
        }
        notices = other
        let access = projects.mapValues { TeamAccess(state: state, project: $0) }
        self.access = access
        let deliveries = Dictionary(grouping: state["deliveries"].items, by: { $0["target"]["task_id"].text })
        let targets = Dictionary(grouping: state["target_notices"].items, by: { $0["task_id"].text })
        tickets = rows.map { task in
            let attemptID = task["active_attempt"].id
            let related = (attempts[attemptID] ?? []).filter {
                !attemptID.isEmpty && $0["task_id"].text == task.id && $0["setup_operation_id"].isNull
            }
            let project = projects[task["project_id"].text] ?? .null
            let evidence = decisions[task.id] ?? []
            let decision = TicketQueueState(task: task, project: project, decisions: evidence).decision
            let blocker = decision["primary_blocker"]
            let wait = blocker["code"] == decision["reason_code"] && blocker["message"].present ? blocker["message"].text : nil
            return WorkspaceTicket(task: task, project: project,
                                   sessions: related, action: actions[task.id]?.first ?? .null,
                                   attentionItems: actions[task.id] ?? [],
                                   draftDecision: evidence.first { $0["reason_code"] == "task.backlog_readiness" } ?? .null,
                                   access: access[task["project_id"].text], waitReason: wait,
                                   start: starts[task.id]?.first ?? .null,
                                   end: ends[task.id]?.first.flatMap { TaskEnd($0, task: task) },
                                   deliveries: deliveries[task.id] ?? [], parked: state.parkedTask(task),
                                   targetNotice: targets[task.id]?.first { $0.isTargetNotice(for: task) } ?? .null)
        }
        byProject = Dictionary(grouping: tickets, by: { $0.project.id })
        runningProjects = Set(tickets.filter { $0.liveCount > 0 }.map { $0.project.id })
        var counts = [String: Int]()
        for ticket in tickets where ticket.attentionCount > 0 {
            counts[ticket.project.id, default: 0] += ticket.attentionCount
        }
        for notice in notices {
            let target = notice["target"]
            let owner = target["kind"] == "permission_request"
                ? state.permissionOwner(state.row("permission_requests", target["request_id"].text)) : nil
            counts[owner?.project.id ?? target["project_id"].text, default: 0] += 1
        }
        counts[""] = counts.values.reduce(0, +)
        attentionCounts = counts
    }
}

struct WorkspaceTicket: Identifiable {
    let task: J
    let project: J
    let sessions: [J]
    let attentionItems: [J]
    var attentionCount: Int { max(attentionItems.count, lane == .attention ? 1 : 0) }
    let targetNotice: J
    let parked: Bool
    let lane: TicketLane
    let status: String
    let lastActivity: Date?
    var id: String { task.id }
    var statusColor: Color { status == "Your review" ? .purple : lane.color }
    var statusSymbol: String { status == "Your review" ? "eye" : lane.symbol }
    var workflow: String { task["workflow"]["family"] == "single_agent" ? "Single agent" : "TRIP" }
    var liveCount: Int { sessions.filter { $0["status"] == "running" }.count }
    var originalFolder: Bool { task.mainCheckout }
    var location: String { originalFolder ? "Original folder · Legacy" : "Separate workspace" }
    var teamLabel: String {
        let name = task["role_overrides"]["_preset"]["name"].text
        return workflow + " · " + (name.isEmpty ? provider : name)
    }

    var timestamp: String {
        guard let date = lastActivity else { return "" }
        return Calendar.current.isDateInToday(date)
            ? date.formatted(date: .omitted, time: .shortened)
            : date.formatted(.dateTime.month(.abbreviated).day().year(.twoDigits))
    }

    func matches(_ query: String) -> Bool {
        query.isEmpty || [task["title"].text, task["description"].text, id,
                          project["display_name"].text, status, teamLabel, provider, location]
            .contains { $0.localizedCaseInsensitiveContains(query) }
    }

    var provider: String {
        let active = sessions.filter { $0["status"] == "running" }
        var providers = Set((active.isEmpty ? sessions : active).map { $0["provider"].text })
        if providers.isEmpty {
            if task["workflow"]["family"] == "single_agent" {
                providers.insert(task["workflow"]["selected_profile_revision"]["provider"].text)
            } else {
                for role in RunRole.tripOrder {
                    let setting = task["role_settings"].items.filter { $0["role"].text == role }.max {
                        ($0["revision"].number ?? 0) < ($1["revision"].number ?? 0)
                    }
                    let override = task["role_overrides"][role]
                    let fallback = override.isNull ? project["settings"]["roles"][role] : override
                    providers.insert((setting?["config"] ?? fallback)["provider"].text)
                }
            }
        }
        providers.remove("")
        if providers.count > 1 { return "Multiple providers" }
        if providers.isEmpty && lane == .draft { return "No provider set" }
        return Self.providerName(providers.first)
    }

    static func providerName(_ provider: String?) -> String {
        switch provider {
        case "agy": return "AGY"
        case "codex": return "Codex"
        case "claude": return "Claude Code"
        default: return provider ?? "Provider unknown"
        }
    }

    init(task: J, project: J, sessions: [J], action: J, attentionItems: [J] = [], draftDecision: J = .null, access: TeamAccess? = nil,
         waitReason: String? = nil, start: J = .null, end: TaskEnd? = nil, deliveries: [J] = [], parked: Bool = false,
         targetNotice: J = .null) {
        self.targetNotice = targetNotice
        self.parked = parked
        self.task = task
        self.project = project
        self.sessions = sessions
        self.attentionItems = attentionItems
        let classification = Self.classify(task, project, action, sessions, draftDecision, access, targetNotice)
        if let end, end.hasIntent {
            lane = end.phase == .stopping ? .running : end.phase == .ended ? .done : .attention
            status = end.phase.label
        } else if task.mainCheckout && task["lifecycle"].oneOf("backlog", "ready") && task["active_attempt"].isNull {
            lane = classification.0
            status = task["lifecycle"] == "backlog" ? "Draft · Review workspace" : "On hold · Separate workspace required"
        } else if classification.0 == .done, task.acceptedDeliveryTarget.deliveryTargetValid {
            let target = task.acceptedDeliveryTarget
            let delivery = deliveries.first { $0["target"].sameDeliveryTarget(target) } ?? .null
            if delivery["state"] == "rework" {
                lane = .queued
                status = waitReason ?? (delivery["reason"].present ? delivery["reason"].text : "Changes requested · Waiting for repair")
            } else {
                lane = .done
                status = task.acceptedResultLabel(delivery, notice: targetNotice)
            }
        } else if parked && classification.0 == .running {
            lane = .queued
            status = waitReason ?? (task["progress"]["waiting_reason"].present ? task["progress"]["waiting_reason"].text : "Waiting · Workspace reserved")
        } else {
            lane = classification.0
            if lane == .queued, start["version"] == task["version"], start["reason"].present {
                status = "Start requested · " + start["reason"].text
            } else if lane == .queued, let waitReason {
                status = task["task_access"]["state"] == "active" ? task["task_access"].accessTitle + " · " + waitReason : waitReason
            } else {
                status = classification.1
            }
        }
        let progress = task["progress"]
        let times = [progress["last_meaningful_at"].timestampDate, progress["waiting_since"].timestampDate,
                     task["active_attempt"]["human_acceptance_at"].timestampDate, task.serviceAcceptanceDate]
        lastActivity = (times + sessions.map { $0["updated_at"].timestampDate }).compactMap { $0 }.max()
    }

    private static func classify(_ task: J, _ project: J, _ item: J, _ sessions: [J], _ draftDecision: J, _ access: TeamAccess?,
                                 _ notice: J) -> (TicketLane, String) {
        let lifecycle = task["lifecycle"].text
        let phase = task["active_attempt"]["phase"].text
        let attention = task["attention"].text
        let run = task["workflow"]["run"]
        let stage = run["stage"].text
        let active = sessions.filter { $0["status"] == "running" }
        if task.mainCheckout && (phase == "awaiting_plan_approval" || phase == "awaiting_implementation_authorization") &&
            !task["lifecycle"].oneOf("done", "cancelled", "ended") {
            return (.attention, "On hold · Separate workspace required")
        }
        let deciding = task.isolatedTask && lifecycle == "awaiting_review" && phase == "awaiting_human_review" &&
            task["task_access"]["status"]["state"] == "deciding"
        if !item.isNull && !(item["action"]["kind"] == "review_plan" && task.automaticTaskStep != nil) &&
            !(item["action"]["kind"] == "review_result" && deciding) {
            switch item["action"]["kind"].text {
            case "review_plan" where phase == "awaiting_plan_approval": return (.attention, task.targetPlanLabel(notice))
            case "review_plan" where phase == "awaiting_implementation_authorization": return (.attention, "Allow file changes")
            case "review_result" where phase == "awaiting_checks": return (.attention, "Review checks")
            case "review_result": return (.attention, "Your review")
            default: return (.attention, item["title"].text)
            }
        }
        if lifecycle == "cancelled" { return (.done, "Cancelled") }
        if lifecycle == "done" { return (.done, stage == "probe_evidence_recorded" ? "Agent test complete" : "Done") }
        if task["permission_waiting"].flag { return (.attention, "Review request") }
        if active.contains(where: { !$0["native_turn"]["failure"].isNull }) { return (.attention, "Agent turn stopped") }
        if active.contains(where: { !$0["native_prompt"].isNull && !$0["native_prompt"]["dismissed"].flag }) {
            return (.attention, "Check the agent’s terminal")
        }
        if task["task_access"]["state"] == "blocked" { return (.attention, task["task_access"].accessTitle + " blocked") }
        if let step = task.automaticTaskStep { return (.running, step) }
        switch attention {
        case "paused": return (.attention, "Paused")
        case "pause_requested": return (.running, "Pausing")
        case "queued_capacity": return (.queued, task["progress"]["waiting_reason"].present ? task["progress"]["waiting_reason"].text : "Waiting for capacity")
        case "run_next_requested": return (.queued, "Preparing")
        case "needs_input": return (.attention, "Needs your input")
        case "needs_human_review" where !deciding: return (.attention, "Your review")
        case "needs_review_budget", "needs_recovery", "resume_failed", "restart_parked", "blocked":
            return (.attention, desktopWords(attention).capitalized)
        default: break
        }
        if lifecycle == "backlog" {
            if let access, access.applies(to: task, project: project) {
                if !access.folderChanged, project.hasLocalTeamChecks, task["workflow"]["family"] == "trip",
                   task["workspace_mode"] == "isolated_worktree" {
                    return (.draft, "Draft · Check task settings before queueing")
                }
                return (.draft, "Draft · " + access.forTicket(task, project: project).hint)
            }
            let blocked = unfinishedTeamSetup(task: task, project: project, decision: draftDecision)
            return (.draft, blocked ? "Draft · " + teamSetupHint : "Draft")
        }
        if lifecycle == "ready" {
            if task["task_access"]["state"] == "active" {
                let access = task["task_access"]
                return (.queued, access.waitsForStart && project["queue_paused"].flag
                        ? "Queued · Authorized, waiting for your Start" : "Queued · " + access.accessTitle)
            }
            return (.queued, project["queue_paused"].flag ? "Queued · Manual mode" : "Queued")
        }
        if task["progress"]["reason_code"] == "workflow.checks_held" { return (.running, "Checks on hold") }
        if deciding { return (.running, "Checking the result for local acceptance") }
        switch stage.isEmpty ? phase : stage {
        case "planning" where task["workflow"]["family"] != "single_agent":
            return (.running, task.targetPlanLabel(notice, waiting: true))
        case "plan_review": return (.running, "Waiting for plan review")
        case "awaiting_plan_approval": return (.attention, task.targetPlanLabel(notice))
        case "awaiting_implementation_authorization": return (.attention, "Allow file changes")
        case "awaiting_human" where !run["probe_admission_id"].isNull: return (.running, "Saving test result")
        case "awaiting_human", "awaiting_human_review": return (.attention, "Your review")
        case "needs_action", "review_blocked", "blocked": return (.attention, desktopWords(stage.isEmpty ? phase : stage).capitalized)
        case "awaiting_review": return (.running, "Waiting for independent review")
        case "implementation":
            if active.contains(where: { $0["role"] == "implementer" }) { return (.running, "Making changes") }
            return (.running, task["active_attempt"]["candidate_hash"].isNull ? "Preparing the next step" : "Waiting for code review")
        case "checks": return (.running, "Running checks")
        case "final_review": return (.running, "Checking the result")
        case "manager_handoff": return (.running, "Preparing result")
        default:
            let code = [stage, phase, lifecycle].first { !$0.isEmpty } ?? "unknown"
            return (.running, desktopWords(code).capitalized)
        }
    }
}

extension J {
    func acceptedResultLabel(_ delivery: J, notice: J) -> String {
        let progression = self["active_attempt"]["progression"]
        let replacement = self["workflow"]["family"] != "single_agent" && notice["state"] == "successor"
        let acceptance = serviceAcceptanceLabel ?? progression.acceptanceLabel ?? "Accepted locally"
        let prefix = replacement ? "Replacement · " : ""
        if delivery.isNull { return prefix + acceptance }
        let reason = delivery["reason"]
        if delivery["state"] == "local" {
            if !reason.present { return prefix + acceptance }
            return prefix + (progression.exceptionAccepted ? acceptance + " · " : "") + reason.text
        }
        if delivery["state"] == "merged" {
            return prefix + "PR merge confirmed" + (reason.present ? " · " + reason.text : "")
        }
        return prefix + delivery.deliveryLabel
    }

    var serviceAcceptanceLabel: String? {
        acceptedByService ? "Accepted by Argus Prime on this Mac" : nil
    }

    var isAutomaticWait: Bool {
        let target = self["target"]
        return target["kind"] == "task" && ["queued_capacity", "run_next_requested", "pause_requested"].contains {
            id == "task:\(target["task_id"].text):\($0)"
        }
    }

    var automaticTaskStep: String? {
        guard isolatedTask, self["task_access"].continuesTrip else { return nil }
        switch self["progress"]["reason_code"].text {
        case "workflow.task_plan_approval": return "Automatically approving the reviewed plan"
        case "workflow.task_implementation_authorization": return "Authorizing file changes"
        default: return nil
        }
    }
}

struct ProjectBadge: View {
    let project: J
    @Environment(\.studio) private var studio

    var body: some View {
        let colors = [studio.colors.accent, studio.colors.good, studio.colors.warning]
        let index = project.id.utf8.reduce(0) { ($0 + Int($1)) % colors.count }
        return Image(systemName: "folder.fill")
            .font(.system(size: 11, weight: .semibold)).foregroundColor(studio.increased ? studio.colors.text : colors[index])
            .frame(width: 18, height: 18).background(colors[index].opacity(0.12), in: RoundedRectangle(cornerRadius: 5))
            .accessibilityHidden(true)
    }
}
