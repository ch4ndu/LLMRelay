import SwiftUI

private let ticketRoles = RunRole.tripOrder

private func ticketLabel(_ value: String) -> String {
    switch value {
    case "trip": return "TRIP team"
    case "single_agent": return "Single agent"
    case "agy": return "Antigravity"
    case "backlog": return "Draft"
    case "ready": return "Queued"
    case "done": return "Completed"
    default: return desktopWords(value).capitalized
    }
}

func priorityLabel(_ value: Int64) -> String {
    switch value {
    case -1: return "Low"
    case 0: return "Normal"
    case 1: return "High"
    default: return String(value)
    }
}

private extension J {
    var ticketName: String { "\(id) · \(self["title"].text)" }
    var single: Bool { self["workflow"]["family"] == "single_agent" }
    var retired: Bool {
        let workflow = self["workflow"]
        return single && ((!workflow["preset"].isNull && workflow["preset"] != "single_agent")
            || (!workflow["run"]["preset"].isNull && workflow["run"]["preset"] != "single_agent")
            || !workflow["reviewer_profile_revision_id"].isNull)
    }
    var finished: Bool { self["archived"].flag || self["lifecycle"].oneOf("done", "cancelled", "ended") }
    var editable: Bool {
        !finished && self["active_attempt"].isNull && (self["lifecycle"] == "backlog" || self["lifecycle"] == "ready")
    }
    var canEditWorkflow: Bool {
        editable && workspaceCurrent && (!mainCheckout || (fields["active_attempt"] == J.null && self["workflow"]["run"].isNull))
    }
    var completeFields: Bool {
        guard case .string = self["description"], case .array(let criteria) = self["acceptance_criteria"],
              self["priority"].number != nil, self["manual_order"].number != nil else { return false }
        return criteria.allSatisfy { !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }
    var taskFields: J {
        ["title": self["title"], "description": self["description"], "acceptance_criteria": self["acceptance_criteria"],
         "priority": self["priority"], "manual_order": self["manual_order"], "role_overrides": .null]
    }
}

extension J {
    func matchesUnchangedTaskFields(_ task: J) -> Bool {
        let criteria = task["acceptance_criteria"].items.map(\.text).joined(separator: "\n")
        return fields.count == 5 && self["edit"] == "fields" && self["priority"] == task["priority"] &&
            self["title"].isString && self["description"].isString && self["criteria"].isString &&
            self["title"].text.utf8.elementsEqual(task["title"].text.utf8) &&
            self["description"].text.utf8.elementsEqual(task["description"].text.utf8) &&
            self["criteria"].text.utf8.elementsEqual(criteria.utf8)
    }

    var workspaceCurrent: Bool {
        let mode = self["workflow"].isNull ? J.string("isolated_worktree") : self["workflow"]["workspace_mode"]
        return (mode == "isolated_worktree" || mode == "main_checkout") && self["workspace_mode"] == mode
    }

    var canEditQueueOrder: Bool { isolatedTask && editable && completeFields }

    var additionalTaskCriteria: [J] {
        let criteria = self["acceptance_criteria"].items
        if criteria.count == 1, let only = criteria.first,
           only.text.utf8.elementsEqual(self["description"].text.utf8) { return [] }
        return criteria
    }

    var agentCheckTaskIDs: Set<String> {
        let current = self["workflow_execution"].items.flatMap {
            $0["admissions"].items.map { $0["probe_task_id"].text }.filter { !$0.isEmpty }
        }
        return Set(current).union(self["tasks"].items.filter { $0["workflow"]["agent_check"].flag }.map(\.id))
    }

    var writers: [J] {
        self["profiles"].items.filter {
            let value = $0["current_revision"]
            return !value.id.isEmpty && (value["purpose"].isNull || value["purpose"] == "workspace_writer")
        }
    }

    func setting(_ role: String, effective: Bool = false) -> J {
        self["role_settings"].items.filter {
            $0["role"].text == role && (!effective || !$0["effective_generation_id"].text.isEmpty)
        }.max { ($0["revision"].number ?? -1) < ($1["revision"].number ?? -1) } ?? .null
    }

    func taskCommand(_ kind: String, _ fields: J = [:]) -> J {
        var command = fields
        command["kind"] = .string(kind)
        command["task_id"] = .string(id)
        command["expected_version"] = self["version"]
        return command
    }
}

struct TicketRole: Hashable, Codable {
    var provider: String
    var model: String
    var effort: String

    init(_ config: J) {
        provider = config["provider"].text
        model = config["model"].text
        effort = config["effort"].text
    }

    var complete: Bool {
        ["codex", "claude", "agy"].contains(provider) &&
            !model.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && model.utf8.count <= 200 && effort.utf8.count <= 100 &&
            !effort.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }
    var config: J { ["provider": .string(provider), "model": .string(model), "effort": .string(effort)] }
    var summary: String { complete ? "\(ticketLabel(provider)) · \(model) · \(effort)" : "Not configured" }
    var managerWatchNotice: String? {
        guard complete else { return nil }
        return "You can guide the Manager in Watch on supported versions of \(ticketLabel(provider)). Argus Prime checks compatibility before starting."
    }

    static var suggestedWriters: [TicketRole] {
        ["codex", "claude", "agy"].compactMap { provider in
            guard let model = recommendedAgentModel(provider) else { return nil }
            return TicketRole(["provider": .string(provider), "model": .string(model), "effort": "high"])
        }
    }
}

struct TicketWorkflow: Equatable {
    var single: Bool
    var main: Bool
    var allowParallel = false
    var configuration: String
    var profile: String
    // Local until the user approves creating a project profile. Only revision IDs go on the task.
    var writerChoice: TicketRole?
    var checks: [String]

    init(task: J, execution: J) {
        let workflow = task["workflow"]
        single = task.isNull ? execution.singleAgentReady && (!execution.tripReady || execution["default_family"] == "single_agent") : task.single
        main = task.mainCheckout
        allowParallel = !main && workflow["allow_parallel"].flag
        configuration = workflow["execution_config_revision_id"].text
        profile = task.retired ? "" : workflow["profile_revision_id"].text
        checks = task.retired ? [] : workflow["check_ids"].items.map(\.text)
        if !task.single, let pair = execution.readyWriters.first {
            selectWriter(pair, in: execution)
        }
    }

    mutating func selectWriter(_ pair: J, in execution: J) {
        profile = pair["profile_revision_id"].text
        configuration = pair["execution_config_revision_id"].text
        writerChoice = nil
        checks = configurationRow(execution)["checks"].items.map(\.id).filter { !$0.isEmpty }
    }

    func hasReadyWriter(_ execution: J) -> Bool {
        execution.singleAgentReady && execution.readyWriters.contains {
            $0["profile_revision_id"].text == profile && $0["execution_config_revision_id"].text == configuration
        }
    }

    var selection: J {
        guard !main else { return .null }
        var value: J = ["family": single ? "single_agent" : "trip", "workspace_mode": "isolated_worktree"]
        if allowParallel { value["allow_parallel"] = true }
        if single {
            value["execution_config_revision_id"] = .string(configuration)
            value["profile_revision_id"] = .string(profile)
            value["check_ids"] = .array(checks.map(J.string))
        }
        return value
    }

    func configurationRow(_ execution: J) -> J {
        execution["configurations"].items.first { $0.id == configuration } ?? .null
    }

    func missingChecks(_ execution: J) -> [String] {
        let available = Set(configurationRow(execution)["checks"].items.map(\.id))
        return checks.filter { $0.isEmpty || !available.contains($0) }
    }

    func writer(_ execution: J) -> TicketRole? {
        if profile.isEmpty { return writerChoice }
        guard let row = execution.writers.first(where: { $0["current_revision"].id == profile }) else { return nil }
        return TicketRole(row["current_revision"])
    }

    func issue(_ execution: J) -> String? {
        if main { return "Choose a separate workspace before saving this draft." }
        guard single else { return execution.tripReady ? nil : "Finish project setup to use a TRIP team." }
        guard hasReadyWriter(execution), !configurationRow(execution).isNull, !profile.isEmpty,
              writer(execution)?.complete == true, writerChoice == nil else {
            return "Choose an enabled agent or check access in Project setup."
        }
        guard missingChecks(execution).isEmpty, Set(checks).count == checks.count, checks.count <= 32 else {
            return "Choose up to 32 different project checks. Remove unavailable checks."
        }
        return nil
    }

    // A saved setup can outlive the executable it checked.
    func changedTool(in state: J, project: J, profiles: [(String, J)], inspection: J) -> String? {
        if single {
            let execution = state.workflowForProject(project.id)
            guard let admission = execution["admissions"].items.first(where: {
                $0["state"] == "activated" && $0["profile_revision_id"].text == profile &&
                    $0["execution_config_revision_id"].text == configuration
            }), let selected = profiles.first?.1 else { return nil }
            let tool = inspection["installations"].items.first { $0["provider"] == selected["provider"] }
            if admission["first_use_id"].present {
                guard tool?.mapsFirstUse("writer") == true else {
                    return "Single agent · First use is unavailable for this installation. Review AI tools and recheck the agent in Project setup."
                }
                return nil
            }
            let task = state.row("tasks", admission["probe_task_id"].text)
            guard let proof = writerEvidence(state, admission: admission, task: task, writer: selected),
                  let tool, proof["version"] != tool["executable_version"] ||
                    proof["writer_installation_key"] != tool["writer_installation_key"] else { return nil }
            return "\(providerName(selected["provider"].text)) changed. Recheck Single agent in Project setup before queueing."
        }
        let setup = state.activeTripSetup(for: project)
        let probes = setup["runtime_admissions"].items.filter { $0["task_id"].isNull }
            .flatMap { $0["probes"].items }
            .filter { $0["state"] == "published" && TeamAccess.matches($0, project: project, setup: setup) }
        for tool in inspection["installations"].items {
            let changed = profiles.filter { role, profile in
                guard tool["provider"] == profile["provider"] else { return false }
                let checked = probes.filter { $0["role"].text == role }
                if setup.locallyCheckedRole(role),
                   TicketRole(setup.selection(role)["profile"]) == TicketRole(profile),
                   tool.mapsFirstUse("trip:" + role) { return false }
                return !checked.isEmpty && !checked.contains { $0["executable_version"] == tool["executable_version"] }
            }
            if !changed.isEmpty {
                let roles = changed.count == 1 ? changed[0].0.roleTitle : "\(changed.count) roles"
                return "\(providerName(tool["provider"].text)) changed. Recheck \(roles) in Project setup before queueing."
            }
        }
        return nil
    }

    func summary(_ execution: J) -> String {
        var result = single ? "Single agent" : "TRIP team"
        result += main ? " · Original folder · Legacy" : " · Separate workspace"
        if !main { result += allowParallel ? " · May run alongside other tasks" : " · Run alone in this repository" }
        if single {
            if let row = execution.writers.first(where: { $0["current_revision"].id == profile }),
               row["display_name"].present { result += "\n" + row["display_name"].text }
            if let selected = writer(execution) { result += "\n" + selected.summary }
            if let revision = configurationRow(execution)["revision"].number {
                result += "\nProject settings · revision \(revision)"
            }
            for check in configurationRow(execution)["checks"].items where checks.contains(check.id) {
                result += "\nRequired check · \(check.checkLabel)"
            }
        }
        return result
    }
}

extension J {
    var checkLabel: String {
        if !self["original_text"].text.isEmpty { return self["original_text"].text }
        return self["check_key"].text.isEmpty ? id : self["check_key"].text
    }

    func savedTaskIssue(in state: J, project: J) -> String? {
        if state.endBlocksWork(self) { return "This task is ending or has ended. Review its status in Overview." }
        if mainCheckout { return retiredCheckoutNotice }
        guard editable, isolatedTask, !self["workflow"]["checkout_authorized"].flag, !retired, fields["active_attempt"] == J.null,
              self["id"].present, project["id"].present, self["project_id"] == project["id"], (self["version"].number ?? 0) > 0,
              project.has("repository_identity", "base_revision"), project["repository_path"].text.hasPrefix("/"),
              project["repository_path"] != "/", !project["archived"].flag,
              !state.agentCheckTaskIDs.contains(id) else {
            return "Review this task and its project folder before queueing."
        }
        guard completeFields, !draftTitle.isEmpty, draftTitle.unicodeScalars.count <= 200, hasValidDraftContent else {
            return "Review the title and expected results in Task settings."
        }
        return nil
    }

    func savedRunIssue(in state: J, project: J) -> String? {
        if let issue = savedTaskIssue(in: state, project: project) { return issue }
        if let issue = state.workspaceRunIssue(for: self) { return issue }
        let workflow = self["workflow"]
        if single {
            guard let execution = WriterScope.validatedExecution(state, projectID: project.id) else {
                return "Refresh to review the saved agent’s project settings."
            }
            let choice = TicketWorkflow(task: self, execution: execution)
            let active = execution["admissions"].items.filter {
                $0["state"] == "activated" && $0.matches(workflow, "profile_revision_id", "execution_config_revision_id")
            }
            guard workflow["preset"] == "single_agent", workflow["run"].isNull,
                  workflow["selected_profile_revision"].id == choice.profile,
                  TicketRole(workflow["selected_profile_revision"]) == choice.writer(execution),
                  active.count == 1 else { return "Review the saved agent and its access in Project setup." }
            return choice.issue(execution)
        }
        let trip = project["trip"]
        guard workflow.isNull || workflow["family"] == "trip", state.workflowForProject(project.id).tripReady,
              !state.activeTripSetup(for: project).isNull, trip["active_config_revision_id"].present,
              trip["configuration"]["id"] == trip["active_config_revision_id"],
              project["settings"]["trip_config_revision_id"] == trip["active_config_revision_id"] else {
            return "Finish TRIP setup for this project."
        }
        for role in ticketRoles {
            let row = setting(role)
            guard let revision = row["revision"].number, revision > 0, TicketRole(row["config"]).complete else {
                return "Review the \(ticketLabel(role)) in Task settings."
            }
        }
        return nil
    }

    private var accessAllowsStart: Bool {
        // The service sends explicit null for a Ready task without a grant. The subscript would also return null for a missing key.
        guard let access = fields["task_access"] else { return false }
        if access.isNull { return self["lifecycle"] == "ready" }
        switch access["state"].text {
        case "unavailable":
            return access["grant_id"].isNull
        case "available", "needs_preparation":
            return self["lifecycle"] == "backlog" && access["grant_id"].isNull
        case "revoked", "expired":
            return access["grant_id"].isNull || access["grant_id"].present
        case "active":
            return self["lifecycle"] == "ready" && access.waitsForStart
        default:
            return false
        }
    }

    func startIssue(in state: J, project: J) -> String? {
        if let issue = savedRunIssue(in: state, project: project) { return issue }
        guard isolatedTask, accessAllowsStart,
              self["lifecycle"] != "ready" || self["workflow"]["admission_state"] != "invalidated",
              self["attention"] != "run_next_requested", state.startRequest(for: id).isNull else {
            return "Review this task’s workspace, access and current requests before starting."
        }
        let queue = TicketQueueState(task: self, project: project, decisions: state["decisions"].items)
        if self["lifecycle"] == "backlog" { return queue.canQueue ? nil : queue.progress.message }
        switch queue.decision["reason_code"].text {
        case "scheduler.project_readiness_stale", "scheduler.start_baseline_stale", "scheduler.single_agent_admission_stale",
             "scheduler.single_agent_guidance_stale", "scheduler.role_settings_missing", "scheduler.capability_authority_stale",
             "scheduler.task_profile_authority_stale", "scheduler.task_access_stale", "scheduler.recipe_pin_stale":
            return queue.progress.message
        default: return nil
        }
    }
}

private enum TicketRoute: Equatable {
    case command, workflow
}

private struct TicketRequest: Equatable {
    let command: J
    let route: TicketRoute
    let title: String
    let detail: String

    init(_ command: J, _ title: String, _ detail: String, route: TicketRoute = .command) {
        self.command = command
        self.title = title
        self.detail = detail
        self.route = route
    }

    func body(_ id: String) -> J {
        var payload = command
        payload["operation_id"] = .string(id)
        return route == .workflow ? ["kind": "workflow", "command": payload] : payload
    }

    func matches(_ result: J) -> Bool {
        let state = result["state"].text
        let entity = result["entity_id"].text
        let type = result["entity_kind"].text
        let version = result["version"]
        let detail = result["detail"]
        let next = version.number.map { $0 > 0 && $0 - 1 == command["expected_version"].number } ?? false
        switch command["kind"].text {
        case "create_task":
            guard type == "task", !entity.isEmpty, detail.matchesStartingBranch(command) else { return false }
            if route == .workflow {
                return state == "created" && version == 2 && detail["family"] == command["selection"]["family"]
            }
            return version == 1 && (command["ready"].flag
                ? ["ready", "profile_pending", "start_baseline_stale"].contains(state) : state == "backlog")
        case "set_queue_paused":
            return type == "project" && entity == command["project_id"].text && next &&
                state == (command["paused"].flag ? "paused" : "running")
        default: break
        }
        guard type == "task", entity == command["task_id"].text else { return false }
        guard next else { return false }
        switch command["kind"].text {
        case "update_task": return ["updated", "profile_pending", "admission_invalidated"].contains(state)
        case "set_task_workflow": return ["selected", "selection_changed_make_ready_again"].contains(state)
        case "archive": return state == "archived"
        case "restore": return state == "restored"
        case "delete_draft_task": return state == "draft_deleted"
        case "control": return command["action"] == "run_next" && state == "run_next_requested"
        case "add_dependency": return state == "dependency_added"
        case "remove_dependency": return state == "dependency_removed"
        default: return false
        }
    }
}

struct TicketQueueState {
    let task: J
    let project: J
    let decision: J

    private let access: TeamAccess?

    init(task: J, project: J, decisions: [J], access: TeamAccess? = nil) {
        self.access = access?.forTicket(task, project: project)
        self.task = task
        self.project = project
        let matches = decisions.filter { row in
            let code = row["reason_code"].text
            let observed = row["observed_revision"]
            return task["project_id"].text == project.id && row["subject"]["project_id"].text == project.id &&
                row["subject"]["task_id"].text == task.id && observed["task_version"] == task["version"] &&
                (observed["project_version"].isNull || observed["project_version"] == project["version"]) &&
                (task["lifecycle"] == "backlog" ? code == "task.backlog_readiness" : code.hasPrefix("scheduler."))
        }
        decision = matches.count == 1 ? matches[0] : .null
    }

    private var action: J { decision["next_action"] }
    private var binding: J { action["binding"] }
    private var controls: [J] { decision["control_policy"]["allowed_controls"].items }
    private var needsTeam: Bool { unfinishedTeamSetup(task: task, project: project, decision: decision) }
    private var accessIssue: TeamAccess? {
        guard task.editable, let access, access.folderChanged || (!task.single && access.blocked) else { return nil }
        return access
    }
    var needsPreparation: Bool {
        guard task.editable, task["lifecycle"] == "backlog", task.isolatedTask, !task.retired,
              access?.folderChanged != true else { return false }
        return canQueue || ["ticket.access", "task.project_ready", "task.six_role_settings",
                "task.profile_activation_and_runtime", "task.single_agent_admission"].contains(code)
    }
    var reviewFolder: Bool {
        ["task.start_baseline_current", "scheduler.start_baseline_stale"].contains(code)
    }
    private var code: String {
        if accessIssue != nil { return "ticket.access" }
        if needsTeam { return "task.project_ready" }
        if task.retired { return "retired" }
        if !task.isolatedTask { return "workspace" }
        return task["lifecycle"] == "backlog" ? decision["primary_blocker"]["code"].text : decision["reason_code"].text
    }

    var canQueue: Bool {
        task.isolatedTask && task.editable && task["lifecycle"] == "backlog" && code.isEmpty &&
            decision["primary_blocker"].isNull && action["operation"] == "make_ready" && action["enabled"].flag &&
            controls.contains("make_ready") && binding["task_id"].text == task.id &&
            binding["project_id"].text == project.id && binding["expected_task_version"] == task["version"]
    }

    var canPrepare: Bool {
        task.isolatedTask && task.editable && task["lifecycle"] == "ready" && task["attention"] != "run_next_requested" &&
            project["queue_paused"].flag && code == "scheduler.queue_paused" &&
            decision["observed_revision"]["project_version"] == project["version"] &&
            action["operation"] == "set_queue_paused" && action["enabled"].flag &&
            binding["project_id"].text == project.id && binding["expected_project_version"] == project["version"] &&
            binding["desired_queue_paused"] == false && controls.contains("run_next")
    }

    // A paused queue stops the scheduler before its final access and capacity checks.
    var eligibleForChecks: Bool {
        if project["queue_paused"].flag && !task["task_access"].startsInManual { return canPrepare }
        return task.isolatedTask && task.editable && task["lifecycle"] == "ready" && task["attention"] != "run_next_requested" &&
            (code == "scheduler.awaiting_admission" || code == "scheduler.ready_for_admission")
    }

    var queueReadiness: QueueReadiness {
        guard task.isolatedTask else { return .waiting }
        if decision.isNull || task["version"].number == nil || project["version"].number == nil { return .unknown }
        if canPrepare { return .manual }
        guard code == "scheduler.awaiting_admission" || code == "scheduler.ready_for_admission" else { return .waiting }
        let individual = task["attention"] == "run_next_requested"
        guard decision["primary_blocker"].isNull, task.editable, task["task_access"]["state"] != "blocked",
              individual || eligibleForChecks else { return .unknown }
        return .eligible
    }

    enum Remedy { case project, workflow, content, dependencies, knowledge, decisions, refresh }

    var label: String {
        ticketLabel(task["lifecycle"].text) + " · " + progress.message
    }

    var progress: (message: String, remedy: Remedy?) {
        if task.mainCheckout {
            return task.canEditWorkflow ? ("Choose a separate workspace in task settings.", .workflow) : (retiredCheckoutNotice, nil)
        }
        if task["lifecycle"] == "backlog" && canQueue { return ("Ready to queue", nil) }
        if let accessIssue {
            if !accessIssue.folderChanged && !task.single && project.hasLocalTeamChecks {
                return ("Review this task’s roles and permissions.", .workflow)
            }
            return (accessIssue.hint, accessIssue.folderChanged ? .project : .workflow)
        }
        switch code {
        case "task.project_ready", "scheduler.project_readiness_stale":
            return (needsTeam ? teamSetupHint : "Review this task’s team before starting.", .workflow)
        case "task.start_baseline_current", "scheduler.start_baseline_stale":
            if task.isolatedTask {
                let reason = decision["primary_blocker"]["message"]
                return (reason.present ? reason.text : "Check the starting branch and inputs in task details.", .workflow)
            }
            return ("Review the project folder and starting commit", .project)
        case "task.valid_scope":
            return (task.single && task["acceptance_criteria"].items.isEmpty
                    ? "Add an expected result" : "Review the title and expected results", .content)
        case "task.single_agent_admission", "scheduler.single_agent_admission_stale", "scheduler.single_agent_guidance_stale":
            return ("Review this task’s agent before starting.", .workflow)
        case "retired": return ("Choose a supported workflow", .workflow)
        case "workspace": return ("Refresh to confirm the workspace", .refresh)
        case "task.six_role_settings", "scheduler.role_settings_missing", "task.profile_activation_and_runtime",
             "scheduler.capability_authority_stale", "scheduler.task_profile_authority_stale":
            return ("Review this task’s team and check access again.", .workflow)
        case "scheduler.knowledge_hold", "scheduler.recipe_pin_stale": return ("Review project notes and recipes", .knowledge)
        case "scheduler.dependency_incomplete": return ("Waiting for another task", .dependencies)
        case "scheduler.task_access_stale": return ("The task permission no longer matches. Revoke it and review the task settings.", nil)
        case "scheduler.queue_paused": return ("Waiting for you to start", nil)
        case "scheduler.run_paused": return ("Automatic starts paused", nil)
        case "scheduler.start_limit": return ("Automatic start limit reached", nil)
        case "scheduler.failure_limit": return ("Too many tasks failed in a row", nil)
        case "scheduler.project_capacity_full", "scheduler.global_capacity_full", "scheduler.manager_capacity_full",
             "scheduler.repository_claim_active", "scheduler.delivery_pending":
            let blocker = decision["primary_blocker"]
            if blocker["code"].text == code && blocker["message"].present { return (blocker["message"].text, nil) }
            switch code {
            case "scheduler.project_capacity_full": return ("Waiting for a free project task place", nil)
            case "scheduler.global_capacity_full": return ("Waiting for a free app task place", nil)
            case "scheduler.manager_capacity_full": return ("Waiting for a Manager session", nil)
            case "scheduler.delivery_pending": return ("Check the pending pull request in Changes.", nil)
            default: return ("Waiting for conflicting repository work to finish", nil)
            }
        case "scheduler.ready_for_admission", "scheduler.awaiting_admission":
            return (task["attention"] == "run_next_requested" ? "Preparing this task" : "Checking whether this task can start", nil)
        default:
            let blocker = decision["primary_blocker"]
            if blocker["code"].text == code && blocker["message"].present { return (blocker["message"].text, .decisions) }
            return decision.isNull ? ("Refresh to check this task", .refresh) : ("Check the hold in Decisions", .decisions)
        }
    }
}

@MainActor
private struct TicketScope {
    let model: DesktopModel
    let page: DesktopPage
    let identity: DesktopIdentity?
    let revision: J
    let target: J
    let project: J
    let task: J
    let execution: J
    let workspacePlan: J

    init(_ model: DesktopModel) {
        self.model = model
        page = model.page
        identity = model.identity
        revision = model.state["revision"]
        target = model.target
        project = model.project
        task = model.task
        execution = model.state.workflowForProject(model.projectID)
        workspacePlan = model.state.workspacePlan(for: model.task)
    }

    var current: Bool {
        (page == .tickets || page == .board || page == .inbox) && model.page == page && identity != nil && identity == model.identity && revision == model.state["revision"] &&
            target == model.target && task.id == model.taskID && project.id == model.projectID &&
            (task.isNull || task["project_id"].text == project.id) && model.task == task && model.project == project
    }

    var queueState: TicketQueueState {
        TicketQueueState(task: task, project: project, decisions: model.state["decisions"].items, access: model.teamAccess(project))
    }

    func changeStart(_ action: TaskStartAction, reviewedStart: J, detail: String) {
        guard current, task.isolatedTask, execution == model.state.workflowForProject(project.id),
              workspacePlan == model.state.workspacePlan(for: task),
              reviewedStart == model.state.startRequest(for: task.id) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        model.submitTaskStart(action, detail: detail)
    }

    func saveChoices(_ choices: TaskChoices) {
        guard current, task.isolatedTask else { model.showError(DesktopError.stale.localizedDescription); return }
        model.saveTaskChoices(choices)
    }

    func prepareTask(fullAccess: Bool = false, choices: TaskChoices? = nil) {
        guard current, task.isolatedTask, execution == model.state.workflowForProject(project.id),
              workspacePlan == model.state.workspacePlan(for: task) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        model.beginTaskPreparation(fullAccess: fullAccess, choices: choices)
    }

    var visibleTasks: [J] {
        let checks = model.state.agentCheckTaskIDs
        return model.state["tasks"].items.filter { !checks.contains($0.id) }
    }

    var agentCheck: J? {
        guard task.isolatedTask, task.editable, task.single, !task.retired else { return nil }
        let workflow = task["workflow"]
        let profile = workflow["profile_revision_id"].text
        let config = workflow["execution_config_revision_id"].text
        guard !profile.isEmpty, !config.isEmpty,
              let writer = execution.writers.first(where: { $0["current_revision"].id == profile }),
              let configuration = execution["configurations"].items.first(where: { $0.id == config }) else { return nil }
        let admission = execution.admission(profile: profile, configuration: config)
        guard admission["state"] == "pending" else { return nil }
        let probe = writerProbeTask(model.state, project: project, admission: admission,
                                    writer: writer["current_revision"], config: configuration)
        return probe.isNull || probe.finished || probe.id == task.id ? nil : probe
    }

    var queueSummary: String {
        QueuePreview(model: model, project: project).summary
    }

    var automaticStartChange: TicketRequest {
        let turnOn = project["queue_paused"].flag
        let command: J = ["kind": "set_queue_paused", "project_id": .string(project.id),
                          "expected_version": project["version"], "paused": .bool(!turnOn)]
        let title = turnOn ? "Start queued tasks automatically?" : "Choose when tasks start?"
        let effect = turnOn
            ? "Eligible tasks in this project can start now and use credits. This includes future queued tasks. Drafts stay drafts. Run limits and final checks still apply."
            : "Ordinary queued tasks will wait for you. Running work continues. Individual starts, approved checks and tasks authorized to start in Manual mode can still run. Individual starts need app and project places and don’t count toward the automatic start limit."
        return TicketRequest(command, title, "\(queueSummary)\n\(effect)")
    }

    func submit(_ request: TicketRequest, form: DesktopForm? = nil, saveForAccessReview: Bool = false,
                success: ((J) -> Void)? = nil) {
        let id = UUID().uuidString
        let command = request.command
        let taskScoped = !command["task_id"].isNull
        let queueAction = taskScoped && command["kind"] == "control" && command["action"] == "run_next"
        guard current, !project.isNull, page == .tickets || ((page == .board || page == .inbox) && command["kind"] == "set_queue_paused") ||
              (page == .inbox && queueAction && form == nil),
              command["project_id"].isNull || command["project_id"].text == project.id,
              !queueAction || task.isolatedTask,
              !taskScoped || (!task.isNull && command["task_id"].text == task.id && command["expected_version"] == task["version"])
        else { model.showError(DesktopError.stale.localizedDescription); return }
        let path = request.route == .command ? "/api/command" : "/api/operation"
        let subject = taskScoped ? "\n\(task.ticketName) · version \(task["version"].number ?? 0)" : ""
        let name = project["display_name"].text
        let repository = project["repository_path"].text
        var detail = command["kind"] == "set_queue_paused"
            ? "\(name)\n\(request.detail)\n\n\(repository)"
            : "\(name)\n\(repository)\(subject)\n\n\(request.detail)"
        let changesTicket = taskScoped && ["control", "archive", "restore", "update_task", "set_task_workflow",
                                          "add_dependency", "remove_dependency"].contains(command["kind"].text)
        if command["kind"].oneOf("update_task", "set_task_workflow") {
            let plan = model.state.workspacePlan(for: task)
            if task.isolatedTask {
                if command["kind"] == "update_task" { detail += "\n\nSeparate workspace · " + task.taskConcurrency }
                detail += plan["branch"].present ? "\nStarting branch · " + plan["branch"].text :
                    "\nReview the saved starting branch in Workspace setup before queueing."
            } else if command["kind"] == "set_task_workflow" {
                detail += "\n\nReplace the original folder selection. Review the starting branch in Workspace setup before queueing."
            }
        }
        if changesTicket && !model.state.startRequest(for: task.id).isNull {
            detail += "\n\nStart is pending. Changes can withdraw the request. Check the task after saving."
        }
        if changesTicket && model.forms(.ticket).contains(where: {
            $0.id != form?.id && $0.scope.taskID == task.id && model.formStatus($0) == .saved
        }) {
            detail += "\n\nOther local edits to this task will become read-only. You can still copy their text."
        }
        let validate: (J) -> Bool = { [model] response in
            let result = response["result"]
            if command["kind"] == "create_task" {
                guard !model.state["tasks"].items.contains(where: { $0.id == result["entity_id"].text }),
                      result["detail"]["project_id"].isNull || result["detail"]["project_id"] == command["project_id"]
                else { return false }
            }
            return result["operation_id"].text == id && request.matches(result)
        }
        let complete: (J) -> Void = { [model] response in
            let result = response["result"]
            switch result["state"].text {
            case "profile_pending" where command["kind"] != "create_task":
                model.showError("This task needs access checks. Open the task and choose Queue task to continue.")
            case "start_baseline_stale":
                model.showError("Draft saved. Check the starting branch and changed inputs in task details before queueing.")
            case "selection_changed_make_ready_again", "admission_invalidated":
                model.showError("Task returned to Drafts. Review the changes before choosing Queue task again.")
            default: break
            }
            success?(result)
        }
        if let form {
            model.submitForm(form, path: path, body: request.body(id), confirm: request.title,
                             detail: detail, saveForAccessReview: saveForAccessReview,
                             validate: validate, onSuccess: complete)
        } else {
            model.submit(path, body: request.body(id), confirm: request.title,
                         detail: detail, validate: validate, onSuccess: complete)
        }
    }

    func open(_ page: DesktopPage) {
        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
        if page == .providers { model.openProviders(.overview) }
        else { model.navigate(page) }
    }
}

private enum TicketEdit: Equatable {
    case create, fields, workflow, addDependency

    var title: String {
        switch self {
        case .create: return "New task"
        case .fields: return "Edit task"
        case .workflow: return "Change workflow or workspace"
        case .addDependency: return "Add dependency"
        }
    }

    var saveLabel: String {
        switch self {
        case .create: return "Save for later"
        case .fields: return "Save changes to project"
        case .workflow: return "Save task settings"
        case .addDependency: return title
        }
    }

    var key: String {
        switch self {
        case .create: return "create"
        case .fields: return "fields"
        case .workflow: return "workflow"
        case .addDependency: return "addDependency"
        }
    }

    init?(fields: J, taskID: String) {
        if taskID.isEmpty {
            guard fields["edit"] == "create" else { return nil }
            self = .create
            return
        }
        switch fields["edit"].text {
        case "fields": self = .fields
        case "workflow": self = .workflow
        case "addDependency": self = .addDependency
        default: return nil
        }
    }
}

private struct TicketDraft: Equatable {
    let form: DesktopForm
    let edit: TicketEdit
    let identity: DesktopIdentity?
    let target: J
    let project: J
    let task: J
    var title: String
    var description: String
    var criteria: String
    var priority: Int64
    var workflow: TicketWorkflow
    var startingBranch = ""
    var regressionChecks: [String]?
    var roles: [String: TicketRole] = [:]
    var teamPreset: J = .null
    var ledgerReference: J = .null
    var dependency = ""

    @MainActor init(_ edit: TicketEdit, scope: TicketScope, form: DesktopForm) {
        self.form = form
        self.edit = edit
        identity = scope.identity
        target = scope.target
        project = scope.project
        task = scope.task
        title = task["title"].text
        description = task["description"].text
        criteria = task["acceptance_criteria"].items.map(\.text).joined(separator: "\n")
        priority = task["priority"].number ?? 0
        workflow = TicketWorkflow(task: task, execution: scope.execution)
        if edit == .workflow && !task.single {
            let previous = PreparationScope.team(task, in: project)
            teamPreset = task["role_overrides"]["_preset"]
            if previous != teamDefaults || !teamPreset.isNull { roles = previous }
        }
    }

    var ordinaryCreate: Bool {
        edit == .create && !workflow.single && !workflow.main && !workflow.allowParallel && resolvedTeam == teamDefaults
    }

    var teamDefaults: [String: TicketRole] {
        return TeamPreset.choices(project["settings"]["roles"]) ?? [:]
    }

    var resolvedTeam: [String: TicketRole] {
        teamDefaults.merging(roles) { _, selected in selected }
    }

    var teamInput: J {
        let replacing = edit == .workflow && (task.single || PreparationScope.team(task, in: project) != teamDefaults)
        guard !workflow.single, !roles.isEmpty || replacing else { return .null }
        var input: J = ["roles": .object(resolvedTeam.mapValues(\.config))]
        if !teamPreset.isNull { input["preset"] = teamPreset }
        return input
    }

    private static func suggestedTitle(_ text: String) -> String {
        let first = (text.split(whereSeparator: \.isNewline).first ?? "").trimmingCharacters(in: .whitespaces)
        guard first.unicodeScalars.count > 120 else { return first }
        let prefix = String(first.unicodeScalars.prefix(119))
        if let end = prefix.range(of: ". ") { return String(prefix[...end.lowerBound]) }
        let cut = prefix.lastIndex(where: \.isWhitespace) ?? prefix.endIndex
        return String(prefix[..<cut]) + "…"
    }

    mutating func setRequest(_ text: String) {
        if title.isEmpty || title == Self.suggestedTitle(description) { title = Self.suggestedTitle(text) }
        description = text
    }

    var requestDescription: String {
        guard !ledgerReference.isNull, ledgerReference["project_id"].text == project.id else { return description }
        let citation = LedgerCitation(id: ledgerReference.id, projectID: project.id, title: ledgerReference["title"].text)
        return description + citation.requestReference
    }

    var recoveryText: String {
        var parts = [title, requestDescription]
        if !criteria.isEmpty { parts.append("Acceptance checklist\n" + criteria) }
        if edit == .create || edit == .fields { parts.append("Priority · " + priorityLabel(priority)) }
        if edit == .create || edit == .workflow {
            parts.append(workflow.single ? "Single agent" : "TRIP")
            parts.append(workflow.main ? "Original folder · Legacy" : "Separate workspace")
            if !startingBranch.isEmpty && !workflow.main { parts.append("Starting branch · " + startingBranch) }
            if !workflow.configuration.isEmpty { parts.append("Configuration · " + workflow.configuration) }
            if !workflow.profile.isEmpty { parts.append("Writer · " + workflow.profile) }
            if let writer = workflow.writerChoice { parts.append("Agent · " + writer.summary) }
            if !workflow.checks.isEmpty { parts.append("Checks · " + workflow.checks.joined(separator: ", ")) }
        }
        for role in ticketRoles {
            if let choice = roles[role] {
                parts.append("\(ticketLabel(role)) · \(choice.provider) · \(choice.model) · \(choice.effort)")
            }
        }
        if !dependency.isEmpty { parts.append("Dependency · " + dependency) }
        return parts.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    // Save the editable selection even if it is incomplete. Only the service can
    // turn these references into a workflow or permission.
    var localFields: J {
        var fields: J = ["edit": .string(edit.key)]
        if edit == .create && !startingBranch.isEmpty { fields["startingBranch"] = .string(startingBranch) }
        if edit == .create || edit == .fields {
            fields["title"] = .string(title)
            fields["description"] = .string(description)
            fields["criteria"] = .string(criteria)
            fields["priority"] = .int(priority)
        }
        if edit == .create || edit == .workflow {
            fields["single"] = .bool(workflow.single)
            fields["main"] = .bool(workflow.main)
            if workflow.allowParallel && !workflow.main { fields["parallel"] = true }
            fields["configuration"] = .string(workflow.configuration)
            fields["profile"] = .string(workflow.profile)
            if let writer = workflow.writerChoice { fields["writerChoice"] = writer.config }
            fields["checks"] = .array(workflow.checks.map(J.string))
            if let regressionChecks { fields["regressionChecks"] = .array(regressionChecks.map(J.string)) }
        }
        if !roles.isEmpty { fields["roles"] = .object(roles.mapValues(\.config)) }
        if !teamPreset.isNull { fields["teamPreset"] = teamPreset }
        if !ledgerReference.isNull { fields["ledgerReference"] = ledgerReference }
        if edit == .addDependency { fields["dependency"] = .string(dependency) }
        return fields
    }

    @MainActor init?(resuming form: DesktopForm, fields: J, scope: TicketScope) {
        guard scope.current, scope.project.id == form.scope.projectID, scope.task.id == form.scope.taskID,
              let edit = TicketEdit(fields: fields, taskID: scope.task.id) else { return nil }
        self.init(edit, scope: scope, form: form)
        if edit == .create { startingBranch = fields["startingBranch"].text }
        if edit == .create || edit == .fields {
            guard let priority = fields["priority"].number else { return nil }
            self.priority = priority
            title = fields["title"].text
            description = fields["description"].text
            criteria = fields["criteria"].text
        }
        if edit == .create || edit == .workflow {
            workflow.single = fields["single"].flag
            workflow.main = fields["main"].flag
            workflow.allowParallel = !workflow.main && fields["parallel"].flag
            workflow.configuration = fields["configuration"].text
            workflow.profile = fields["profile"].text
            workflow.writerChoice = nil
            if !fields["writerChoice"].isNull {
                let choice = TicketRole(fields["writerChoice"])
                guard workflow.profile.isEmpty, choice.complete else { return nil }
                workflow.writerChoice = choice
            }
            workflow.checks = fields["checks"].items.map(\.text)
            if !fields["regressionChecks"].isNull { regressionChecks = fields["regressionChecks"].items.map(\.text) }
        }
        if edit == .create, !fields["ledgerReference"].isNull {
            guard fields["ledgerReference"]["project_id"].text == project.id else { return nil }
            ledgerReference = fields["ledgerReference"]
        }
        if edit == .create || edit == .workflow {
            teamPreset = fields["teamPreset"]
            guard fields["roles"].fields.keys.allSatisfy({ ticketRoles.contains($0) }) else { return nil }
            roles = fields["roles"].fields.mapValues(TicketRole.init)
        }
        if edit == .addDependency { dependency = fields["dependency"].text }
        guard localFields == fields else { return nil }
    }

    var criteriaValues: J {
        let values = task.editedCriteria(criteria, title: title, description: requestDescription, single: workflow.single)
        return .array(values.map(J.string))
    }

    func candidates(_ tasks: [J]) -> [J] {
        let existing = Set(task["dependencies"].items.map { $0["task_id"].text })
        return tasks.filter {
            $0["project_id"].text == project.id && $0.id != task.id && !$0["archived"].flag &&
                !$0["lifecycle"].oneOf("cancelled", "ending", "ended") && !existing.contains($0.id)
        }
    }

    @MainActor func matchesProject(_ scope: TicketScope) -> Bool {
        identity == scope.identity && target == scope.target && !project.isNull &&
            project.id == scope.project.id && project["repository_identity"] == scope.project["repository_identity"] &&
            project["repository_path"] == scope.project["repository_path"]
    }

    @MainActor func issue(_ scope: TicketScope) -> String? {
        guard scope.current, matchesProject(scope), task.id == scope.task.id,
              task["version"] == scope.task["version"], task["archived"] == scope.task["archived"],
              task["lifecycle"] == scope.task["lifecycle"], task["active_attempt"]["id"] == scope.task["active_attempt"]["id"],
              task["workflow"]["selection_revision"] == scope.task["workflow"]["selection_revision"] else {
            return "The selection changed. Choose Finish later, then check the current task."
        }
        if task.mainCheckout && edit != .workflow {
            return "Choose a separate workspace in Workflow before editing this task."
        }
        if edit == .create && !workflow.main && !J.string(startingBranch).validStartingBranch {
            return "Choose an available starting branch."
        }
        switch edit {
        case .create, .fields:
            guard !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                return edit == .create ? "Describe the task or add a title under Title and priority." : "Enter a title."
            }
            guard title.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count <= 200 else {
                return "Use at most 200 characters for the title."
            }
            guard J.validDraftContent(description: requestDescription, criteria: criteriaValues.items.map(\.text)) else {
                return "Use up to 16 KB for the request and 32 results of 2,000 bytes each, or the full request as the only result."
            }
            if edit == .fields {
                guard scope.task.editable, task.completeFields, task.taskFields == scope.task.taskFields else {
                    return "Task details changed or are unavailable. Keep this draft and reopen the task."
                }
                return nil
            }
            guard task.isNull, form.scope.projectID == project.id else {
                return "The selected project does not match the new task."
            }
            guard scope.model.state.canAddTask(to: project.id),
                  scope.execution == scope.model.state.workflowForProject(project.id) else {
                return "Project setup changed. Finish later and review this project’s settings."
            }
            guard project["settings"]["roles"] == scope.project["settings"]["roles"],
                  project["settings"]["task_permissions"] == scope.project["settings"]["task_permissions"] else {
                return "Project defaults changed. Copy your edits and reopen New task to review them."
            }
            if let issue = teamIssue { return issue }
            return workflow.issue(scope.execution)
        case .workflow:
            guard scope.task.canEditWorkflow, !scope.execution.isNull else {
                return scope.task.mainCheckout ? retiredCheckoutNotice : "This workflow cannot be changed now. Refresh and check its workspace."
            }
            if let issue = workflow.issue(scope.execution) { return issue }
            if let issue = teamIssue { return issue }
            let initial = TicketWorkflow(task: task, execution: scope.execution)
            if task["lifecycle"] != "ready" && !task.retired && teamInput.isNull &&
                initial.selection == workflow.selection {
                return "No changes to save."
            }
        case .addDependency:
            if !scope.task.editable || !candidates(scope.visibleTasks).contains(where: { $0.id == dependency }) {
                return "Choose a task in this project that this one must wait for."
            }
        }
        return nil
    }

    private var teamIssue: String? {
        guard !workflow.single else { return nil }
        if teamDefaults.isEmpty { return "Choose a team in Project setup." }
        if let role = ticketRoles.first(where: { resolvedTeam[$0]?.complete != true }) {
            return "Choose a team that includes a \(ticketLabel(role))."
        }
        return nil
    }

    func needsPreparation(_ currentProject: J, access: TeamAccess) -> Bool {
        guard ordinaryCreate, !access.blocked else { return true }
        return ticketRoles.contains { role in
            let activated = TicketRole(currentProject["settings"]["roles"][role])
            return !activated.complete || (roles[role] ?? activated) != activated
        }
    }

    private var teamSummary: String {
        let name = teamPreset.isNull ? "" : "\n\(teamPreset["name"].text) · v\(teamPreset["revision"].number ?? 0)"
        if let first = resolvedTeam["manager"], ticketRoles.allSatisfy({ resolvedTeam[$0] == first }) {
            return name + "\nAll six roles · " + first.summary
        }
        return name + ticketRoles.map { role in
            "\n\(ticketLabel(role)) · \(resolvedTeam[role]?.summary ?? "Not configured")"
        }.joined()
    }

    func request(execution: J, tasks: [J], queuePaused: Bool, queue: Bool, preparing: Bool) -> TicketRequest {
        let fields: J = ["title": .string(title), "description": .string(requestDescription),
                         "acceptance_criteria": criteriaValues, "priority": .int(priority)]
        let request = requestDescription == title || requestDescription.hasPrefix(title + "\n")
            ? requestDescription : [title, requestDescription].filter { !$0.isEmpty }.joined(separator: "\n")
        let checklist = criteriaValues.items.map { "• " + $0.text }.joined(separator: "\n")
        let text = [request, priority == 0 ? "" : "Priority · " + priorityLabel(priority), checklist]
            .filter { !$0.isEmpty }.joined(separator: "\n\n")
        let name = tasks.first { $0.id == dependency }?.ticketName ?? dependency
        switch edit {
        case .create:
            var command = fields
            command["kind"] = "create_task"
            command["project_id"] = .string(project.id)
            command["starting_branch"] = .string(startingBranch)
            let effect: String
            if preparing || queue {
                effect = queuePaused
                    ? "This task will wait for you to start it."
                    : "Once queued, this task can start immediately and use credits."
            } else {
                effect = "Save a project draft. Work won’t start."
            }
            var detail = effect
            if queue && !workflow.single && project.hasLocalTeamChecks {
                detail += " The team has local checks on file. The first task can use credits and pause if a role’s delivery can’t be confirmed."
            }
            if preparing {
                detail += " Local checks are free. Paid tests require separate approval."
            }
            detail += "\n\n" + workflow.summary(execution)
            detail += "\nStarting branch · " + startingBranch + "\n" + localReviewNotice
            if !workflow.single {
                detail += teamSummary
                if queue || preparing { detail += "\n\n" + tripReviewTerms }
            }
            detail += "\n\n" + text
            if ordinaryCreate {
                command["ready"] = .bool(queue)
                var choices = J.object(resolvedTeam.mapValues(\.config))
                if !teamPreset.isNull { choices["_preset"] = teamPreset }
                command["role_overrides"] = choices
                return TicketRequest(command, queue || preparing ? "Queue task" : edit.saveLabel, detail)
            }
            command["selection"] = workflow.selection
            if !teamInput.isNull { command["selection"]["trip_team"] = teamInput }
            if preparing { return TicketRequest(command, "Queue task", detail, route: .workflow) }
            return TicketRequest(command, edit.saveLabel, detail, route: .workflow)
        case .fields:
            var command = task.taskCommand("update_task", fields)
            command["manual_order"] = task["manual_order"]
            command["role_overrides"] = .null
            let effect = task["lifecycle"] == "ready" ? "\nThis returns the task to Drafts." : ""
            return TicketRequest(command, edit.saveLabel, text + "\n\nKeep the current workflow and role choices." + effect)
        case .workflow:
            var command = task.taskCommand("set_task_workflow", ["selection": workflow.selection])
            if !teamInput.isNull { command["selection"]["trip_team"] = teamInput }
            let effect = task["lifecycle"] == "ready" ? "\nThis returns the queued task to Drafts." : ""
            let title = task.mainCheckout ? "Use a separate workspace" : edit.saveLabel
            return TicketRequest(command, title, workflow.summary(execution) + (teamInput.isNull ? "" : teamSummary) + effect, route: .workflow)
        case .addDependency:
            let command = task.taskCommand("add_dependency", ["depends_on_task_id": .string(dependency)])
            return TicketRequest(command, edit.saveLabel, "Wait for the accepted changes from \(name) to be integrated.")
        }
    }
}

extension DesktopModel {
    func toggleAutomaticStart(project: J, revision: String) {
        let scope = TicketScope(self)
        guard scope.current, page == .board, !project.isNull, scope.project == project,
              project.id == workspaceProjectID, !readOnly, !busy, confirmation == nil, pending == nil,
              revision == scope.revision.text else {
            showError("The queue changed. Review the project and try again.")
            return
        }
        scope.submit(scope.automaticStartChange)
    }
}

private struct TaskProjectPicker: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let change: (String) -> Void

    var body: some View {
        let ready = model.state.taskProjects
        let original = model.projectID
        let formID = model.editingTicketID
        let identity = model.identity
        if ready.isEmpty {
            StudioBadge("No projects ready", .pending)
        } else if ready.count == 1, ready.first?.id == model.projectID {
            Label(model.project["display_name"].text, systemImage: "folder")
        } else {
            Picker("Project", selection: Binding(get: { model.projectID }, set: { id in
                guard id != original else { return }
                guard model.identity == identity, model.projectID == original, model.editingTicketID == formID,
                      let selected = ready.first(where: { $0.id == id }),
                      model.state.row("projects", id) == selected else {
                    model.showError("The project selection changed. Check the project and choose again.")
                    return
                }
                change(id)
            })) {
                if !ready.contains(where: { $0.id == model.projectID }) {
                    Text(model.projectID.isEmpty ? "Choose a project" : "Setup needed").tag(model.projectID)
                }
                ForEach(ready, id: \.id) { project in
                    Text(verbatim: project["display_name"].text).tag(project.id)
                }
            }.frame(minHeight: studio.row)
                .disabled(model.busy || model.readOnly || model.pending != nil || model.confirmation != nil)
        }
    }
}

struct TicketsView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @State private var editor: TicketDraft?
    @State private var created: (task: String, scope: DesktopForm.Scope, search: String, section: String)?
    @State private var section = "Active"
    @State private var search = ""
    @State private var grouped = true
    @State private var draftsProject = ""
    @State private var requestedEdit: (edit: TicketEdit, taskID: String, version: J)?
    @FocusState private var searching: Bool

    var body: some View {
        let scope = TicketScope(model)
        VStack(alignment: .leading, spacing: studio.gap) {
            if let editor, editor.identity == scope.identity {
                TicketEditor(scope: scope, draft: binding(for: editor), finish: finish, chooseProject: changeProject)
                    .id([editor.form.id.uuidString, editor.project.id])
            } else if model.state.isNull {
                Text("Connect to the service to load tasks.")
                Button("Refresh") { model.refresh() }.desktopAction(.primary)
            } else if model.state["projects"].items.isEmpty {
                Text("Add a project before creating tasks.")
                Button("Add project…") { model.addProject() }.desktopAction(.primary)
            } else if model.choosingTaskProject {
                VStack(alignment: .leading, spacing: studio.gap) {
                    Label("New task", systemImage: "square.and.pencil").font(studio.title)
                    Text(model.state.taskProjects.isEmpty
                         ? "Return to the board and finish project setup first."
                         : "Choose a project that’s ready for tasks.").foregroundColor(studio.muted)
                    TaskProjectPicker(model: model, change: changeProject)
                    Button("Cancel") { model.filterWorkspace("") }
                        .keyboardShortcut(.cancelAction).desktopAction(.secondary)
                }
                .studioCard().frame(maxWidth: 540)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if !draftsProject.isEmpty && draftsProject == scope.project.id {
                localDrafts(scope)
            } else if !scope.task.isNull && !scope.task["archived"].flag {
                TicketDetail(scope: scope, edit: { request($0, scope: scope) })
                    .id(scope.task.id).padding(studio.gap).frame(maxWidth: 920, alignment: .topLeading)
            } else {
                toolbar(scope)
                Divider()
                HSplitView {
                    board(scope).frame(minWidth: 245, idealWidth: 285, maxWidth: 440)
                    if scope.task.isNull {
                        Text(model.canCreateHere ? "Select a task or choose New task." : "Select a task. Finish setup to create a new one.")
                            .foregroundColor(studio.muted)
                            .frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        TicketDetail(scope: scope, edit: { request($0, scope: scope) })
                            .id(scope.task.id).frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
            }
        }
        .padding(studio.gap).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(studio.colors.canvas)
        .reviewTicketFolder(model, project: model.project)
        .onAppear {
            showRequestedDrafts()
            followSelection()
            beginRequestedTicket()
        }
        .onChange(of: model.creatingTicket) { _ in beginRequestedTicket() }
        .onChange(of: model.requestedDraftList) { _ in showRequestedDrafts() }
        .onChange(of: model.projectID) { id in
            if id != draftsProject { closeDrafts() }
        }
        .onChange(of: model.confirmedForm) { outcome in
            guard let editor, let outcome, outcome.matches(editor.form) else { return }
            finish(nil)
            if let id = outcome.createdTicketID { revealCreation(id, for: editor) }
        }
        .onChange(of: model.taskID) { id in
            if let request = requestedEdit, id != request.taskID { closeDrafts() }
            followSelection()
        }
        .onChange(of: model.task["archived"]) { _ in followSelection() }
        .onChange(of: model.task["lifecycle"]) { _ in followSelection() }
        .onChange(of: leftCreationContext) { if $0 { created = nil } }
        .onChange(of: model.state["revision"]) { _ in selectCreatedTicket() }
        .onChange(of: model.refreshing) { if !$0 { selectCreatedTicket() } }
        .onChange(of: model.busy) { if !$0 { selectCreatedTicket() } }
    }

    private func showRequestedDrafts() {
        guard let project = model.requestedDraftList else { return }
        model.requestedDraftList = nil
        guard editor == nil, !project.isEmpty, model.page == .tickets, model.projectID == project else { return }
        requestedEdit = nil
        draftsProject = project
    }

    private func changeProject(_ id: String) {
        guard model.choosingTaskProject || editor != nil, model.taskID.isEmpty,
              model.page == .tickets, id != model.projectID, model.state.canAddTask(to: id),
              !model.busy, !model.readOnly, model.confirmation == nil, model.pending == nil, model.flushForms() else { return }
        if let editor {
            guard editor.edit == .create, editor.matchesProject(TicketScope(model)),
                  model.state.canAddTask(to: editor.project.id), model.preparation?.owns(editor.form) != true else { return }
            if model.formStatus(editor.form) == .unsaved {
                finish(nil)
            } else if let saved = model.forms(.ticket).first(where: { $0.id == editor.form.id }),
                      saved.fields == editor.localFields, model.formStatus(saved) == .saved {
                move(saved, to: id)
                return
            } else {
                model.showError("Finish saving this draft before changing projects.")
                return
            }
        }
        model.projectID = id
        begin(.create, scope: TicketScope(model))
        model.choosingTaskProject = editor == nil
        if model.choosingTaskProject { model.projectID = "" }
    }

    private func move(_ saved: DesktopForm, to id: String) {
        let previous = saved.fields
        guard !id.isEmpty, let moved = model.moveTaskDraft(saved, to: id, fields: { form in
            var draft = TicketDraft(.create, scope: TicketScope(model), form: form)
            draft.title = previous["title"].text
            draft.description = previous["description"].text
            draft.criteria = previous["criteria"].text
            draft.priority = previous["priority"].number ?? 0
            draft.workflow.main = previous["main"].flag
            return draft.localFields
        }), let draft = TicketDraft(resuming: moved, fields: moved.fields, scope: TicketScope(model)) else {
            model.showError("Couldn’t change projects. Your original local draft is still saved.")
            return
        }
        editor = draft
        model.choosingTaskProject = false
        model.editingTicketID = draft.form.id
        if !previous["ledgerReference"].isNull {
            model.showError("The reference belongs to another project. Review the new project’s agent and workspace.")
        }
    }

    private func beginRequestedTicket() {
        guard model.creatingTicket, model.page == .tickets else { return }
        let followUp = model.followUpDraft
        model.creatingTicket = false
        guard !model.hasDraft, !model.state["projects"].items.isEmpty else { return }
        closeDrafts()
        model.choosingTaskProject = model.projectID.isEmpty && followUp == nil
        let scope = TicketScope(model)
        if !model.choosingTaskProject {
            begin(.create, scope: scope, followUp: followUp)
        }
    }

    private func followSelection() {
        let task = model.task
        if !task.isNull {
            model.choosingTaskProject = false
            section = task["archived"].flag ? "Archive" : task.finished ? "Completed" : "Active"
        }
    }

    private func binding(for initial: TicketDraft) -> Binding<TicketDraft> {
        Binding(get: { editor ?? initial }, set: { updated in
            let status = model.formStatus(updated.form)
            guard editor?.form.id == updated.form.id, model.page == .tickets,
                  model.canTypeInTicket, model.confirmation == nil, !model.readOnly,
                  updated.form.scope.projectID == model.projectID, updated.form.scope.taskID == model.taskID,
                  updated.form.scope.identity == model.identity, status != .stale, status != .uncertain else { return }
            let inherited = status == .unsaved && editor?.startingBranch == "" && !updated.startingBranch.isEmpty &&
                updated.title.isEmpty && updated.description.isEmpty && updated.criteria.isEmpty
            editor = updated
            if inherited { return }
            model.saveForm(updated.form, fields: updated.localFields)
        })
    }

    private func request(_ edit: TicketEdit, scope: TicketScope) {
        guard scope.current, !scope.project.isNull else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let forms = model.forms(.ticket)
        if forms.contains(where: { edit == .create || $0.scope.taskID == scope.task.id }) {
            draftsProject = scope.project.id
            requestedEdit = (edit, scope.task.id, scope.task["version"])
        } else {
            begin(edit, scope: scope)
        }
    }

    private func closeDrafts() {
        draftsProject = ""
        requestedEdit = nil
    }

    private func startBlock(_ taskID: String) -> String? {
        if !model.formsAvailable { return "Check local storage and refresh to load your drafts." }
        if model.pending?.formID != nil { return "Check the saved request before starting another draft." }
        if model.forms(.ticket).contains(where: { $0.scope.taskID == taskID && model.formStatus($0) == .uncertain }) {
            return "A save may have succeeded. Check the project’s tasks before discarding the uncertain draft."
        }
        return nil
    }

    private func begin(_ edit: TicketEdit, scope: TicketScope,
                       copyingTextFrom saved: DesktopForm? = nil, followUp: DesktopModel.FollowUpDraft? = nil) {
        if let followUp, followUp.identity != model.identity || followUp.projectID != scope.project.id {
            model.showError("The project changed. Open the original task to create a follow-up.")
            return
        }
        guard scope.current, editor == nil, !model.ticketHasEdits, !scope.project.isNull,
              !model.busy, model.confirmation == nil else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        guard edit != .create || model.state.canAddTask(to: scope.project.id) else {
            model.showError("Finish project setup before creating a task.")
            return
        }
        let taskID = edit == .create ? "" : scope.task.id
        if let block = startBlock(taskID) { model.showError(block); return }
        if let saved {
            guard edit == .create, model.verifyTaskTextCopy(saved) else {
                model.showError("Check the saved draft and current project before copying the text.")
                return
            }
        }
        guard edit == .create || !taskID.isEmpty else { model.showError(DesktopError.stale.localizedDescription); return }
        if edit == .create || edit == .workflow {
            model.openOverview(.tickets, revision: scope.revision.text, project: scope.project.id, task: taskID)
            guard model.taskID == taskID, model.target.isNull else { return }
        }
        guard let form = model.makeForm(.ticket, taskID: taskID) else { return }
        var draft = TicketDraft(edit, scope: TicketScope(model), form: form)
        if edit == .create {
            draft.workflow.allowParallel = saved == nil
            if let saved {
                draft.title = saved.fields["title"].text
                draft.description = saved.fields["description"].text
                draft.criteria = saved.fields["criteria"].text
            } else if let followUp {
                draft.setRequest(followUp.request)
                draft.criteria = followUp.criteria.joined(separator: "\n")
                if let selected = followUp.regressionChecks {
                    draft.regressionChecks = selected
                    draft.workflow.checks = draft.workflow.checks.filter { selected.contains($0) }
                }
            } else if let citation = model.ledgerCitationForDraft(projectID: scope.project.id) {
                draft.ledgerReference = ["project_id": .string(scope.project.id), "title": .string(citation.title),
                                         "id": .string(citation.id)]
            }
            model.ledgerCitation = nil
        }
        if edit != .create || saved != nil || followUp != nil || !draft.ledgerReference.isNull {
            model.saveForm(form, fields: draft.localFields)
        }
        closeDrafts()
        editor = draft
        model.editingTicketID = draft.form.id
    }

    private func resume(_ form: DesktopForm, scope: TicketScope) {
        guard scope.current, editor == nil, !model.hasDraft, model.pending?.formID == nil,
              model.formsAvailable, model.formStatus(form) == .saved, model.forms(.ticket).contains(form) else {
            model.showError("This local draft changed or has an unresolved save. Check the current project and request.")
            return
        }
        let original = form.scope
        if original.taskID.isEmpty && !model.state.canAddTask(to: original.projectID) {
            model.showError("Finish project setup before resuming. Your draft stays on this Mac.")
            return
        }
        model.openOverview(.tickets, revision: scope.revision.text, project: original.projectID, task: original.taskID)
        guard model.target.isNull, model.taskID == original.taskID, model.projectID == original.projectID,
              let fields = model.resumeForm(form) else { return }
        guard let draft = TicketDraft(resuming: form, fields: fields, scope: TicketScope(model)) else {
            model.showError("This draft cannot be restored safely. Copy its text and review the current task.")
            return
        }
        closeDrafts()
        editor = draft
        model.editingTicketID = draft.form.id
    }

    @ViewBuilder private func localDrafts(_ scope: TicketScope) -> some View {
        let forms = model.forms(.ticket)
        Text("Drafts on this Mac").font(studio.title)
        Text("Resume a draft or copy its text. Local changes stay on this Mac until you save to the project.")
        if model.pending?.formID != nil {
            Text("Check the saved request before resuming a draft.")
        }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: studio.gap) {
                if forms.isEmpty { Text("No local drafts in this project.").foregroundColor(.secondary) }
                ForEach(forms) { form in
                    TicketDraftRow(model: model, form: form, resume: { resume(form, scope: scope) },
                                   copyText: { begin(.create, scope: scope, copyingTextFrom: form) })
                        .studioCard()
                }
            }.padding(4)
        }
        if let request = requestedEdit, let block = startBlock(request.taskID) {
            Text(verbatim: block)
        }
        HStack {
            Button(scope.task.isNull ? "Back to board" : "Back to task") {
                if scope.task.isNull {
                    model.openOverview(.board, revision: model.state["revision"].text, project: scope.project.id)
                } else {
                    closeDrafts()
                }
            }.keyboardShortcut(.cancelAction)
            Spacer()
            if let request = requestedEdit {
                if scope.task.id != request.taskID || scope.task["version"] != request.version {
                    Text("The task changed. Go back and review it first.")
                } else {
                    Button(request.edit == .create ? "Start another draft" : "Start separate edits") {
                        begin(request.edit, scope: scope)
                    }.disabled(startBlock(request.taskID) != nil)
                }
            }
        }
    }

    private func finish(_ result: J?) {
        guard let original = editor else { return }
        editor = nil
        model.editingTicketID = nil
        if original.edit == .create && model.page == .tickets {
            section = "Active"
            search = ""
        }
        guard let result else { return }
        if original.edit == .create {
            revealCreation(result["entity_id"].text, for: original)
        } else {
            search = ""
        }
    }

    private func revealCreation(_ id: String, for draft: TicketDraft) {
        guard draft.edit == .create, draft.form.scope.taskID.isEmpty, !id.isEmpty else { return }
        created = (id, draft.form.scope, search, section)
        // Cleanup can finish before or after the snapshot containing this ticket.
        selectCreatedTicket()
    }

    private var leftCreationContext: Bool {
        guard let created else { return false }
        let scope = created.scope
        let project = model.project
        guard model.page == .tickets, model.identity == scope.identity, !model.draftDetached,
              model.state["incarnation"].text == scope.identity.incarnation,
              model.projectID == scope.projectID, project.id == scope.projectID,
              project["repository_identity"].text == scope.repository, project["repository_path"].text == scope.path,
              project["base_revision"].text == scope.baseRevision else { return true }
        guard model.taskID.isEmpty, model.sessionID.isEmpty, model.target.isNull,
              model.confirmation == nil, !model.ticketHasEdits else { return true }
        return model.creatingTicket || editor != nil ||
            model.choosingTaskProject || !draftsProject.isEmpty || search != created.search || section != created.section
    }

    private func selectCreatedTicket() {
        guard let created else { return }
        guard !leftCreationContext else { self.created = nil; return }
        let matches = model.state["tasks"].items.filter { $0.id == created.task }
        if model.busy || ((matches.isEmpty || model.readOnly) && model.refreshing) { return }
        self.created = nil
        guard !model.readOnly else { return }
        guard matches.count == 1, matches[0]["project_id"].text == created.scope.projectID else {
            if model.message.isEmpty {
                model.showError("The service recorded the new task, but it is missing from this project. Refresh before creating another.")
            }
            return
        }
        search = ""
        model.openOverview(.inbox, revision: model.state["revision"].text, project: created.scope.projectID, task: created.task)
        if model.page == .inbox && model.projectID == created.scope.projectID && model.taskID == created.task {
            model.beginCreatedPreparationIfNeeded()
        }
    }

    private func toolbar(_ scope: TicketScope) -> some View {
        let project = scope.project
        let paused = project["queue_paused"].flag
        let forms = model.forms(.ticket)
        return HStack {
            if project.isNull {
                Text("Choose a project to see drafts and queue settings.").foregroundColor(.secondary)
            } else {
                Button("Drafts on this Mac (\(forms.count))") {
                    guard scope.current else { return }
                    requestedEdit = nil
                    draftsProject = project.id
                }.desktopAction(.secondary)
                if !model.formsAvailable {
                    Text("Draft storage unavailable.")
                    Button("Refresh") { model.refresh() }
                }
                VStack(alignment: .leading) {
                    Text(paused ? "Manual queue" : "Automatic queue").font(.headline)
                    Text(QueuePreview(model: model, project: project).counts).font(.caption).foregroundColor(studio.muted)
                }
                Button(paused ? "Switch to automatic…" : "Switch to manual…") {
                    scope.submit(scope.automaticStartChange)
                }
                .accessibilityLabel(paused ? "Start queued tasks automatically" : "Switch to manual starts")
                DesktopHelp("Start queued tasks", "Automatic starts use credits when work begins. Switching to Manual leaves running work and separately approved starts in place.")
            }
            Spacer()
            Menu("More") {
                Button("Projects") { scope.open(.projects) }
                Button("AI tools") { scope.open(.providers) }
            }.fixedSize()
        }
    }

    private func board(_ scope: TicketScope) -> some View {
        let needle = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let drafts = model.forms(.ticket).filter { form in
            guard section == "Active", !scope.project.isNull else { return false }
            return needle.isEmpty || localDraftTitle(form, model).localizedCaseInsensitiveContains(needle) ||
                form.fields["description"].text.localizedCaseInsensitiveContains(needle)
        }
        let rows = scope.visibleTasks.filter { row in
            guard scope.project.isNull || row["project_id"].text == scope.project.id else { return false }
            let status = row["archived"].flag ? "Archive" : row.finished ? "Completed" : "Active"
            return status == section && (needle.isEmpty || row.ticketName.localizedCaseInsensitiveContains(needle)
                || row["description"].text.localizedCaseInsensitiveContains(needle))
        }
        let lanes = ["awaiting_review", "backlog", "ready", "in_progress", "validation", "done", "ended", "cancelled"]
        let groups = Dictionary(grouping: rows) { boardLifecycle($0) }
        let other = Set(groups.keys).subtracting(lanes).sorted()
        return VStack(alignment: .leading) {
            Picker("Show tasks", selection: Binding(get: { section }, set: { newSection in
                if section != newSection && !model.ticketHasEdits {
                    section = newSection
                    model.taskID = ""
                }
            })) {
                ForEach(["Active", "Completed", "Archive"], id: \.self) { Text($0).tag($0) }
            }.pickerStyle(.segmented).labelsHidden()
            HStack {
                TextField("Filter tasks", text: $search).desktopFind($searching)
                Button { searching = true } label: { Image(systemName: "magnifyingglass") }
                    .desktopIcon("Find tasks", help: "Find tasks (⌘F)")
            }
            HStack {
                Text(rows.count == 1 ? "1 project task" : "\(rows.count) project tasks").foregroundColor(.secondary)
                Spacer()
                Toggle("Group by status", isOn: $grouped)
            }.font(studio.secondary)
            if rows.isEmpty && drafts.isEmpty {
                Text(needle.isEmpty ? "No tasks here." : "No tasks match this search.").foregroundColor(.secondary)
                if !needle.isEmpty { Button("Clear search") { search = "" } }
                Spacer()
            } else {
                List(selection: Binding<String?>(get: { scope.task.isNull ? nil : scope.task.id }, set: { id in
                    guard let id, scope.current, !model.ticketHasEdits, rows.contains(where: { $0.id == id }) else { return }
                    model.taskID = id
                })) {
                    if !drafts.isEmpty {
                        Section("Drafts on this Mac") {
                            ForEach(drafts) { form in
                                VStack(alignment: .leading, spacing: studio.rowGap) {
                                    Text(verbatim: localDraftTitle(form, model)).font(.headline).lineLimit(2)
                                    if model.formStatus(form) == .saved && model.pending?.formID == nil {
                                        Button("Resume") { resume(form, scope: scope) }.buttonStyle(.link)
                                    } else {
                                        Button("Review local drafts") {
                                            requestedEdit = nil
                                            draftsProject = scope.project.id
                                        }.buttonStyle(.link)
                                    }
                                }
                            }
                        }
                    }
                    if grouped {
                        ForEach(lanes + other, id: \.self) { lifecycle in
                            if let items = groups[lifecycle] {
                                Section(header: Text(ticketLabel(lifecycle))) { cards(items) }
                            }
                        }
                    } else { cards(rows) }
                }
            }
        }.padding(.trailing, studio.gap).frame(maxHeight: .infinity, alignment: .top)
    }

    private func boardLifecycle(_ task: J) -> String {
        if task["lifecycle"] == "cancelled", model.state.taskEnd(for: task)?.phase == .ended { return "ended" }
        return task["lifecycle"].text
    }

    private func cards(_ rows: [J]) -> some View {
        ForEach(rows, id: \.id) { row in
            let project = model.state["projects"].items.first { $0.id == row["project_id"].text }
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: row["title"].text).font(studio.body.weight(.semibold)).lineLimit(2)
                let status = ticketLabel(boardLifecycle(row))
                Text(verbatim: "\(status) · \(priorityLabel(row["priority"].number ?? 0)) priority")
                    .help(row.id)
                Text(verbatim: (project?["display_name"].text ?? "") + (row.single ? " · Single agent" : " · TRIP team"))
                    .foregroundColor(studio.muted).lineLimit(1)
                if row.finished {
                    Button("Open task") {
                        model.openOverview(.inbox, revision: model.state["revision"].text, project: row["project_id"].text, task: row.id)
                    }.buttonStyle(.link)
                }
                let active = model.state.startRequest(for: row.id)
                if !active.isNull {
                    Text(verbatim: "Start requested · " + active["reason"].text).bold()
                } else if let project, row.editable {
                    Text(verbatim: TicketQueueState(task: row, project: project, decisions: model.state["decisions"].items, access: model.teamAccess(project)).progress.message).bold()
                } else if let ticket = model.workspaceIndex.tickets.first(where: { $0.id == row.id }),
                   ticket.status != status {
                    Text(verbatim: ticket.status).bold()
                }
            }.font(studio.secondary).padding(.vertical, studio.rowGap)
                .frame(minHeight: studio.metrics.taskRowHeight, alignment: .leading).tag(row.id)
        }
    }
}

@MainActor
private func localDraftTitle(_ form: DesktopForm, _ model: DesktopModel) -> String {
    let taskID = form.scope.taskID
    if !form.fields["title"].text.isEmpty { return form.fields["title"].text }
    if taskID.isEmpty { return "Untitled task" }
    if model.formStatus(form) == .stale { return "Earlier task edits" }
    return model.state["tasks"].items.first {
        $0.id == taskID && $0["project_id"].text == form.scope.projectID
    }?["title"].text ?? "Task unavailable"
}

@MainActor
private struct TicketDraftRow: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let form: DesktopForm
    let resume: () -> Void
    let copyText: () -> Void

    private var fields: J { form.fields }
    private var title: String { localDraftTitle(form, model) }

    var body: some View {
        let edit = TicketEdit(fields: fields, taskID: form.scope.taskID)
        let status = model.formStatus(form)
        let canCopy = model.canCopyTaskText(form)
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                VStack(alignment: .leading) {
                    Text(verbatim: title).font(.headline).lineLimit(2)
                    Text(verbatim: edit?.title ?? "Previous draft · Copy the text to start again").foregroundColor(.secondary)
                }
                Spacer()
                if status == .saved && edit != nil {
                    Button("Resume", action: resume)
                        .disabled(!model.formsAvailable || model.pending?.formID != nil)
                        .accessibilityLabel(Text("Resume \(title)"))
                } else if canCopy {
                    Button("Copy text to new draft", action: copyText)
                        .disabled(!model.formsAvailable || model.pending != nil || model.busy)
                }
                Button("Discard…", role: .destructive) {
                    if model.forms(.ticket).contains(form) { _ = model.discardForm(form) }
                }.disabled(model.pending?.formID == form.id)
            }
            if canCopy {
                Text("This draft is read-only. Copy your request and expected results, then choose an agent and permissions again.")
                    .font(.callout)
            } else {
                DesktopFormNotice(model: model, form: form)
            }
            if let version = form.scope.taskVersion {
                Text(verbatim: "\(form.scope.taskID) · Version \(version)").font(.caption).textSelection(.enabled)
            }
            if status == .stale {
                Text(verbatim: "Saved project folder · " + form.scope.path).textSelection(.enabled)
            }
            if !fields["single"].isNull {
                Text(verbatim: (fields["single"].flag ? "Single agent" : "TRIP team") +
                    (fields["main"].flag ? " · Original folder · Legacy" : " · Separate workspace"))
            }
            if !fields["description"].text.isEmpty {
                Text(verbatim: fields["description"].text).lineLimit(2).foregroundColor(.secondary)
            }
            StudioDisclosure("Saved text and settings") {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(["title", "description", "criteria", "dependency", "configuration", "profile"], id: \.self) { key in
                        if !fields[key].text.isEmpty {
                            Text(key == "criteria" ? "Expected results" : ticketLabel(key)).bold()
                            Text(verbatim: fields[key].text)
                        }
                    }
                    if let priority = fields["priority"].number { Text("Priority · " + priorityLabel(priority)) }
                    if !fields["main"].flag && fields["startingBranch"].present {
                        Text(verbatim: "Starting branch · " + fields["startingBranch"].text)
                    }
                    if fields["single"].flag && !fields["writerChoice"].isNull {
                        Text(verbatim: "Agent · " + TicketRole(fields["writerChoice"]).summary)
                    }
                    if !fields["checks"].items.isEmpty {
                        Text(verbatim: "Checks · " + fields["checks"].items.map(\.text).joined(separator: ", "))
                    }
                    ForEach(fields["roles"].fields.keys.sorted(), id: \.self) { role in
                        let choice = TicketRole(fields["roles"][role])
                        Text(verbatim: "\(ticketLabel(role)) · \(choice.provider) · \(choice.model) · \(choice.effort)")
                    }
                    Text(verbatim: "Local draft · " + form.id.uuidString).font(.caption)
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }
        }
    }
}

@MainActor
private struct TicketEditor: View {
    @Environment(\.studio) private var studio
    let scope: TicketScope
    @Binding var draft: TicketDraft
    let finish: (J?) -> Void
    let chooseProject: (String) -> Void
    @FocusState private var writingTitle: Bool
    @FocusState private var writingRequest: Bool
    @State private var inspection = RuntimeInspection(preview: .null)
    @State private var inspected: J = .null
    @State private var inspectionFailed = false
    @State private var retryInspection = 0
    @State private var fullAccess = false
    @State private var permissions: TaskChoices?
    @State private var branches = LocalBranches()
    @State private var copied = false

    private var defaultChoices: TaskChoices { draft.project.defaultChoices(single: draft.workflow.single) }
    private var initialChoices: TaskChoices { draft.edit == .fields ? draft.task.savedChoices ?? .usual : defaultChoices }
    private var choices: TaskChoices { (permissions ?? initialChoices).applicable(single: draft.workflow.single) }
    private var editingPermissions: Bool { draft.edit == .fields && permissions != nil && choices != initialChoices }
    private var unchangedFields: Bool { draft.localFields.matchesUnchangedTaskFields(scope.task) }
    private var offersChoices: Bool { !fullAccess && !draft.workflow.main && fullAccessIssue == nil }
    private var reviewedChoices: TaskChoices? { offersChoices && choices.needsReview ? choices : nil }
    private var reviewsAccess: Bool { fullAccess || reviewedChoices != nil }

    private var model: DesktopModel { scope.model }
    private var status: DesktopFormStatus { model.formStatus(draft.form) }
    private var stale: Bool {
        status == .stale || !draft.matchesProject(scope) || draft.task.id != scope.task.id ||
            (draft.edit == .create && !model.state.canAddTask(to: draft.project.id))
    }
    private var locked: Bool { stale || status == .uncertain || model.preparation?.owns(draft.form) == true }
    private var saveIssue: String? {
        if model.pending != nil { return "Check the saved request before saving to the project." }
        if !model.formsAvailable || !model.storageAvailable { return "Check local storage and refresh before saving to the project." }
        if model.forms(.ticket).contains(where: {
            $0.scope.taskID == draft.task.id && $0.id != draft.form.id && model.formStatus($0) == .uncertain
        }) {
            return "An earlier save is unconfirmed. Finish later and check Drafts on this Mac."
        }
        if draft.edit == .create && !draft.workflow.main &&
            !branches.offers(draft.startingBranch, project: draft.project, model: model) {
            return "Choose a verified starting branch or finish later."
        }
        return draft.issue(scope)
    }

    var body: some View {
        if stale {
            recovery.studioCard()
        } else {
            editor
        }
    }

    private var recovery: some View {
        let text = draft.recoveryText
        return VStack(alignment: .leading, spacing: studio.gap) {
            Text(draft.edit == .create && !model.state.canAddTask(to: draft.project.id)
                 ? "This project can’t accept new tasks" : "This task changed or is unavailable").font(studio.title)
            Text(verbatim: draft.project["display_name"].text + " · " + draft.edit.title)
            Text("Copy the text and settings now. Finish later keeps your local edits and returns to the board.")
            if status == .failed || status == .uncertain {
                DesktopFormNotice(model: model, form: draft.form)
            }
            ScrollView {
                Text(verbatim: text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                Button("Copy") {
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(text, forType: .string)
                    if !copied { model.showError("Couldn’t copy the edits. Select the text and try again.") }
                }.desktopAction(.secondary).disabled(text.isEmpty)
                if copied { Text("Copied task text").foregroundColor(.secondary) }
                Spacer()
                Button("Finish later", action: finishRecovery)
                    .keyboardShortcut(.cancelAction).desktopAction(.primary)
            }
        }
    }

    private var editor: some View {
        let creating = draft.edit == .create
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text(draft.edit.title).font(studio.title)
                if !creating { Text(verbatim: draft.project["display_name"].text).foregroundColor(.secondary) }
                DesktopHelp("Local drafts", "Edits save on this Mac. Once saved to the project, the task replaces the local copy. Saving a draft never queues work or grants full access.")
                if creating {
                    Spacer()
                    Button(action: closeDraft) { Image(systemName: "xmark").frame(width: studio.row, height: studio.row).contentShape(Rectangle()) }
                        .buttonStyle(.plain).keyboardShortcut(.cancelAction)
                        .help("Close. Edits stay on this Mac.")
                        .accessibilityLabel("Close. Edits stay on this Mac.")
                        .disabled(model.busy)
                }
            }
            if !draft.task.isNull { Text(verbatim: draft.task.ticketName).font(.headline).lineLimit(2) }
            GeometryReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        editorContent(width: proxy.size.width)
                    }.padding(studio.rowGap).frame(maxWidth: .infinity, alignment: .leading)
                }
                .disabled(locked)
            }
            Divider()
            footer.disabled(model.busy)
        }
        .padding(studio.gap)
        .frame(maxWidth: 1120, alignment: .leading)
        .background(studio.colors.canvas)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .onAppear {
            writingRequest = creating
            writingTitle = draft.edit == .fields
        }
        .task(id: inspectionKey) { await checkProviders() }
    }

    @ViewBuilder private func editorContent(width: CGFloat) -> some View {
        if draft.edit == .create {
            if width >= 840 {
                HStack(alignment: .top, spacing: studio.gap) {
                    newTask.studioCard()
                    taskOptions.studioCard().frame(width: min(width * 0.44, 480))
                }
            } else {
                newTask.studioCard()
                taskOptions.studioCard()
            }
            if !draft.workflow.main {
                StartingBranchPicker(model: model, project: draft.project, choices: $branches,
                                     name: $draft.startingBranch, inheritDefault: true).studioCard()
            }
        } else if draft.edit == .fields {
            if width >= 820 {
                HStack(alignment: .top, spacing: studio.gap) {
                    fields.disabled(editingPermissions).studioCard().frame(maxWidth: .infinity, alignment: .leading)
                    settings.studioCard().frame(width: min(width * 0.42, 480), alignment: .leading)
                }
            } else {
                fields.disabled(editingPermissions).studioCard()
                settings.studioCard()
            }
        } else {
            VStack(alignment: .leading, spacing: studio.gap) { otherEdits }.studioCard()
        }
        if draft.edit == .fields || draft.edit == .workflow {
            if draft.workflow.main {
                Text("The saved task uses the original folder. New work requires a separate workspace.")
            } else {
                let plan = model.state.workspacePlan(for: draft.task)
                if !plan.isNull { Text(verbatim: plan.workspaceRunSummary).textSelection(.enabled) }
                if draft.task.mainCheckout {
                    Text("Save this change, then open Details → Workspace setup to review the starting branch before queueing. If the change is refused, copy the request into a new draft.")
                } else if plan["reserved_base"].present {
                    Text("This task keeps its reserved starting commit. You can’t change its starting branch in Workspace setup.")
                } else {
                    Text("Save your edits or discard the local draft if you have no changes. Then open Workspace setup in Details or Workflow to review or change the starting branch.")
                }
            }
        }
    }

    @ViewBuilder private var otherEdits: some View {
        switch draft.edit {
        case .workflow:
            workflowChoices
            if draft.task.retired {
                Text("This preset is no longer available. Choose another option in Project setup.")
            }
            if draft.task["lifecycle"] == "ready" {
                Text("Save to return this task to Drafts. Then choose Queue task to check access again.")
            }
        case .addDependency:
            Picker("Depends on", selection: $draft.dependency) {
                Text("Choose a task").tag("")
                ForEach(draft.candidates(scope.visibleTasks), id: \.id) {
                    Text(verbatim: $0.ticketName).tag($0.id)
                }
            }
        case .create, .fields: EmptyView()
        }
    }

    @ViewBuilder private var footer: some View {
        let issue = saveIssue
        let creating = draft.edit == .create
        let blank = creating && status == .unsaved
        let canQueue = model.preparation == nil && compatibilityIssue == nil && inspectionKey == inspected &&
            (!fullAccess || fullAccessIssue == nil)
        let blocked = locked || issue != nil || status == .failed || status == .unsaved
        if !blank { DesktopFormNotice(model: model, form: draft.form) }
        if creating && !draft.workflow.main && !draft.startingBranch.isEmpty {
            Text(verbatim: "Starting branch · " + draft.startingBranch).font(.callout).textSelection(.enabled)
        }
        if !locked && creating && model.preparation != nil {
            Text("You can save a draft. Finish or stop the current checks before queueing it.")
                .fixedSize(horizontal: false, vertical: true)
        }
        if !blank && !locked, let reason = issue {
            HStack {
                Text(verbatim: reason).foregroundColor(studio.colors.bad).fixedSize(horizontal: false, vertical: true)
            }
        } else if creating {
            if reviewsAccess {
                Text(scope.project["queue_paused"].flag
                     ? (fullAccess || reviewedChoices?.start == .eligible
                        ? "Queue task waits for you. Authorizing can start work even in Manual mode and use credits."
                        : "Queue task uses the usual prompts. Both choices wait for your Start in Manual mode.")
                     : "Queue task uses the usual prompts. Queueing or authorizing can start work and use credits.")
            } else if scope.project["queue_paused"].flag {
                Text("Manual queue · This task will wait for you.").foregroundColor(studio.muted)
            } else {
                Text("Automatic queue · This task may start immediately and use credits.").fontWeight(.medium)
            }
        }
        HStack {
            if !creating {
                Button("Finish later", action: closeDraft).keyboardShortcut(.cancelAction).desktopAction(.secondary)
                    .disabled(editingPermissions)
            }
            if blank {
                Button("Close", action: closeDraft)
            } else {
                Button("Discard draft…", role: .destructive) {
                    if model.discardForm(draft.form) {
                        finish(nil)
                        if draft.edit == .create { model.filterWorkspace(scope.project.id) }
                    }
                }.disabled(model.pending?.formID == draft.form.id)
            }
            Spacer()
            Button(draft.edit.saveLabel + "…") { save(queue: false) }
                .keyboardShortcut("s").desktopAction(creating ? .secondary : .primary)
                .disabled(blocked || editingPermissions)
            if creating {
                if reviewsAccess {
                    Button("Review and authorize…") { save(queue: true, reviewAccess: true) }
                        .desktopAction(.secondary).disabled(blocked || !canQueue)
                }
                Button("Queue task…") { save(queue: true) }
                    .desktopAction(.primary).disabled(blocked || !canQueue)
            }
        }
    }

    private func closeDraft() {
        let creating = draft.edit == .create
        if finishLater(), creating { model.filterWorkspace(scope.project.id) }
    }

    private func finishRecovery() {
        let form = draft.form
        guard stale, model.ticketHasEdits, !model.busy, !model.readOnly, model.confirmation == nil,
              model.page == scope.page, model.identity == form.scope.identity,
              model.projectID == form.scope.projectID else {
            model.showError("Check the original project and copy these edits before leaving.")
            return
        }
        let selection = TicketScope(model)
        guard selection.current, selection.identity == form.scope.identity, selection.project.id == form.scope.projectID,
              selection.task.isNull || selection.task.id == form.scope.taskID else {
            model.showError("The selection changed. Copy your edits and check the original project.")
            return
        }
        guard model.formsAvailable else {
            model.showError("Local drafts are unavailable. Copy the edits and refresh before leaving.")
            return
        }
        guard finishLater() else { return }
        model.openOverview(.board, revision: selection.revision.text, project: form.scope.projectID)
    }

    private func savedDraft() -> DesktopForm? {
        guard !model.busy, model.confirmation == nil, model.flushForms() else { return nil }
        let form = draft.form
        guard let saved = model.forms(.ticket).first(where: {
            $0.id == form.id && $0.scope == form.scope && $0.fields == draft.localFields
        }) else {
            model.showError("The saved draft no longer matches these edits. Copy them before leaving.")
            return nil
        }
        return saved
    }

    @discardableResult
    private func finishLater() -> Bool {
        if draft.edit == .create && status == .unsaved {
            finish(nil)
            return true
        }
        guard let saved = savedDraft(), model.canCloseTicket(saved) else { return false }
        finish(nil)
        return true
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Title").font(.headline)
            TextField("Title", text: $draft.title).focused($writingTitle)
            Text("Description").font(.headline)
            TextEditor(text: $draft.description).frame(minHeight: studio.bodySize * 10).border(studio.border)
                .accessibilityLabel("Description")
            Text("Expected results · One per line").font(.headline)
            TextEditor(text: $draft.criteria).frame(minHeight: studio.bodySize * 7).border(studio.border)
                .accessibilityLabel("Expected results, one per line")
            finishLinePreview
        }
    }

    private var settings: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Task settings").font(.headline)
            Picker("Priority", selection: $draft.priority) {
                ForEach([-1, 0, 1] as [Int64], id: \.self) { Text(priorityLabel($0)).tag($0) }
                if !(-1...1).contains(draft.priority) { Text(String(draft.priority)).tag(draft.priority) }
            }.disabled(editingPermissions)
            Group {
                Text(verbatim: draft.workflow.summary(scope.execution))
                Text("Use Workflow to change roles, checks or workspace separately.")
                if canEditPermissions {
                    Text("Task permissions").font(.headline)
                    TaskPermissionPicker(choices: Binding(get: { choices }, set: { permissions = $0 }),
                                         single: draft.task.single)
                        .disabled(!unchangedFields || model.busy)
                    Text(unchangedFields
                         ? "Save permissions separately. This closes the editor without authorizing or starting work."
                         : "Save your task edits first. Then reopen Edit task to change permissions.")
                    HStack {
                        Button("Save permissions", action: savePermissions)
                            .disabled(!editingPermissions || !unchangedFields || status != .saved || saveIssue != nil || model.busy)
                        if editingPermissions {
                            Button("Reset permissions") { permissions = nil }
                        }
                    }
                } else {
                    if let choices = draft.task.savedChoices {
                        Text(verbatim: "Task permissions · " + choices.summary(single: draft.task.single))
                    }
                    if editingPermissions { Button("Reset permissions") { permissions = nil } }
                }
                if draft.task["lifecycle"] == "ready" {
                    Text("Saving returns this task to Drafts.")
                }
            }
        }
    }

    private var canEditPermissions: Bool {
        let task = draft.task
        let access = task["task_access"]
        return draft.edit == .fields && task.editable && task.workspaceCurrent && !task.mainCheckout &&
            task["lifecycle"] == "backlog" && !task.retired && !access.revocableGrant.present &&
            !access["state"].oneOf("active", "blocked") &&
            (task.savedChoices != nil || (access["consent"]["choices"].isNull && access["state"].oneOf("available", "needs_preparation"))) &&
            model.state.startRequest(for: task.id).isNull && !model.workspaceIndex.restoreHeld &&
            model.preparation == nil && !model.readOnly
    }

    private func savePermissions() {
        let selected = choices
        guard canEditPermissions, editingPermissions, unchangedFields, !locked, saveIssue == nil,
              selected.allowed(single: draft.task.single),
              scope.current, draft.task == scope.task, draft.project == scope.project,
              let saved = savedDraft(), model.closeUnchangedTaskForm(saved) else {
            model.showError("Check the saved task and local drafts before changing permissions.")
            return
        }
        finish(nil)
        scope.saveChoices(selected)
    }

    private var newTask: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            TaskProjectPicker(model: model, change: chooseProject)
            if model.state.taskProjects.count > 1 {
                Text("Changing projects moves the request, expected results and priority. The new project’s defaults replace your settings. Full access resets to off.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            Text("What should change?").font(.title3.bold())
            TextEditor(text: Binding(get: { draft.description }, set: { draft.setRequest($0) }))
                .focused($writingRequest).frame(minHeight: studio.bodySize * 8)
                .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(writingRequest ? studio.colors.accent : studio.border))
                .accessibilityLabel("Task description")
            if let requested = draft.regressionChecks {
                if !draft.workflow.single {
                    Text("The team proposes tests in its plan. You can review them before approving.")
                        .font(.callout).foregroundColor(.secondary)
                } else if draft.workflow.checks.isEmpty {
                    Text(requested.isEmpty ? "No project tests selected. Open Task settings to review tests."
                         : "The original test isn’t selected. Open Task settings to review tests.")
                        .font(.callout).foregroundColor(.secondary)
                } else if draft.workflow.checks != requested {
                    Text("The selected tests have changed. Review Project tests before starting.")
                        .font(.callout).foregroundColor(.secondary)
                }
            }
            if !draft.ledgerReference.isNull {
                HStack {
                    Label(draft.ledgerReference["title"].text, systemImage: "book.closed").lineLimit(2)
                    Spacer()
                    Button("Remove reference") { draft.ledgerReference = .null }
                }
            }
            expectedResults
            StudioDisclosure("Title and priority") {
                VStack(alignment: .leading, spacing: studio.gap) {
                    TextField("Title", text: $draft.title).textFieldStyle(.roundedBorder)
                    Picker("Priority", selection: $draft.priority) {
                        ForEach([-1, 0, 1] as [Int64], id: \.self) { Text(priorityLabel($0)).tag($0) }
                    }
                }.padding(.vertical, 6)
            }
        }
    }

    private var taskOptions: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Who will do it?").font(.title3.bold())
            workflowChoices
            if currentWorkflowReady && !draft.workflow.main {
                Divider()
                Toggle("Full access · You review the result", isOn: $fullAccess)
                    .disabled(!fullAccess && fullAccessIssue != nil)
                if let issue = fullAccessIssue {
                    Label(issue, systemImage: "info.circle").fixedSize(horizontal: false, vertical: true)
                } else if fullAccess {
                    Text("Review access once for this task. New settings and paid checks need separate approval.")
                        .font(.callout).fixedSize(horizontal: false, vertical: true)
                    Text(taskAccessNotice(usesClaude: plannedProfiles.contains { $0.1["provider"] == "claude" }))
                        .font(.caption).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
                } else {
                    Text("Keep approval steps, or review permissions once for this task.")
                        .font(.caption).foregroundColor(.secondary)
                }
                if offersChoices {
                    Text("Task permissions").font(.headline)
                    TaskPermissionPicker(choices: Binding(get: { choices }, set: { permissions = $0 }),
                                         single: draft.workflow.single)
                    Text(choices.needsReview
                         ? "Saving authorizes nothing. You review the exact scope before this task can use these permissions."
                         : "This task uses the usual prompts.")
                        .font(studio.secondary).foregroundColor(studio.muted)
                    if choices != defaultChoices {
                        Button("Use project defaults") { permissions = nil }.desktopAction(.secondary)
                    }
                }
            }
        }
    }

    private var fullAccessIssue: String? {
        if let issue = taskAccessIssue(providers: plannedProfiles.map { $0.1["provider"].text }) {
            return issue
        }
        guard inspected == inspectionKey, compatibilityIssue == nil else { return nil }
        for (role, profile) in plannedProfiles {
            let issue = draft.workflow.single
                ? inspection.writerAccessIssue
                : inspection.issue(profile, role: role, fullAccess: true)
            if let issue { return ticketLabel(role) + " · " + issue }
        }
        return nil
    }

    private var expectedResults: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack {
                Text("How will you know it’s done?").font(.headline)
                Text("Optional · One per line").foregroundColor(studio.muted)
            }
            TextEditor(text: $draft.criteria).frame(minHeight: studio.bodySize * 6).border(studio.border)
                .accessibilityLabel("Expected results")
            finishLinePreview
        }
    }

    @ViewBuilder private var finishLinePreview: some View {
        if draft.workflow.single, draft.criteria.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            Text(verbatim: "Finish line · " + (draft.criteriaValues.items.first?.text ?? ""))
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var currentWorkflowReady: Bool {
        draft.workflow.single ? draft.workflow.hasReadyWriter(scope.execution) : scope.execution.tripReady
    }

    @ViewBuilder private var workflowChoices: some View {
        if draft.workflow.main {
            SeparateWorkspaceChoice {
                guard scope.current, !locked else { return }
                fullAccess = false
                draft.workflow.main = false
            }
        } else {
            isolatedWorkflow
        }
    }

    @ViewBuilder private var isolatedWorkflow: some View {
        RunWithMenu(model: model, project: scope.project, current: draft.workflow.selection) { choice in
            guard scope.current, !draft.workflow.main, choice["workspace_mode"] == "isolated_worktree" else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            fullAccess = false
            draft.workflow = TicketWorkflow(task: ["workflow": choice], execution: scope.execution)
            draft.roles = TeamPreset.choices(choice["trip_team"]["roles"]) ?? [:]
            draft.teamPreset = choice["trip_team"]["preset"]
            permissions = draft.workflow.main ? nil : permissions?.applicable(single: draft.workflow.single)
        }
        if !currentWorkflowReady {
            StudioBadge("Choose an enabled workflow", .pending)
            Button("Open Project setup") { model.openProjectSetup() }
        } else if draft.workflow.single {
            TicketWriterFields(value: $draft.workflow, execution: scope.execution)
            if draft.edit == .workflow { finishLinePreview }
        } else {
            TeamReview(roles: draft.resolvedTeam, preset: draft.teamPreset)
        }
        Text("Local checks are free. Real work can use credits and pause for your review.")
            .font(.callout).foregroundColor(studio.muted)
        workspaceOptions
    }

    @ViewBuilder private var workspaceOptions: some View {
        Text("Separate workspace").font(.headline)
        RunAloneChoice(parallel: Binding(get: { draft.workflow.allowParallel }, set: {
            draft.workflow.allowParallel = $0
            fullAccess = false
        }))
        workspaceSummary
        if !plannedProfiles.isEmpty {
            if let issue = compatibilityIssue {
                VStack(alignment: .leading, spacing: 6) {
                    Label(issue, systemImage: "exclamationmark.triangle.fill")
                        .foregroundColor(studio.colors.bad).fixedSize(horizontal: false, vertical: true)
                    Button("Check again") { retryInspection += 1 }
                        .help("Check the installed tools again. This does not download compatibility updates.")
                    Button("Project setup") { model.openProjectSetup() }
                }
            }
        }
    }

    private var workspaceSummary: some View {
        let project = scope.project
        let occupied = scope.visibleTasks.first {
            $0.id != draft.task.id && $0["project_id"].text == project.id && !$0.finished &&
                !$0["active_attempt"].isNull && !model.state.parkedTask($0)
        }
        let automatic: String
        if (fullAccess && fullAccessIssue == nil) || reviewedChoices?.start == .eligible {
            automatic = "Approving access lets this task start automatically."
        } else {
            automatic = project["queue_paused"].flag ? "Manual starts." : "Automatic starts."
        }
        return VStack(alignment: .leading, spacing: 5) {
            Label(project["repository_path"].text, systemImage: "folder").lineLimit(2).truncationMode(.middle)
                .textSelection(.enabled)
            Text("This task gets its own Git worktree and branch. Your editor and staging area stay unchanged.")
            if draft.edit == .create {
                Text("Choose Save for later, then Workspace setup to review staged or working versions, private copies and the setup script before queueing.")
            }
            if draft.workflow.allowParallel {
                Label("May run alongside compatible tasks when there is room. " + automatic, systemImage: "square.stack")
            } else if let occupied {
                Label("May wait for “\(occupied["title"].text)” to finish. " + automatic, systemImage: "clock")
            } else {
                Label(automatic, systemImage: "clock")
            }
        }.fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
            .padding(studio.inset).background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    private var plannedProfiles: [(String, J)] {
        guard !draft.workflow.main, currentWorkflowReady, draft.edit == .create || draft.edit == .workflow else { return [] }
        if draft.workflow.single {
            guard let choice = draft.workflow.writer(scope.execution), choice.complete else { return [] }
            return [("Agent", choice.config)]
        }
        let roles = draft.resolvedTeam
        return ticketRoles.compactMap { key in
            guard let role = roles[key], role.complete else { return nil }
            return (key, role.config)
        }
    }

    private var inspectionKey: J {
        [.string(scope.project.id), .bool(draft.workflow.single), .array(plannedProfiles.map { $0.1 }),
         .int(Int64(retryInspection)), .string(scope.identity?.incarnation ?? "")]
    }

    private var compatibilityIssue: String? {
        providerIssue ?? changedTool
    }

    private var changedTool: String? {
        guard inspected == inspectionKey, currentWorkflowReady else { return nil }
        return draft.workflow.changedTool(in: model.state, project: scope.project, profiles: plannedProfiles, inspection: inspection.preview)
    }

    private var providerIssue: String? {
        guard inspected == inspectionKey else { return nil }
        if inspectionFailed { return "Couldn’t check installed tools. Save a draft or check again." }
        do {
            for (role, profile) in plannedProfiles {
                let problem = try draft.workflow.single
                    ? inspection.writerIssue(profile)
                    : inspection.issue(profile, role: role)
                if let problem { return ticketLabel(role) + " · " + problem }
            }
        } catch { return "Couldn’t confirm compatibility. Review installed tools in AI tools." }
        return nil
    }

    private func checkProviders() async {
        let key = inspectionKey
        let profiles = plannedProfiles.map { $0.1 }
        guard !profiles.isEmpty else { return }
        inspectionFailed = false
        inspected = .null
        do {
            let preview = try await RuntimeInspection.inspect(profiles, model: model, single: draft.workflow.single)
            guard !Task.isCancelled, inspectionKey == key else { return }
            inspection = preview
        } catch {
            guard !Task.isCancelled, inspectionKey == key else { return }
            inspectionFailed = true
        }
        inspected = key
    }

    private func save(queue: Bool, reviewAccess: Bool = false) {
        guard scope.current, !locked, !editingPermissions, saveIssue == nil, !queue || draft.edit == .create,
              !reviewAccess || (queue && reviewsAccess),
              !queue || (model.preparation == nil && (!draft.workflow.single || !draft.criteriaValues.items.isEmpty)),
              !queue || !fullAccess || fullAccessIssue == nil,
              !queue || (inspected == inspectionKey && compatibilityIssue == nil),
              let saved = savedDraft(), model.resumeForm(saved) != nil else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        submit(draft, in: scope, queue: queue, reviewAccess: reviewAccess)
    }

    private func submit(_ value: TicketDraft, in current: TicketScope, queue: Bool, reviewAccess: Bool) {
        guard current.current, value.issue(current) == nil,
              (value.edit != .create && value.edit != .workflow) || value.workflow.issue(current.execution) == nil else {
            model.showError("The task settings changed. Review this draft before continuing.")
            return
        }
        let reviewed = reviewAccess ? reviewedChoices : nil
        let reviewFullAccess = reviewAccess && fullAccess
        let changedChoices = value.edit == .create && !queue && offersChoices && choices != defaultChoices ? choices : nil
        let preparing = queue && (reviewAccess || value.needsPreparation(current.project, access: model.teamAccess(current.project)))
        let request = value.request(execution: current.execution, tasks: model.state["tasks"].items,
                                    queuePaused: current.project["queue_paused"].flag,
                                    queue: queue && !preparing, preparing: preparing && !reviewAccess)
        current.submit(request, form: value.form, saveForAccessReview: reviewAccess) { result in
            if preparing || (queue && result["state"] == "profile_pending") {
                model.prepareCreatedTask(result, selection: value.workflow.selection,
                                         startingBranch: request.command.fields["starting_branch"],
                                         fullAccess: reviewFullAccess, choices: reviewed)
            } else if value.edit == .create, let changedChoices {
                model.prepareCreatedTask(result, selection: value.workflow.selection,
                                         startingBranch: request.command.fields["starting_branch"], fullAccess: false,
                                         choices: changedChoices, savesOnly: true)
            }
            finish(result)
        }
    }
}

struct TicketWriterFields: View {
    @Binding var value: TicketWorkflow
    let execution: J
    var body: some View {
        let configuration = value.configurationRow(execution)
        let missing = value.missingChecks(execution)
        VStack(alignment: .leading, spacing: 8) {
            Text(verbatim: value.summary(execution)).fixedSize(horizontal: false, vertical: true)
            if !configuration["checks"].items.isEmpty {
                StudioDisclosure("Project tests · \(value.checks.count) selected") {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(configuration["checks"].items.filter { !$0.id.isEmpty }, id: \.id) { check in
                            Toggle(isOn: Binding(get: { value.checks.contains(check.id) }, set: { selected in
                                value.checks.removeAll { $0 == check.id }
                                if selected { value.checks.append(check.id) }
                            })) { Text(verbatim: check.checkLabel) }
                        }
                    }.padding(.vertical, 6)
                }
            }
            if !missing.isEmpty {
                Button("Remove unavailable tests") { value.checks.removeAll { missing.contains($0) } }
            }
        }
    }
}

func ticketEfforts(provider: String, model: String, role: String) -> [String] {
    if provider == "codex" && model == "gpt-6.3-astra" {
        return role == "single_agent" ? ["medium", "high"] : ["medium", "high", "ultra"]
    }
    if provider == "claude" && model == "claude-opus-5-6" { return ["medium", "high"] }
    return providerEfforts(provider)
}

@MainActor
struct TicketRoleFields: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let role: String
    @Binding var value: TicketRole
    @State private var catalog: J = .null
    @State private var catalogProvider = ""
    @State private var previousSelections: [String: TicketRole] = [:]
    @State private var error = ""

    var body: some View {
        let label = ticketLabel(role)
        let efforts = ticketEfforts(provider: value.provider, model: value.model, role: role)
        let defaults = model.project["settings"]["roles"].fields.values
        let known = Array(defaults) + model.task["role_settings"].items.map { $0["config"] }
        let models = known.filter { $0["provider"].text == value.provider }.map { $0["model"].text }
        let suggestions = Set(models + catalog["models"].items.map { $0["slug"].text }).filter { !$0.isEmpty }.sorted()
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Picker("AI tool", selection: Binding(get: { value.provider }, set: { provider in
                    guard provider != value.provider else { return }
                    if !value.provider.isEmpty { previousSelections[value.provider] = value }
                    var next = TicketRole(.null)
                    next.provider = provider
                    next.model = recommendedAgentModel(provider) ?? ""
                    next.effort = next.model.isEmpty ? "" : "high"
                    value = previousSelections[provider] ?? next
                })) {
                    Text("Choose").tag("")
                    ForEach(providerIDs, id: \.self) { Text(providerName($0)).tag($0) }
                }.accessibilityLabel(label + " provider")
                Picker("Effort", selection: $value.effort) {
                    if !efforts.contains(value.effort) { Text(value.effort.isEmpty ? "Choose" : value.effort).tag(value.effort) }
                    ForEach(efforts, id: \.self) { Text($0).tag($0) }
                }.accessibilityLabel(label + " effort")
            }
            if value.provider == "codex" && value.model == "gpt-6.3-astra" && value.effort == "ultra" && role != "single_agent" {
                Text("Ultra needs its own check with Codex CLI 0.180.0 in a separate workspace.")
                    .font(.callout).foregroundColor(.secondary)
            }
            Text("Model name").font(.callout.bold())
            TextField("Exact model name", text: $value.model).accessibilityLabel(label + " model name")
            if value.provider == "agy" {
                AgyModelMenu(model: model, selection: $value.model, effort: $value.effort)
            } else if value.provider == "claude" {
                ClaudeTaskModels(model: model, role: role, choice: $value)
                    .id(model.generation)
            }
            HStack {
                if value.provider == "codex" || value.provider.isEmpty {
                    Button(catalogProvider.isEmpty ? "Find model suggestions" : "Loading…") {
                        catalogProvider = value.provider
                    }.disabled(value.provider.isEmpty || !catalogProvider.isEmpty)
                }
                if !suggestions.isEmpty {
                    Menu("Suggestions") {
                        ForEach(suggestions, id: \.self) { model in
                            Button(model) { value.model = model }
                        }
                    }.fixedSize().accessibilityLabel(label + " model suggestions")
                }
            }
            if !error.isEmpty { Text(verbatim: error).foregroundColor(studio.colors.warning) }
        }
        .onChange(of: value.provider) { _ in
            catalogProvider = ""
            catalog = .null
            error = ""
        }
        .task(id: catalogProvider) {
            let provider = catalogProvider
            guard !provider.isEmpty else { return }
            error = ""
            defer { if !Task.isCancelled { catalogProvider = "" } }
            do {
                guard !model.readOnly, provider == value.provider else { throw DesktopError.stale }
                let response = try await model.read(desktopPath("/api/model-catalog", ["provider": provider]))
                guard !Task.isCancelled, provider == value.provider else { return }
                guard response["provider"].text == provider, response["advisory_only"].flag,
                      response["state"] == "available", case .array = response["models"] else {
                    error = "Local suggestions are unavailable. Enter the exact model."
                    return
                }
                catalog = response
                if response["stale"].flag { error = "Local suggestions may be out of date." }
            } catch {
                if !Task.isCancelled && provider == value.provider {
                    self.error = "Could not load suggestions. Try again or enter the exact model."
                }
            }
        }
    }
}

@MainActor
private struct TicketDetail: View {
    @Environment(\.studio) private var studio
    let scope: TicketScope
    let edit: (TicketEdit) -> Void
    @State private var tab = "Details"
    @State private var orderFirst = false

    private var task: J { scope.task }
    private var model: DesktopModel { scope.model }

    private var status: String {
        if let end = model.state.taskEnd(for: task), end.hasIntent { return end.phase.label }
        if task["archived"].flag { return "Archived" }
        if task["lifecycle"] == "backlog" { return "Draft" }
        if task["lifecycle"] == "ready" { return "Queued" }
        return model.workspaceIndex.tickets.first { $0.id == task.id }?.status ?? ticketLabel(task["lifecycle"].text)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Text(verbatim: task["title"].text).font(studio.title).textSelection(.enabled)
                .lineLimit(3).help(Text(verbatim: task["title"].text))
            let origin = model.state.planOrigin(task: task.id)
            if !origin.isNull {
                ChatPlanButton(model: model, thread: origin["source"]["thread"], link: origin)
            }
            HStack {
                StudioBadge(status + (task.single ? " · Single agent" : " · TRIP team"))
                Spacer()
                Button("Open task") {
                    model.openOverview(.inbox, revision: scope.revision.text, project: task["project_id"].text, task: task.id)
                }
                if task.isolatedTask && task.editable && !model.state.endBlocksWork(task) {
                    Button("Edit task") { edit(.fields) }.disabled(!task.completeFields)
                }
                Button("Decisions") { scope.open(.decisions) }.help("Review approvals, controls and recovery")
                Menu("More") {
                    Button("Sessions and permissions") { scope.open(.sessions) }
                    Button("History and activity") { scope.open(.history) }
                    Button("Task notes and recipes") { scope.open(.automation) }
                }.fixedSize()
            }
            TargetReviewEntry(model: model, task: task)
            Picker("Task sections", selection: $tab) {
                ForEach(["Details", "Workflow", "Dependencies", "Reports"], id: \.self) {
                    Text($0).tag($0)
                }
            }.pickerStyle(.segmented).labelsHidden()
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    switch tab {
                    case "Workflow":
                        workflow.disabled(model.state.endBlocksWork(task))
                    case "Dependencies":
                        dependencies
                    case "Reports":
                        TicketReports(scope: scope).id(scope.revision.text)
                    default:
                        overview
                    }
                }.studioCard().padding(3)
            }.id(tab)
        }
        .padding(.leading, studio.gap)
        .onAppear {
            if let restored = model.ticketFilters.settingsTab { tab = restored }
            else { followTarget(scope.target) }
            if let focus = model.taskSettingsDestination {
                model.taskSettingsDestination = nil
                guard focus.id == task.id, focus.version == task["version"], scope.current else { return }
                switch focus.destination {
                case .order:
                    tab = "Details"
                    orderFirst = true
                case .workflow: tab = "Workflow"
                case .dependencies: tab = "Dependencies"
                case .editFields: edit(.fields)
                case .editWorkflow: edit(.workflow)
                }
            }
        }
        .onChange(of: tab) { selection in
            if model.page == .tickets && model.taskID == task.id {
                model.ticketFilters.settingsTab = selection
            }
        }
        .onChange(of: scope.target) { followTarget($0) }
    }

    private func followTarget(_ target: J) {
        if target["kind"] == "role_settings" && target["task_id"].text == task.id { tab = "Workflow" }
        if target["kind"] == "task" && target["task_id"].text == task.id { tab = "Details" }
    }

    @ViewBuilder private var overview: some View {
        let run = task["workflow"]["run"]
        if orderFirst && task["lifecycle"] != "ending" {
            Text("Queue order").font(.headline).accessibilityAddTraits(.isHeader)
            order
            Divider()
        }
        EndTaskControls(model: model, task: task, project: scope.project)
        let items = model.state["attention"].items.filter {
            $0["target"]["task_id"].text == task.id && $0["target"]["project_id"].text == scope.project.id &&
                ["attempt", "recovery_record", "session", "permission_request", "role_settings"].contains($0["target"]["kind"].text)
        }
        ForEach(items, id: \.id) { item in
            let target = item["target"]
            HStack {
                Text(verbatim: item["title"].text).frame(maxWidth: .infinity, alignment: .leading)
                Button(item["action"]["label"].text) {
                    model.openAttention(target, id: item.id)
                    if model.target == target && target["kind"] == "role_settings" { tab = "Workflow" }
                }.desktopAction(item.id == items.first?.id && !task.editable ? .primary : .navigation)
            }
        }
        if task.isolatedTask && items.isEmpty && !model.state.endBlocksWork(task) && task["attention"] == "paused" && !task["active_attempt"].id.isEmpty {
            Text("This run is paused. Choose Continue in Decisions to run just this task.")
            Button("Review run") { scope.open(.decisions) }.desktopAction(.primary)
        } else if items.isEmpty && !model.state.endBlocksWork(task) && !task.editable && !task.finished && task["attention"] != "none" {
            Button("Review next steps in Decisions") { scope.open(.decisions) }.desktopAction(.navigation)
        }
        WorkspacePlanSummary(model: model, task: task)
        if !task.finished && !model.state.endBlocksWork(task) {
            TicketCheckout(scope: scope, tab: $tab, edit: edit)
        }
        StudioDisclosure("Task details") {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: task.id).font(.caption.monospaced())
                Text(verbatim: task["title"].text)
                if !run["stage_reason"].text.isEmpty { Text(verbatim: run["stage_reason"].text) }
                if !task["progress"]["waiting_reason"].text.isEmpty { Text(verbatim: task["progress"]["waiting_reason"].text) }
            }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }
        Divider()
        taskContent
        Divider()
        if task["lifecycle"] != "ending" {
            if !orderFirst { order }
            lifecycle
        }
    }

    @ViewBuilder private var taskContent: some View {
        Text("Description").font(.headline)
        Text(verbatim: task["description"].text.isEmpty ? "No description." : task["description"].text).textSelection(.enabled)
        Text("Expected results").font(.headline)
        let criteria = task["acceptance_criteria"].items
        if criteria.isEmpty {
            Text(verbatim: task.single ? task.finishLine : "No expected results recorded.").foregroundColor(studio.muted)
        }
        ForEach(criteria.indices, id: \.self) { index in
            Text(verbatim: "\(index + 1). " + criteria[index].text).textSelection(.enabled)
        }
        if !task["recipe_provenance"].isNull {
            let recipe = task["recipe_provenance"]
            Text(verbatim: "Recipe · \(recipe["recipe_name"].text) · revision \(recipe["recipe_revision"].number ?? 0)")
        }
        Button("Review task notes in Automation") { scope.open(.automation) }.desktopAction(.navigation)
        Text("Dependencies · \(task["dependencies"].items.count)").foregroundColor(.secondary)
    }

    @ViewBuilder private var order: some View {
        let order = task["manual_order"].number ?? 0
        HStack {
            Text("Priority · " + priorityLabel(task["priority"].number ?? 0))
            Text(verbatim: "Order · \(order)").foregroundColor(.secondary)
            DesktopHelp("Queue order", "Higher priority comes first. Within a priority, smaller numbers go first. The oldest task goes first in a tie.")
        }
        if task.canEditQueueOrder {
            HStack {
                Button("Move earlier…") { move(-1) }.disabled(order == Int64.min)
                Button("Move later…") { move(1) }.disabled(order == Int64.max)
            }
        }
    }

    private func move(_ amount: Int64) {
        guard let current = task["manual_order"].number, task.canEditQueueOrder else { return }
        let (order, overflow) = current.addingReportingOverflow(amount)
        guard !overflow else { return }
        var command = task.taskCommand("update_task", task.taskFields)
        command["manual_order"] = .int(order)
        scope.submit(TicketRequest(command, amount < 0 ? "Move earlier" : "Move later",
                                   "Change manual order from \(current) to \(order) within this priority. Keep current task settings and access."))
    }

    @ViewBuilder private var lifecycle: some View {
        if task["archived"].flag {
            Button("Restore to board…") {
                scope.submit(TicketRequest(task.taskCommand("restore"), "Restore to board", "Show this task on the board again. This does not start a run."))
            }
        } else {
            HStack {
                Button("Archive task…") {
                    scope.submit(TicketRequest(task.taskCommand("archive"), "Archive task", "Hide this task until restored from Archive."))
                }.disabled(!task["can_archive"].flag)
                if task["lifecycle"] == "backlog" {
                    Button("Delete draft…", role: .destructive) {
                        scope.submit(TicketRequest(task.taskCommand("delete_draft_task"), "Delete draft permanently",
                            "Permanently delete this project draft, role choices and dependencies. You cannot restore it. Local edits will no longer resume."))
                    }.desktopAction(.destructive).disabled(!task["draft_deletion"]["allowed"].flag)
                }
            }
            if !task["can_archive"].flag {
                Text("You can archive completed tasks and drafts that never started.").font(.callout)
            } else {
                Text("Archiving hides the task. Restore it from Archive.").font(.callout)
            }
            if task["lifecycle"] == "backlog" && !task["draft_deletion"]["allowed"].flag {
                if model.state["tasks"].items.contains(where: { row in
                    row["project_id"] == task["project_id"] && row["dependencies"].items.contains { $0["task_id"].text == task.id }
                }) {
                    Text("Other tasks depend on this draft. Remove those links before deleting it.")
                    Button("Review dependencies") { tab = "Dependencies" }.desktopAction(.navigation)
                } else {
                    Text("You can’t delete this draft. Keep its history or archive it when available.")
                }
                if !task["draft_deletion"]["reason"].text.isEmpty {
                    StudioDisclosure("Deletion details") {
                        Text(verbatim: task["draft_deletion"]["reason"].text).textSelection(.enabled)
                    }
                }
            }
        }
    }

    @ViewBuilder private var workflow: some View {
        let workflow = task["workflow"]
        let focused = scope.target["kind"] == "role_settings"
        let role = scope.target["role"].text
        if focused && (task.single || !ticketRoles.contains(role) || task.setting(role)["revision"] != scope.target["settings_revision"]) {
            Text("The team changed. Review the latest settings.")
            Button("Show current workflow") { scope.open(.tickets) }
        } else {
            HStack {
                Text(task.mainCheckout ? "Original folder · Legacy" : "Separate workspace").font(.headline)
                Spacer()
                if task.canEditWorkflow {
                    Button(task.mainCheckout ? "Review workspace" : "Change workflow") { edit(.workflow) }.disabled(scope.execution.isNull)
                }
            }
            WorkspacePlanSummary(model: model, task: task)
            if !workflow["admission_reason"].text.isEmpty {
                StudioDisclosure("Workflow details") {
                    Text(verbatim: workflow["admission_reason"].text).textSelection(.enabled)
                }
            }
            if task.single {
                TicketWriter(scope: scope)
            } else {
                TicketTeam(scope: scope)
            }
        }
    }

    @ViewBuilder private var dependencies: some View {
        let all = model.state["tasks"].items.filter { $0["project_id"] == task["project_id"] }
        let rows = task["dependencies"].items
        Text("Depends on").font(.headline)
        if rows.isEmpty { Text("No dependencies.").foregroundColor(.secondary) }
        ForEach(rows.indices, id: \.self) { index in
            let row = rows[index]
            let id = row["task_id"].text
            let other = all.first { $0.id == id }
            let name = other?.ticketName ?? id
            if let other { taskLink(other) } else { Text(verbatim: name) }
            if let outcome = row.acceptanceLabel {
                StudioBadge(outcome, .pending)
                Text("Check the dependency’s review history. Integration is verified separately.")
            }
            let end = other.flatMap { model.state.taskEnd(for: $0) }
            if let other, let end, end.hasIntent {
                EndedDependency(model: model, task: task, source: other, end: end)
            } else if row["verified_at"].isNull {
                if let other, let reason = model.state.dependencyWait(for: task, source: other) {
                    Text(verbatim: reason)
                } else {
                    Text("Check the source task’s review history. This dependency has not been verified.")
                }
            } else {
                Text(verbatim: "Verified · \(row["integration_ref"].text) · \(row["verified_at"].localTime)").textSelection(.enabled)
            }
            if let other, task.isolatedTask, task.editable, !id.isEmpty, !model.state.endBlocksWork(other), !model.state.endBlocksWork(task),
               other["lifecycle"] != "cancelled" || end != nil {
                HStack {
                    Button("Remove dependency…") {
                        let command = task.taskCommand("remove_dependency", ["depends_on_task_id": .string(id)])
                        scope.submit(TicketRequest(command, "Remove dependency", "Allow this task to proceed without waiting for \(name)."))
                    }
                }
            }
            Divider()
        }
        if task.mainCheckout && task.editable { Text("Choose a separate workspace in Workflow before changing dependencies.") }
        else if task.editable && !model.state.endBlocksWork(task) { Button("Add dependency") { edit(.addDependency) } }
        else { Text("Only tasks that are on the board and haven’t started can change dependencies.").foregroundColor(.secondary) }
        let dependent = all.filter { row in row["dependencies"].items.contains { $0["task_id"].text == task.id } }
        if !dependent.isEmpty {
            Text("Tasks waiting for this one").font(.headline)
            ForEach(dependent, id: \.id) { row in taskLink(row) }
        }
    }

    private func taskLink(_ row: J) -> some View {
        Button(row.ticketName) {
            guard scope.current, model.state["tasks"].items.contains(row) else { model.showError(DesktopError.stale.localizedDescription); return }
            model.openOverview(.inbox, revision: scope.revision.text, project: scope.project.id, task: row.id)
        }.buttonStyle(.link)
    }
}

enum TaskSettingsDestination { case order, workflow, dependencies, editFields, editWorkflow }

@MainActor
struct TaskQueueControls: View {
    @ObservedObject var model: DesktopModel

    private func open(_ destination: TaskSettingsDestination, in scope: TicketScope) {
        guard scope.current, !scope.task.isNull else { return }
        model.navigate(.tickets)
        if model.page == .tickets && model.task == scope.task {
            model.taskSettingsDestination = (scope.task.id, scope.task["version"], destination)
        }
    }

    var body: some View {
        let scope = TicketScope(model)
        let tab = Binding<String>(get: { "Details" }, set: {
            open($0 == "Dependencies" ? .dependencies : .workflow, in: scope)
        })
        TicketCheckout(scope: scope, tab: tab, edit: {
            open($0 == .fields ? .editFields : .editWorkflow, in: scope)
        }).id(model.taskID)
    }
}

@MainActor
private struct TicketCheckout: View {
    @Environment(\.studio) private var studio
    let scope: TicketScope
    @Binding var tab: String
    let edit: (TicketEdit) -> Void
    @State private var editedChoices: TaskChoices?

    private var task: J { scope.task }

    private var canPrepare: Bool {
        scope.queueState.canPrepare && scope.model.pending == nil &&
            scope.model.state.workspaceRunIssue(for: task) == nil &&
            scope.model.taskQueueEditIssue == nil &&
            task.savedTaskIssue(in: scope.model.state, project: scope.project) == nil &&
            scope.model.state.startRequest(for: task.id).isNull && !task["task_access"]["state"].oneOf("active", "blocked")
    }

    private let prepareLabel = "Prepare only"

    private var startReview: String {
        let selection = TicketWorkflow(task: task, execution: scope.execution)
        var lines = [selection.summary(scope.execution)]
        if task.single {
            let criteria = task["acceptance_criteria"].items.map(\.text)
            lines.append("Finish line · " + (criteria.isEmpty ? task.finishLine : criteria.joined(separator: "\n")))
        } else {
            let name = task["role_overrides"]["_preset"]["name"]
            if name.present { lines.append(name.text) }
            let team = PreparationScope.team(task, in: scope.project)
            for role in ticketRoles {
                lines.append(ticketLabel(role) + " · " + (team[role]?.summary ?? "Not configured"))
            }
            lines.append(tripReviewTerms)
        }
        lines.append("Project · " + scope.project["repository_path"].text)
        lines.append(scope.workspacePlan.workspaceRunSummary)
        lines.append(scope.workspacePlan.reservationNotice)
        if let choices = TaskChoices(task["task_access"]["choices"]), task["task_access"].waitsForStart {
            lines.append("Access · " + choices.summary(single: task.single) + ". Start doesn’t change these permissions.")
        } else {
            lines.append("Access · Usual prompts. Start does not grant Full access.")
        }
        lines.append("Start requests only this task. It can use credits once the app, project and provider have room and checks pass.")
        let local = task.single
            ? scope.execution.localWriter(profile: selection.profile, configuration: selection.configuration) != nil
            : scope.project.hasLocalTeamChecks
        if local {
            lines.append("Local checks are on file. Work can pause if the agent’s first delivery can’t be confirmed.")
        }
        lines.append(scope.project["queue_paused"].flag
            ? "The queue stays Manual. Other tasks keep their existing approvals."
            : "The queue stays Automatic. Other eligible tasks can still start.")
        return lines.joined(separator: "\n")
    }

    @ViewBuilder private func startControls(_ active: J) -> some View {
        let model = scope.model
        let action = active.isNull ? TaskStartAction.start : .withdraw
        let block = model.taskStartBlock(action)
        if action == .withdraw {
            let effect = "Withdraw Start returns this task to Drafts. It won’t start until you choose Start or queue it again. The project’s queue mode stays the same."
            Label("Start requested", systemImage: "clock").font(.headline)
            Text(verbatim: active["reason"].text).textSelection(.enabled)
            Text(verbatim: effect)
            Button("Withdraw Start") { scope.changeStart(.withdraw, reviewedStart: active, detail: effect) }
                .desktopAction(.secondary).disabled(block != nil || model.busy || model.confirmation != nil)
        } else {
            let review = startReview
            Text(verbatim: review).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            HStack {
                Button("Start") { scope.changeStart(.start, reviewedStart: active, detail: review) }
                    .desktopAction(.primary).disabled(block != nil || model.busy || model.confirmation != nil)
                Button("Run with…") { edit(.workflow) }.desktopAction(.navigation)
                    .disabled(!scope.current || model.pending != nil || model.preparation != nil)
            }
        }
        if let block {
            Text(verbatim: block).foregroundColor(.secondary)
            if model.teamAccess(scope.project).folderChanged {
                remedy(.project)
            } else if model.workspaceIndex.restoreHeld {
                Button("Review recovery") { scope.open(.diagnostics) }
            }
        }
    }

    @ViewBuilder private var permissionChoices: some View {
        let saved = task.savedChoices ?? .usual
        let choices = (editedChoices ?? saved).applicable(single: task.single)
        let consent = task["task_access"]["consent"]
        let refused = consent["state"] == "unavailable" && choices == saved
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text("Task permissions").font(.headline)
            TaskPermissionPicker(choices: Binding(get: { choices }, set: { editedChoices = $0 }), single: task.single)
            if refused { Text(verbatim: consent["reason"].text) }
            Text("Saving authorizes nothing. Queue task and Start use the usual prompts until you review and authorize these permissions.")
                .font(studio.secondary).foregroundColor(studio.muted)
            HStack {
                Button("Save permissions") { scope.saveChoices(choices) }
                    .desktopAction(.secondary).disabled(choices == saved)
                Button("Review and authorize…") { scope.prepareTask(choices: choices) }
                    .desktopAction(.secondary).disabled(!choices.needsReview || refused)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .onChange(of: task["version"]) { _ in editedChoices = nil }
        .onChange(of: task.id) { _ in editedChoices = nil }
    }

    @ViewBuilder private var preparationChoices: some View {
        let access = task["task_access"]
        let available = access["state"].oneOf("available", "needs_preparation")
        let providers = task.single
            ? [TicketWorkflow(task: task, execution: scope.execution).writer(scope.execution)?.provider ?? ""]
            : PreparationScope.team(task, in: scope.project).values.map(\.provider)
        let issue = taskAccessIssue(providers: providers)
        Text(scope.project["queue_paused"].flag
             ? "Queue task leaves this task waiting in Manual mode. Paid tests need separate approval."
             : "Queue task allows Automatic starts. Work can use credits. Paid tests need separate approval.")
        HStack {
            Button("Queue task…") { scope.prepareTask() }
                .desktopAction(.secondary)
            if available && issue == nil {
                Button("Review full access…") { scope.prepareTask(fullAccess: true) }
            }
        }
        .disabled(!scope.current || scope.model.pending != nil || scope.model.preparation != nil ||
                  scope.model.busy || scope.model.readOnly || !scope.model.storageAvailable || !scope.model.formsAvailable)
        if let issue {
            Text(verbatim: issue)
        } else if !available {
            Text(verbatim: access["reason"].present ? access["reason"].text : "Full access is unavailable. You can still approve each step.")
        } else {
            Text("Full access runs this task through checks and repairs. You review the result. " +
                 taskAccessNotice(usesClaude: providers.contains("claude")))
                .font(.caption).foregroundColor(.secondary)
        }
        if issue == nil && !task.mainCheckout && (available || !access["consent"].isNull) {
            permissionChoices
                .disabled(!scope.current || scope.model.pending != nil || scope.model.preparation != nil ||
                          scope.model.busy || scope.model.readOnly || !scope.model.storageAvailable || !scope.model.formsAvailable)
        }
    }

    @ViewBuilder private func remedy(_ action: TicketQueueState.Remedy) -> some View {
        switch action {
        case .project:
            Button("Review folder") {
                scope.model.openOverview(.projects, revision: scope.revision.text, project: scope.project.id, task: task.id)
            }
        case .workflow:
            if task.editable && !scope.execution.isNull {
                Button("Review task settings") { edit(.workflow) }
            } else {
                Button("Review workflow") { tab = "Workflow" }
            }
        case .content:
            Button("Edit task") { edit(.fields) }.disabled(!task.completeFields || !task.editable)
        case .dependencies:
            Button("Review dependencies") { tab = "Dependencies" }
        case .knowledge:
            Button("Open Automation") { scope.open(.automation) }
        case .decisions:
            Button("Review in Decisions") { scope.open(.decisions) }
        case .refresh:
            Button("Refresh") { scope.model.refresh() }
        }
    }

    @ViewBuilder private var queueActions: some View {
        let state = scope.queueState
        let progress = state.progress
        let reason = state.decision["primary_blocker"]["message"].text
        let active = scope.model.state.startRequest(for: task.id)
        let issue = task.startIssue(in: scope.model.state, project: scope.project)
        let scheduler = TicketQueueState(task: task, project: scope.project, decisions: scope.model.state["decisions"].items)
        if let check = scope.agentCheck {
            Text(verbatim: writerTestStatus(check, project: scope.project, state: scope.model.state))
            Button("View agent check") {
                guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                scope.model.openOverview(.decisions, revision: scope.revision.text, project: scope.project.id, task: check.id)
            }.desktopAction(.navigation)
        }
        if !active.isNull {
            startControls(active)
            if let action = scheduler.progress.remedy, action != .refresh { remedy(action) }
        } else if let run = scope.model.preparation, run.taskID == task.id && task["lifecycle"] == "backlog" {
            Text("This task stays saved while Argus Prime checks access.")
        } else if !task.editable {
            Text("This task is no longer available to start. Review its history.")
        } else if task["attention"] == "run_next_requested" {
            Text("Preparing the workspace. Choose Continue in Decisions after preparation to start the agent.")
        } else if task["task_access"].waitsForStart, issue == nil {
            Text(scope.project["queue_paused"].flag
                 ? "This task is authorized. In Manual mode, it waits for your Start."
                 : "This task is authorized. The project queue can start it automatically.")
            startControls(active)
        } else if task["task_access"]["state"].oneOf("active", "blocked") {
            let access = task["task_access"]
            Text(verbatim: access["state"] == "blocked" ? access.accessTitle + " is blocked. Review it on the task."
                : access.startsInManual ? access.accessTitle + " lets this task start automatically. Your project setting stays the same."
                : access.accessTitle + " is authorized. " + (issue ?? "This task follows the project queue."))
            if scope.page == .tickets { Button("Open task") { scope.open(.inbox) } }
        } else if let problem = task.savedTaskIssue(in: scope.model.state, project: scope.project) {
            Text(verbatim: problem)
            if let action = progress.remedy { remedy(action) }
            else if task.completeFields { remedy(.content) }
            Button("Project settings") { scope.model.openProjectSetup() }
        } else if let issue = scope.model.taskQueueEditIssue {
            Text(verbatim: issue)
            Button("Drafts on this Mac") { scope.model.openLocalDrafts(scope.project, revision: scope.revision.text) }
        } else if let issue = scope.model.state.workspaceRunIssue(for: task) {
            Text(verbatim: issue)
            if scope.model.state.canReviewWorkspace(task) {
                let origin = scope.model.binding
                Button("Review workspace setup…") { scope.model.openWorkspaceSetup(task, origin: origin) }
            } else {
                Button("Refresh task") { scope.model.refresh() }
            }
        } else if issue == nil {
            startControls(active)
            if state.needsPreparation {
                preparationChoices
            } else if let action = scheduler.progress.remedy, action != .refresh {
                Text(verbatim: scheduler.progress.message)
                remedy(action)
            }
        } else if state.needsPreparation {
            if let issue {
                Text(verbatim: issue)
                Button("Project settings") { scope.model.openProjectSetup() }.desktopAction(.navigation)
                Button("Run with…") { edit(.workflow) }.disabled(scope.execution.isNull)
            }
            preparationChoices
        } else if task["lifecycle"] == "backlog" {
            Text(verbatim: progress.message)
            if let action = progress.remedy { remedy(action).desktopAction(.primary) }
        } else if let issue {
            Text(verbatim: issue)
            remedy(progress.remedy ?? .workflow)
            Button("Project settings") { scope.model.openProjectSetup() }
        }
        if canPrepare {
            Button(prepareLabel + "…") { prepare() }.desktopAction(.secondary)
            Text("Prepare a workspace, then choose Continue in Decisions. Other queued tasks keep their approvals.")
        }
        if active.isNull && !reason.isEmpty && state.decision["reason_code"] != "scheduler.queue_paused" {
            StudioDisclosure("Why this task is waiting") { Text(verbatim: reason).textSelection(.enabled) }
        }
    }

    private func prepare() {
        guard scope.current, canPrepare, scope.workspacePlan == scope.model.state.workspacePlan(for: task) else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let command = task.taskCommand("control", ["action": "run_next"])
        let detail = task.taskConcurrency + "\n" + scope.model.state.workspacePlan(for: task).workspaceRunSummary +
            "\nCreate a separate workspace and run any approved setup, then pause. The queue stays in Manual. Choose Continue in Decisions to run the agent and use provider quota."
        scope.submit(TicketRequest(command, prepareLabel, detail))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if task.isolatedTask {
                Text("Separate workspace").font(.headline)
                if task["lifecycle"].oneOf("backlog", "ready") { queueActions }
            } else if task.mainCheckout {
                Text("Original folder · Legacy").font(.headline)
                let workflow = task["workflow"]
                let checkout = task.recordedCheckout(in: scope.project)
                if !checkout.isNull {
                    Text(verbatim: checkout["checkout_root"].text).textSelection(.enabled)
                    if workflow["checkout_authorized"].flag { Text("Folder access was approved for this task.") }
                }
                if task.canEditWorkflow && !scope.execution.isNull {
                    Text("Choose a separate workspace before queueing. If the change is refused, copy this request into a new draft.")
                    Button("Review workspace") { edit(.workflow) }
                } else {
                    Text(retiredCheckoutNotice)
                }
                if workflow["checkout_authorization_reason"].present {
                    StudioDisclosure("Access details") {
                        Text(verbatim: workflow["checkout_authorization_reason"].text).textSelection(.enabled)
                    }
                }
            } else {
                Text("Workspace unavailable. Refresh to check the task.")
            }
        }
    }
}

private extension J {
    func admission(profile: String, configuration: String) -> J {
        self["admissions"].items.filter {
            $0["profile_revision_id"].text == profile && $0["execution_config_revision_id"].text == configuration
        }.max {
            if $0["updated_at"] == $1["updated_at"] { return $0["state"] != "activated" && $1["state"] == "activated" }
            return $0["updated_at"].text < $1["updated_at"].text
        } ?? .null
    }
}

@MainActor
private struct TicketWriter: View {
    let scope: TicketScope

    var body: some View {
        let workflow = scope.task["workflow"]
        let run = workflow["run"]
        let profile = (run["profile_revision_id"].isNull ? workflow : run)["profile_revision_id"].text
        let config = (run["execution_config_revision_id"].isNull ? workflow : run)["execution_config_revision_id"].text
        let writer = scope.execution.writers.first { $0["current_revision"].id == profile }
        let configuration = scope.execution["configurations"].items.first { $0.id == config }
        let checks = (run.fields["selected_check_ids"] ?? workflow["check_ids"]).items
        VStack(alignment: .leading, spacing: 8) {
            if scope.task.retired {
                Text("That preset is retired. Earlier runs can’t resume.")
            }
            if let writer {
                Text(verbatim: writer["display_name"].text + " · " + TicketRole(writer["current_revision"]).summary).font(.headline)
            } else if workflow["selected_profile_revision"].id == profile {
                Text(verbatim: "Earlier writer revision · " + TicketRole(workflow["selected_profile_revision"]).summary)
            } else { Text("The selected profile is unavailable.") }
            if let configuration {
                Text("Project settings · revision \(configuration["revision"].number ?? 0)")
            }
            Text("Required checks · \(checks.count)")
            ForEach(checks.indices, id: \.self) { index in
                let check = configuration?["checks"].items.first { $0.id == checks[index].text }
                Text(verbatim: check?.checkLabel ?? "Unavailable check · " + checks[index].text)
            }
        }
    }
}

@MainActor
private struct TicketTeam: View {
    let scope: TicketScope

    var body: some View {
        let team = PreparationScope.team(scope.task, in: scope.project)
        let preset = scope.task["role_overrides"]["_preset"]
        VStack(alignment: .leading, spacing: 8) {
            if !preset["name"].text.isEmpty {
                Text(verbatim: preset["name"].text + " · v" + String(preset["revision"].number ?? 0)).font(.headline)
            }
            ForEach(ticketRoles, id: \.self) { role in
                HStack(alignment: .firstTextBaseline) {
                    Text(ticketLabel(role)).fontWeight(.medium)
                    Text(verbatim: team[role]?.summary ?? "No agent selected").foregroundColor(.secondary)
                }
            }
        }
    }
}

@MainActor
private struct TicketReports: View {
    let scope: TicketScope
    @State private var value: J = .null
    @State private var error = ""
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !error.isEmpty {
                StudioBadge("Couldn’t load task details", .error)
                StudioDisclosure("Technical details") { Text(verbatim: error).textSelection(.enabled) }
                Button("Try again") { reload += 1 }
            } else if value.isNull {
                ProgressView("Loading task details…")
            } else {
                reports
                Button("Reload details") { reload += 1 }
            }
        }
        .task(id: reload) {
            value = .null
            error = ""
            do {
                let response = try await read()
                guard !Task.isCancelled else { return }
                guard scope.current else { throw DesktopError.stale }
                value = response
            } catch {
                guard !Task.isCancelled else { return }
                self.error = (error as? DesktopError ?? .stale).localizedDescription
            }
        }
    }

    private func read() async throws -> J {
        guard scope.current, !scope.task.isNull else { throw DesktopError.stale }
        let task = scope.task
        let path = "/api/tasks/" + desktopSegment(task.id)
        let result = try await scope.model.read(path + "/content")
        let attempt = task["active_attempt"]
        guard result["task_id"].text == task.id, result["attempt_id"] == attempt["id"],
              result["content_revision"] == (attempt.isNull ? "" : attempt["content_revision"]) else { throw DesktopError.stale }
        guard result["records"].items.allSatisfy({ record in
            guard !record.id.isEmpty, case .string = record["summary"], !record["created_at"].text.isEmpty,
                  record["kind"] == "report" || record["kind"] == "rework_request" else { return false }
            if case .string = record["plan"] { return true }
            return record["plan"].isNull
        }) else { throw DesktopError.invalid }
        return result
    }

    @ViewBuilder private var reports: some View {
        let records = value["records"].items
        let input = value["current_input"]
        if !input.isNull {
            let report = input["report"]
            let outcome: J = input["kind"] == "question" ? "needs_input" : "blocked"
            if input["state"] == "available", input["attempt_id"] == value["attempt_id"], !input["attempt_id"].text.isEmpty,
               input["kind"] == "question" || input["kind"] == "blocked", !input["role_generation_id"].text.isEmpty,
               report["kind"] == "report", !report.id.isEmpty, report.id == input["result_id"].text,
               !input["role"].text.isEmpty, report["role"] == input["role"], report["outcome"] == outcome,
               report["superseded_by_native_turn"].isNull, case .string(let summary) = report["summary"] {
                Text("Current request for input · " + ticketLabel(input["role"].text)).font(.headline)
                Text(verbatim: summary).textSelection(.enabled)
            } else {
                Text("Can’t find the report behind this request. Open Decisions to review it.")
            }
        }
        if value["truncated"].flag { Text("The service returned only part of this attempt’s reports. Open History to review earlier activity.") }
        if records.isEmpty && input.isNull && !value["truncated"].flag { Text("No reports recorded for this attempt.") }
        ForEach(records.indices, id: \.self) { index in
            let row = records[index]
            let label = row["kind"] == "rework_request" ? "Rework request" : ticketLabel(row["role"].text)
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: label + " · " + row["created_at"].localTime).font(.headline)
                if !row["superseded_by_native_turn"].isNull { Text("Replaced by a later response").bold() }
                if !row["outcome"].text.isEmpty { Text(ticketLabel(row["outcome"].text)) }
                Text(verbatim: row["summary"].text)
                if !row["plan"].text.isEmpty {
                    StudioDisclosure("Reported plan") {
                        Text(verbatim: row["plan"].text).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }.textSelection(.enabled)
            Divider()
        }
        Button("Review decisions and approvals") { scope.open(.decisions) }
    }
}
