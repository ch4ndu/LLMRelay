import SwiftUI

private let ticketRoles = RunRole.tripOrder

private func ticketLabel(_ value: String) -> String {
    switch value {
    case "trip": return "TRIP"
    case "single_agent": return "Single agent"
    case "agy": return "Antigravity"
    case "backlog": return "Draft"
    case "ready": return "Queued"
    case "done": return "Completed"
    default: return desktopWords(value).capitalized
    }
}

private func priorityLabel(_ value: Int64) -> String {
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
    var mainCheckout: Bool { self["workflow"]["workspace_mode"] == "main_checkout" }
    var workspaceCurrent: Bool {
        let mode = self["workflow"].isNull ? J.string("isolated_worktree") : self["workflow"]["workspace_mode"]
        return (mode == "isolated_worktree" || mode == "main_checkout") && self["workspace_mode"] == mode
    }
    var finished: Bool { self["archived"].flag || self["lifecycle"] == "done" || self["lifecycle"] == "cancelled" }
    var editable: Bool {
        !finished && self["active_attempt"].isNull && (self["lifecycle"] == "backlog" || self["lifecycle"] == "ready")
    }
    var canEditRoles: Bool {
        !single && !finished && ["backlog", "ready", "in_progress", "validation", "awaiting_review"].contains(self["lifecycle"].text)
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

private struct TicketRole: Equatable {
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
            !model.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            !effort.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }
    var config: J { ["provider": .string(provider), "model": .string(model), "effort": .string(effort)] }
    var summary: String { complete ? "\(ticketLabel(provider)) · \(model) · \(effort)" : "Not configured" }
}

private struct TicketWorkflow: Equatable {
    var single: Bool
    var main: Bool
    var configuration: String
    var profile: String
    var checks: [String]

    init(task: J, execution: J) {
        let workflow = task["workflow"]
        single = task.isNull ? execution["default_family"] == "single_agent" : task.single
        main = task.mainCheckout
        configuration = task.single ? workflow["execution_config_revision_id"].text : execution["configurations"].items.first?.id ?? ""
        profile = task.retired ? "" : workflow["profile_revision_id"].text
        checks = task.retired ? [] : workflow["check_ids"].items.map(\.text)
    }

    func selection(creating: Bool) -> J {
        var value: J = ["family": single ? "single_agent" : "trip"]
        if !creating || !single || main {
            value["workspace_mode"] = main ? "main_checkout" : "isolated_worktree"
        }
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

    func issue(_ execution: J) -> String? {
        guard single else { return nil }
        guard !configuration.isEmpty, !configurationRow(execution).isNull else {
            return execution["configurations"].items.isEmpty
                ? "Add a configuration in Writer profiles to save to the project."
                : "Choose a configuration to save to the project."
        }
        guard let writer = execution.writers.first(where: { $0["current_revision"].id == profile }),
              TicketRole(writer["current_revision"]).complete else {
            return execution.writers.isEmpty
                ? "Add a writer in Writer profiles to save to the project."
                : "Choose a current writer profile to save to the project."
        }
        guard missingChecks(execution).isEmpty, Set(checks).count == checks.count, checks.count <= 32 else {
            return "Review the required checks. Choose up to 32 distinct checks from this configuration."
        }
        return nil
    }

    func summary(_ execution: J) -> String {
        var result = single ? "Single agent" : "TRIP"
        result += main ? " · Original folder" : " · Separate copy"
        if single {
            let writer = execution.writers.first { $0["current_revision"].id == profile }
            result += "\n\(TicketRole(writer?["current_revision"] ?? .null).summary)"
            result += "\nProfile \(profile)\nConfiguration \(configuration)"
            for check in configurationRow(execution)["checks"].items where checks.contains(check.id) {
                result += "\nRequired check · \(check.checkLabel)"
            }
        }
        return result
    }
}

private extension J {
    var checkLabel: String {
        if !self["original_text"].text.isEmpty { return self["original_text"].text }
        return self["check_key"].text.isEmpty ? id : self["check_key"].text
    }
}

private enum TicketRoute: Equatable {
    case command, workflow, probe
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

    func matches(_ result: J, task: J) -> Bool {
        let state = result["state"].text
        let entity = result["entity_id"].text
        let type = result["entity_kind"].text
        let version = result["version"]
        let detail = result["detail"]
        let next = version.number.map { $0 > 0 && $0 - 1 == command["expected_version"].number } ?? false
        switch command["kind"].text {
        case "create_task":
            guard type == "task", !entity.isEmpty else { return false }
            if route == .workflow {
                return state == "created" && version == 2 && detail["family"] == command["selection"]["family"]
            }
            return version == 1 && (command["ready"].flag
                ? ["ready", "profile_pending", "start_baseline_stale"].contains(state) : state == "backlog")
        case "set_queue_paused":
            return type == "project" && entity == command["project_id"].text && next &&
                state == (command["paused"].flag ? "paused" : "running")
        case "set_project_workflow_default":
            return type == "project_workflow_default" && entity == command["project_id"].text && next && state == command["family"].text
        case "prepare_profile_admission":
            return type == "profile_admission" && result.fields["version"] == .some(.null) && ["pending", "activated"].contains(state)
        case "activate_profile_admission", "probe_profile_admission":
            return type == "profile_admission" && result.fields["version"] == .some(.null) && entity == command["admission_id"].text &&
                (command["kind"] == "activate_profile_admission" ? state == "activated" : state == "probe_queued" && !detail["probe_task_id"].text.isEmpty)
        case "trip":
            return type == "runtime_admission" && (command["admission_id"].isNull || command["admission_id"].text == entity)
        case "runtime_probe_launch", "runtime_probe_resume":
            return result["admission_id"] == command["admission_id"] && result["launch"]["role"] == command["role"]
        default: break
        }
        guard type == "task", entity == command["task_id"].text else { return false }
        if command["kind"] == "verify_main_checkout" {
            return state == "main_verification_requested" && version == command["expected_version"] &&
                detail["task_id"].text == entity && detail["actor"] == (command.fields["role"] ?? "single_agent") &&
                detail["authorization"] == task["workflow"]["checkout_scope"]
        }
        guard next else { return false }
        switch command["kind"].text {
        case "update_task": return ["updated", "profile_pending", "admission_invalidated"].contains(state)
        case "set_task_workflow": return ["selected", "selection_changed_make_ready_again"].contains(state)
        case "archive": return state == "archived"
        case "restore": return state == "restored"
        case "delete_draft_task": return state == "draft_deleted"
        case "make_ready":
            return state == "ready" && detail["checkout_authorization"]["scope_hash"] == command["checkout_authorization"]["scope_hash"]
        case "control": return command["action"] == "run_next" && state == "run_next_requested"
        case "add_dependency": return state == "dependency_added"
        case "remove_dependency": return state == "dependency_removed"
        case "record_integration": return state == "integration_recorded"
        case "set_role_settings": return ["settings_pending_project_activation", "settings_pending_next_invocation"].contains(state)
        case "activate_task_profile":
            return ["task_profile_activated", "replacement_eligible_at_safe_boundary"].contains(state) &&
                detail["role"] == command["role"] && detail["settings_revision"] == command["settings_revision"]
        default: return false
        }
    }
}

struct TicketQueueState {
    let task: J
    let project: J
    let decision: J

    init(task: J, project: J, decisions: [J]) {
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
    var projectAction: String { needsTeam ? "Continue setup" : "Open project setup" }
    private var code: String {
        if needsTeam { return "task.project_ready" }
        if task.retired { return "retired" }
        if !task.workspaceCurrent { return "workspace" }
        return task["lifecycle"] == "backlog" ? decision["primary_blocker"]["code"].text : decision["reason_code"].text
    }

    var canQueue: Bool {
        task.editable && task["lifecycle"] == "backlog" && code.isEmpty &&
            decision["primary_blocker"].isNull && action["operation"] == "make_ready" && action["enabled"].flag &&
            controls.contains("make_ready") && binding["task_id"].text == task.id &&
            binding["project_id"].text == project.id && binding["expected_task_version"] == task["version"]
    }

    var canPrepare: Bool {
        task.editable && task["lifecycle"] == "ready" && task["attention"] != "run_next_requested" &&
            project["queue_paused"].flag && code == "scheduler.queue_paused" &&
            decision["observed_revision"]["project_version"] == project["version"] &&
            action["operation"] == "set_queue_paused" && action["enabled"].flag &&
            binding["project_id"].text == project.id && binding["expected_project_version"] == project["version"] &&
            binding["desired_queue_paused"] == false && controls.contains("run_next") &&
            (!task.mainCheckout || task["workflow"]["checkout_authorized"].flag)
    }

    // A paused queue stops the scheduler before its final access and capacity checks.
    var eligibleForChecks: Bool {
        if project["queue_paused"].flag { return canPrepare }
        return task.editable && task["lifecycle"] == "ready" && task["attention"] != "run_next_requested" &&
            (code == "scheduler.awaiting_admission" || code == "scheduler.ready_for_admission")
    }

    enum Remedy { case project, workflow, content, dependencies, knowledge, conversations, decisions, refresh }

    var label: String {
        ticketLabel(task["lifecycle"].text) + " · " + progress.message
    }

    var progress: (message: String, remedy: Remedy?) {
        if task["lifecycle"] == "backlog" && canQueue {
            return (task.mainCheckout ? "Review folder access" : "Eligible to queue", nil)
        }
        switch code {
        case "task.project_ready", "scheduler.project_readiness_stale":
            return (needsTeam ? teamSetupHint : "Finish project setup", .project)
        case "task.start_baseline_current", "scheduler.start_baseline_stale":
            return ("Review the project folder and registered commit", .project)
        case "task.valid_scope":
            return (task.single && task["acceptance_criteria"].items.isEmpty
                    ? "Add at least one checklist item" : "Review the title and checklist", .content)
        case "task.single_agent_admission", "scheduler.single_agent_admission_stale", "scheduler.single_agent_guidance_stale":
            return ("Check the writer and configuration", .workflow)
        case "retired": return ("Choose a supported workflow", .workflow)
        case "workspace": return ("Refresh to confirm the workspace", .refresh)
        case "task.six_role_settings", "scheduler.role_settings_missing":
            return ("Complete the six role settings", .workflow)
        case "task.profile_activation_and_runtime", "scheduler.capability_authority_stale", "scheduler.task_profile_authority_stale":
            return ("Verify and activate role settings", .workflow)
        case "scheduler.knowledge_hold", "scheduler.recipe_pin_stale": return ("Review knowledge and recipes", .knowledge)
        case "scheduler.conversation_repository_reserved": return ("A conversation is using this folder", .conversations)
        case "scheduler.dependency_incomplete": return ("Waiting for another ticket", .dependencies)
        case "scheduler.checkout_authorization_stale": return ("Review folder access in Workflow", .workflow)
        case "scheduler.main_checkout_pending": return ("Verify original folder access", nil)
        case "scheduler.queue_paused": return ("Automatic start off", nil)
        case "scheduler.repository_claim_active": return ("Waiting for another run to release this folder", nil)
        case "scheduler.global_capacity_full", "scheduler.manager_capacity_full": return ("Waiting for a free agent", nil)
        case "scheduler.ready_for_admission", "scheduler.awaiting_admission":
            return (task["attention"] == "run_next_requested" ? "Preparing this ticket" : "Waiting for final checks before starting", nil)
        default:
            return decision.isNull ? ("Refresh to check this ticket", .refresh) : ("Check the hold in Decisions", .decisions)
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

    init(_ model: DesktopModel) {
        self.model = model
        page = model.page
        identity = model.identity
        revision = model.state["revision"]
        target = model.target
        project = model.project
        task = model.task
        execution = model.state["workflow_execution"].items.first { $0["project_id"].text == model.projectID } ?? .null
    }

    var current: Bool {
        page == .tickets && model.page == page && identity != nil && identity == model.identity && revision == model.state["revision"] &&
            target == model.target && task.id == model.taskID && project.id == model.projectID &&
            (task.isNull || task["project_id"].text == project.id) && model.task == task && model.project == project
    }

    var queueState: TicketQueueState {
        TicketQueueState(task: task, project: project, decisions: model.state["decisions"].items)
    }

    var queueSummary: String {
        let queued = model.state["tasks"].items.filter {
            $0["project_id"].text == project.id && $0["lifecycle"] == "ready" && !$0["archived"].flag
        }
        let decisions = Dictionary(grouping: model.state["decisions"].items, by: { $0["subject"]["task_id"].text })
        let rows = queued.map { TicketQueueState(task: $0, project: project, decisions: decisions[$0.id] ?? []) }
        let eligible = rows.filter(\.eligibleForChecks).count
        let unknown = rows.filter { $0.decision.isNull }.count
        let summary = "\(queued.count) queued · \(eligible) ready for final checks"
        return unknown == 0 ? summary : summary + " · \(unknown) unknown"
    }

    var automaticStartChange: TicketRequest {
        let turnOn = project["queue_paused"].flag
        let command: J = ["kind": "set_queue_paused", "project_id": .string(project.id),
                          "expected_version": project["version"], "paused": .bool(!turnOn)]
        let title = turnOn ? "Start queued tickets automatically" : "Turn off automatic start"
        let effect = turnOn
            ? "Applies to this project’s entire queue, including future tickets. Work may start immediately and use provider quota after final checks. Drafts stay in Drafts."
            : "Turn off automatic start for the entire project. Running work and individual preparation requests continue."
        return TicketRequest(command, title, "\(queueSummary)\n\(effect)")
    }

    func submit(_ request: TicketRequest, form: DesktopForm? = nil, success: ((J) -> Void)? = nil) {
        let id = UUID().uuidString
        let command = request.command
        let taskScoped = !command["task_id"].isNull
        guard current, !project.isNull,
              command["project_id"].isNull || command["project_id"].text == project.id,
              !taskScoped || (!task.isNull && command["task_id"].text == task.id && command["expected_version"] == task["version"])
        else { model.showError(DesktopError.stale.localizedDescription); return }
        let path = request.route == .command ? "/api/command" : "/api/operation"
        let subject = taskScoped ? "\n\(task.ticketName) · version \(task["version"].number ?? 0)" : ""
        let name = project["display_name"].text
        let repository = project["repository_path"].text
        var detail = command["kind"] == "set_queue_paused"
            ? "\(name)\n\(request.detail)\n\n\(repository)"
            : "\(name)\n\(repository)\(subject)\n\n\(request.detail)"
        let changesProject = command["kind"] == "set_queue_paused"
        let changesTicket = taskScoped && ["control", "make_ready", "archive", "restore", "update_task", "set_task_workflow",
                                          "add_dependency", "remove_dependency", "record_integration",
                                          "set_role_settings", "activate_task_profile"].contains(command["kind"].text)
        if (changesProject || changesTicket) && model.forms(.ticket).contains(where: {
            $0.id != form?.id && (changesProject || $0.scope.taskID == task.id) && model.formStatus($0) == .saved
        }) {
            detail += changesProject
                ? "\n\nChanging automatic start makes this project’s local drafts read-only. You can still copy their text."
                : "\n\nOther local edits to this ticket will become read-only. You can still copy their text."
        }
        let validate: (J) -> Bool = { [task, model] response in
            let result = response["result"]
            if command["kind"] == "create_task" {
                guard !model.state["tasks"].items.contains(where: { $0.id == result["entity_id"].text }),
                      result["detail"]["project_id"].isNull || result["detail"]["project_id"] == command["project_id"]
                else { return false }
            }
            return result["operation_id"].text == id && request.matches(result, task: task)
        }
        let complete: (J) -> Void = { [model] response in
            let result = response["result"]
            switch result["state"].text {
            case "profile_pending", "settings_pending_project_activation":
                model.showError("Ticket saved in Drafts. Verify and activate its roles before choosing Queue ticket.")
            case "start_baseline_stale":
                model.showError("Ticket saved in Drafts. Review the registered commit and workflow files in Projects.")
            case "selection_changed_make_ready_again", "admission_invalidated":
                model.showError("Ticket returned to Drafts. Review the changes before choosing Queue ticket again.")
            case "main_verification_requested":
                model.showError("Verification was requested. Refresh to check the result before continuing.")
            default: break
            }
            success?(result)
        }
        if let form {
            model.submitForm(form, path: path, body: request.body(id), confirm: request.title,
                             detail: detail, validate: validate, onSuccess: complete)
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

    func openSession(_ session: J) {
        guard current, !session.id.isEmpty, model.state["active_sessions"].items.contains(session) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let ownTicket = session["task_id"].text == task.id
        if session["status"] == "running" && ownTicket {
            model.openOverview(.sessions, revision: revision.text, project: project.id, task: task.id, session: session.id)
        } else {
            // The running-session route excludes recorded output and internal verification tickets.
            model.navigate(.sessions)
            guard model.page == .sessions, model.projectID == project.id else { return }
            if !ownTicket { model.taskID = "" }
            model.sessionID = session.id
        }
    }
}

private enum TicketEdit: Equatable {
    case create, fields, workflow, role(String), addDependency, integration(String)

    var title: String {
        switch self {
        case .create: return "New ticket"
        case .fields: return "Edit ticket"
        case .workflow: return "Change workflow or workspace"
        case .role(let role): return "Edit " + ticketLabel(role)
        case .addDependency: return "Add dependency"
        case .integration: return "Record integration"
        }
    }

    var saveLabel: String {
        switch self {
        case .create: return "Save to project"
        case .fields: return "Save changes to project"
        case .workflow: return "Save workflow choice"
        case .role: return "Save role request"
        case .addDependency, .integration: return title
        }
    }

    var key: String {
        switch self {
        case .create: return "create"
        case .fields: return "fields"
        case .workflow: return "workflow"
        case .role: return "role"
        case .addDependency: return "addDependency"
        case .integration: return "integration"
        }
    }

    init?(fields: J, taskID: String) {
        if taskID.isEmpty {
            guard fields["edit"] == "create" else { return nil }
            self = .create
            return
        }
        guard fields["source"].isNull else { return nil }
        switch fields["edit"].text {
        case "fields": self = .fields
        case "workflow": self = .workflow
        case "role" where ticketRoles.contains(fields["role"].text): self = .role(fields["role"].text)
        case "addDependency": self = .addDependency
        case "integration" where !fields["dependency"].text.isEmpty: self = .integration(fields["dependency"].text)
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
    let source: J
    var title: String
    var description: String
    var criteria: String
    var priority: Int64
    var workflow: TicketWorkflow
    var roles: [String: TicketRole] = [:]
    var dependency = ""
    var reference = ""

    @MainActor init(_ edit: TicketEdit, scope: TicketScope, form: DesktopForm, source: J = .null) {
        self.form = form
        self.edit = edit
        identity = scope.identity
        target = scope.target
        project = scope.project
        task = scope.task
        self.source = source
        title = task["title"].text
        description = task["description"].text
        criteria = task["acceptance_criteria"].items.map(\.text).joined(separator: "\n")
        priority = task["priority"].number ?? 0
        workflow = TicketWorkflow(task: task, execution: scope.execution)
        if case .role(let role) = edit {
            let latest = task.setting(role)["config"]
            let override = task["role_overrides"][role]
            let fallback = override.isNull ? project["settings"]["roles"][role] : override
            roles[role] = TicketRole(latest.isNull ? fallback : latest)
        }
        if case .integration(let id) = edit { dependency = id }
    }

    var ordinaryCreate: Bool { edit == .create && source.isNull && !workflow.single && !workflow.main }

    var recoveryText: String {
        var parts = [title, description]
        if !criteria.isEmpty { parts.append("Acceptance checklist\n" + criteria) }
        if edit == .create || edit == .fields { parts.append("Priority · " + priorityLabel(priority)) }
        if edit == .create || edit == .workflow {
            parts.append(workflow.single ? "Single agent" : "TRIP")
            parts.append(workflow.main ? "Original folder" : "Separate copy")
            if !workflow.configuration.isEmpty { parts.append("Configuration · " + workflow.configuration) }
            if !workflow.profile.isEmpty { parts.append("Writer · " + workflow.profile) }
            if !workflow.checks.isEmpty { parts.append("Checks · " + workflow.checks.joined(separator: ", ")) }
        }
        for role in ticketRoles {
            if let choice = roles[role] {
                parts.append("\(ticketLabel(role)) · \(choice.provider) · \(choice.model) · \(choice.effort)")
            }
        }
        if !dependency.isEmpty { parts.append("Dependency · " + dependency) }
        if !reference.isEmpty { parts.append("Integrated commit or branch · " + reference) }
        return parts.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    // Save the editable selection even if it is incomplete. Only the service can
    // turn these references into a workflow, a conversation bundle or permission.
    var localFields: J {
        var fields: J = ["edit": .string(edit.key)]
        if edit == .create || edit == .fields {
            fields["title"] = .string(title)
            fields["description"] = .string(description)
            fields["criteria"] = .string(criteria)
            fields["priority"] = .int(priority)
        }
        if edit == .create || edit == .workflow {
            fields["single"] = .bool(workflow.single)
            fields["main"] = .bool(workflow.main)
            fields["configuration"] = .string(workflow.configuration)
            fields["profile"] = .string(workflow.profile)
            fields["checks"] = .array(workflow.checks.map(J.string))
        }
        if !roles.isEmpty { fields["roles"] = .object(roles.mapValues(\.config)) }
        if !source.isNull { fields["source"] = source }
        switch edit {
        case .role(let role): fields["role"] = .string(role)
        case .addDependency: fields["dependency"] = .string(dependency)
        case .integration:
            fields["dependency"] = .string(dependency)
            fields["reference"] = .string(reference)
        default: break
        }
        return fields
    }

    @MainActor init?(resuming form: DesktopForm, fields: J, scope: TicketScope) {
        guard scope.current, scope.project.id == form.scope.projectID, scope.task.id == form.scope.taskID,
              let edit = TicketEdit(fields: fields, taskID: scope.task.id) else { return nil }
        self.init(edit, scope: scope, form: form, source: fields["source"])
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
            workflow.configuration = fields["configuration"].text
            workflow.profile = fields["profile"].text
            workflow.checks = fields["checks"].items.map(\.text)
        }
        if edit == .create {
            guard fields["roles"].fields.keys.allSatisfy({ ticketRoles.contains($0) }) else { return nil }
            roles = fields["roles"].fields.mapValues(TicketRole.init)
        }
        if case .role(let role) = edit { roles[role] = TicketRole(fields["roles"][role]) }
        if edit == .addDependency { dependency = fields["dependency"].text }
        if case .integration = edit { reference = fields["reference"].text }
        guard localFields == fields else { return nil }
    }

    var criteriaValues: J {
        if !task.isNull && criteria == task["acceptance_criteria"].items.map(\.text).joined(separator: "\n") {
            return task["acceptance_criteria"]
        }
        return .array(criteria.components(separatedBy: .newlines).map {
            $0.trimmingCharacters(in: .whitespacesAndNewlines)
        }.filter { !$0.isEmpty }.map(J.string))
    }

    func candidates(_ tasks: [J]) -> [J] {
        let existing = Set(task["dependencies"].items.map { $0["task_id"].text })
        return tasks.filter {
            $0["project_id"].text == project.id && $0.id != task.id && !$0["archived"].flag &&
                $0["lifecycle"] != "cancelled" && !existing.contains($0.id)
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
            return "The selection changed. Choose Finish later, then check the current ticket."
        }
        switch edit {
        case .create, .fields:
            guard !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                return "Enter a title to save to the project."
            }
            guard title.unicodeScalars.count <= 200 else { return "Use at most 200 characters for the title." }
            if edit == .fields {
                guard scope.task.editable, task.completeFields, task.taskFields == scope.task.taskFields else {
                    return "Ticket details changed or are unavailable. Keep this draft and reopen the ticket."
                }
                return nil
            }
            guard task.isNull, form.scope.projectID == project.id else {
                return "The selected project does not match the new ticket."
            }
            guard project["settings"]["roles"] == scope.project["settings"]["roles"] else {
                return "Project role defaults changed. Copy your edits and reopen New ticket to review them."
            }
            if !ordinaryCreate && !roles.isEmpty {
                return "Switch back to isolated TRIP to keep these overrides, or remove them before saving."
            }
            if ordinaryCreate, let role = ticketRoles.first(where: { roles[$0]?.complete == false }) {
                return "Choose a provider, exact model and effort for \(ticketLabel(role))."
            }
            return workflow.issue(scope.execution)
        case .workflow:
            guard scope.task.editable, scope.task.workspaceCurrent, !scope.execution.isNull else {
                return "This workflow cannot be changed now. Refresh and check its workspace."
            }
            if let issue = workflow.issue(scope.execution) { return issue }
            let initial = TicketWorkflow(task: task, execution: scope.execution)
            if !task.retired && initial.selection(creating: false) == workflow.selection(creating: false) &&
                !(task.mainCheckout && task["lifecycle"] == "ready" && task["workflow"]["checkout_authorized"] == false) {
                return "Choose a different workflow, configuration, profile, set of checks or workspace."
            }
        case .role(let role):
            guard scope.task.canEditRoles, task.setting(role) == scope.task.setting(role) else {
                return "The requested role changed. Reopen the current role."
            }
            if roles[role]?.complete != true { return "Choose a provider, exact model and effort." }
        case .addDependency:
            if !scope.task.editable || !candidates(scope.model.state["tasks"].items).contains(where: { $0.id == dependency }) {
                return "Choose another ticket in this project."
            }
        case .integration:
            guard scope.task.editable, scope.task["dependencies"].items.contains(where: {
                $0["task_id"].text == dependency && $0["verified_at"].isNull
            }) else { return "The dependency changed. Reopen the ticket." }
            if reference.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter the integrated commit or branch." }
        }
        return nil
    }

    func queueIssue(_ currentProject: J) -> String? {
        guard ordinaryCreate, currentProject["trip"]["readiness"] == "ready" else {
            return "You can save a draft now. " + teamSetupHint
        }
        for role in ticketRoles {
            let activated = TicketRole(currentProject["settings"]["roles"][role])
            if !activated.complete || (roles[role] ?? activated) != activated {
                return "Save a draft first. Verify and activate \(ticketLabel(role)) before queueing."
            }
        }
        return nil
    }

    func request(execution: J, tasks: [J], queue: Bool) -> TicketRequest {
        let fields: J = ["title": .string(title), "description": .string(description),
                         "acceptance_criteria": criteriaValues, "priority": .int(priority)]
        let text = "\(title)\n\(description)\n\nPriority · \(priorityLabel(priority))\n" +
            criteriaValues.items.map { "• " + $0.text }.joined(separator: "\n")
        let name = tasks.first { $0.id == dependency }?.ticketName ?? dependency
        switch edit {
        case .create:
            var command = fields
            command["kind"] = "create_task"
            command["project_id"] = .string(project.id)
            var detail = workflow.summary(execution) + "\n\n" + text
            if ordinaryCreate {
                command["ready"] = .bool(queue)
                command["role_overrides"] = .object(roles.mapValues(\.config))
                for role in ticketRoles {
                    let choice = roles[role] ?? TicketRole(project["settings"]["roles"][role])
                    detail += "\n\(ticketLabel(role)) · \(choice.summary)"
                }
                if queue {
                    detail += project["queue_paused"].flag
                        ? "\n\nAutomatic start is off. This ticket will wait in the queue."
                        : "\n\nAutomatic start is on. This ticket may start immediately and use provider quota."
                } else { detail += "\n\nSave to the project without starting a run." }
                return TicketRequest(command, queue ? "Create and queue ticket" : edit.saveLabel, detail)
            }
            command["selection"] = workflow.selection(creating: true)
            if !source.isNull {
                let messages = source["messages"].items
                command["conversation_source"] = source
                detail += messages.isEmpty
                    ? "\n\nLink conversation \(source["conversation_id"].text) without attaching any messages."
                    : "\n\nFreeze \(messages.count) reference messages from \(source["conversation_id"].text)."
            }
            return TicketRequest(command, edit.saveLabel, detail + "\n\nSave to the project without starting a run or granting folder access.", route: .workflow)
        case .fields:
            var command = task.taskCommand("update_task", fields)
            command["manual_order"] = task["manual_order"]
            command["role_overrides"] = .null
            let effect = task.single && task["lifecycle"] == "ready" ? "\nThis returns the ticket to Drafts." : ""
            return TicketRequest(command, edit.saveLabel, text + "\n\nKeep the current workflow and role choices." + effect)
        case .workflow:
            let command = task.taskCommand("set_task_workflow", ["selection": workflow.selection(creating: false)])
            let effect = task["lifecycle"] == "ready" ? "\nThis returns the queued ticket to Drafts." : ""
            return TicketRequest(command, edit.saveLabel, workflow.summary(execution) + effect, route: .workflow)
        case .role(let role):
            let config = roles[role] ?? TicketRole(.null)
            let command = task.taskCommand("set_role_settings", ["role": .string(role), "config": config.config])
            return TicketRequest(command, edit.saveLabel, "\(ticketLabel(role)) · \(config.summary)\nVerification and activation are separate.")
        case .addDependency:
            let command = task.taskCommand("add_dependency", ["depends_on_task_id": .string(dependency)])
            return TicketRequest(command, edit.saveLabel, "Wait for the accepted changes from \(name) to be integrated.")
        case .integration:
            let command = task.taskCommand("record_integration", ["depends_on_task_id": .string(dependency), "git_ref": .string(reference)])
            return TicketRequest(command, edit.saveLabel, "Verify the accepted changes from \(name) at \(reference).")
        }
    }
}

private struct WriterTestFromDraft: EnvironmentKey {
    static var defaultValue: (@MainActor (String, String, String) -> Void)? { nil }
}

extension EnvironmentValues {
    var openTestFromDraft: (@MainActor (String, String, String) -> Void)? {
        get { self[WriterTestFromDraft.self] }
        set { self[WriterTestFromDraft.self] = newValue }
    }
}

enum TicketSetupSelection {
    case team(project: String)
    case writer(project: String, profile: String, configuration: String)

    @MainActor fileprivate func workflow(in scope: TicketScope) -> TicketWorkflow? {
        var workflow = TicketWorkflow(task: .null, execution: scope.execution)
        switch self {
        case .team(let project):
            guard scope.project.id == project, scope.project["trip"]["readiness"] == "ready" else { return nil }
            workflow.single = false
        case .writer(let project, let profile, let configuration):
            workflow.single = true
            workflow.profile = profile
            workflow.configuration = configuration
            let admission = scope.execution.admission(profile: profile, configuration: configuration)
            guard scope.project.id == project, admission["state"] == "activated",
                  workflow.issue(scope.execution) == nil else { return nil }
        }
        return workflow
    }
}

extension DesktopModel {
    func newWriterTicket(project: String, revision: String, profile: String, configuration: String) {
        newTicketFromSetup(.writer(project: project, profile: profile, configuration: configuration), revision: revision)
    }

    func newTeamTicket(project: String, revision: String) {
        newTicketFromSetup(.team(project: project), revision: revision)
    }

    private func newTicketFromSetup(_ choice: TicketSetupSelection, revision: String) {
        guard page == .providers || page == .projects, !projectID.isEmpty, state["revision"].text == revision,
              !creatingTicket, choice.workflow(in: TicketScope(self)) != nil else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        writerTicketSelection = choice
        newTicket()
        if !creatingTicket { writerTicketSelection = nil }
    }
}

@MainActor
struct ParkedTicketAction: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        if let form = model.parkedTicket, !model.ticketHasEdits, form.scope.identity == model.identity,
           form.scope.projectID == model.projectID, model.forms(.ticket).contains(form) {
            let saved = model.formStatus(form) == .saved
            HStack {
                Label(saved ? "Your ticket is saved on this Mac." : "Your draft needs review on this Mac.",
                      systemImage: "square.and.pencil")
                if !form.fields["title"].text.isEmpty {
                    Text(verbatim: form.fields["title"].text).foregroundColor(.secondary).lineLimit(1)
                }
                Spacer()
                Button(saved ? "Return to my ticket" : "Review local draft") {
                    guard model.parkedTicket == form, model.forms(.ticket).contains(form), model.flushForms(),
                          !model.hasDraft, model.pending == nil else {
                        model.showError("Finish the current changes and check any pending request before returning.")
                        return
                    }
                    model.openOverview(.tickets, revision: model.state["revision"].text, project: form.scope.projectID)
                    if model.page == .tickets && model.projectID == form.scope.projectID {
                        model.resumeParkedTicket = true
                    }
                }.desktopAction(.navigation)
            }.padding(.horizontal, 12).padding(.vertical, 6)
        }
    }
}

@MainActor
struct TicketsView: View {
    @ObservedObject var model: DesktopModel
    @State private var editor: TicketDraft?
    @State private var created: (task: String, scope: DesktopForm.Scope, search: String, section: String)?
    @State private var section = "Active"
    @State private var search = ""
    @State private var grouped = true
    @State private var choosingProject = false
    @State private var draftsProject = ""
    @State private var requestedEdit: (edit: TicketEdit, taskID: String, version: J)?
    @State private var discardImport = false
    @FocusState private var searching: Bool

    var body: some View {
        let scope = TicketScope(model)
        VStack(alignment: .leading, spacing: 10) {
            if let editor, editor.identity == scope.identity {
                TicketEditor(scope: scope, draft: binding(for: editor), finish: finish)
                    .id(editor.form.id)
            } else if model.state.isNull {
                Text("Connect to the service to load tickets.")
                Button("Refresh") { model.refresh() }.desktopAction(.primary)
            } else if !model.promotion.isNull {
                promotion(model.promotion)
            } else if model.state["projects"].items.isEmpty {
                Text("Add a project before creating tickets.")
                Button("Add project…") { model.addProject() }.desktopAction(.primary)
            } else if choosingProject {
                Text("Choose a project for the new ticket").font(.title2.bold())
                List(model.state["projects"].items, id: \.id) { project in
                    Button {
                        guard scope.current, model.state["projects"].items.contains(project) else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        choosingProject = false
                        model.projectID = project.id
                        request(.create, scope: TicketScope(model))
                    } label: {
                        HStack {
                            ProjectBadge(project: project)
                            Text(verbatim: project["display_name"].text).font(.headline)
                            Text(verbatim: project["repository_path"].text)
                                .foregroundColor(.secondary).lineLimit(1).truncationMode(.middle)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                    }.buttonStyle(.plain)
                }
                Button("Cancel") { choosingProject = false }.keyboardShortcut(.cancelAction)
            } else if !draftsProject.isEmpty && draftsProject == scope.project.id {
                localDrafts(scope)
            } else {
                toolbar(scope)
                Divider()
                HSplitView {
                    board(scope).frame(minWidth: 245, idealWidth: 285, maxWidth: 440)
                    if scope.task.isNull {
                        Text("Select a ticket or choose New ticket.").foregroundColor(.secondary)
                            .frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        TicketDetail(scope: scope, edit: { request($0, scope: scope) })
                            .id(scope.task.id).frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
            }
        }
        .padding(12).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear {
            followSelection()
            returnToDraft()
            beginRequestedTicket()
        }
        .onChange(of: model.resumeParkedTicket) { _ in returnToDraft() }
        .onChange(of: model.creatingTicket) { _ in beginRequestedTicket() }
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
    }

    private func returnToDraft() {
        guard model.resumeParkedTicket, model.page == .tickets else { return }
        model.resumeParkedTicket = false
        guard let form = model.parkedTicket, model.projectID == form.scope.projectID,
              form.scope.identity == model.identity, model.forms(.ticket).contains(form) else {
            model.showError("This draft changed. Check Local drafts in the original project.")
            return
        }
        draftsProject = form.scope.projectID
        requestedEdit = nil
        if model.formStatus(form) == .saved { resume(form, scope: TicketScope(model)) }
    }

    private func beginRequestedTicket() {
        guard model.creatingTicket, model.page == .tickets else { return }
        let selection = model.writerTicketSelection
        model.writerTicketSelection = nil
        model.creatingTicket = false
        guard !model.hasDraft, !model.state["projects"].items.isEmpty else { return }
        closeDrafts()
        choosingProject = model.project.isNull
        let scope = TicketScope(model)
        if let selection {
            guard let workflow = selection.workflow(in: scope) else {
                model.showError("The workflow changed. Review this project’s setup before creating a ticket.")
                return
            }
            begin(.create, scope: scope, workflow: workflow)
        } else if !choosingProject {
            request(.create, scope: scope)
        }
    }

    private func followSelection() {
        let task = model.task
        if !task.isNull {
            choosingProject = false
            section = task["archived"].flag ? "Archive" : task.finished ? "Completed" : "Active"
        }
    }

    private func binding(for initial: TicketDraft) -> Binding<TicketDraft> {
        Binding(get: { editor ?? initial }, set: { updated in
            let status = model.formStatus(updated.form)
            guard editor?.form.id == updated.form.id, model.page == .tickets,
                  !model.busy, model.confirmation == nil, !model.readOnly,
                  updated.form.scope.projectID == model.projectID, updated.form.scope.taskID == model.taskID,
                  updated.form.scope.identity == model.identity, status != .stale, status != .uncertain else { return }
            editor = updated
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
            return "A save may have succeeded. Check the project’s tickets before discarding the uncertain draft."
        }
        return nil
    }

    private func begin(_ edit: TicketEdit, scope: TicketScope, promotion: J = .null, workflow: TicketWorkflow? = nil) {
        guard scope.current, editor == nil, !model.ticketHasEdits, !scope.project.isNull,
              !model.busy, model.confirmation == nil, promotion == model.promotion,
              promotion.isNull || promotion["project_id"].text == scope.project.id else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let taskID = edit == .create ? "" : scope.task.id
        if let block = startBlock(taskID) { model.showError(block); return }
        guard edit == .create || !taskID.isEmpty else { model.showError(DesktopError.stale.localizedDescription); return }
        if edit == .create || edit == .workflow {
            model.openOverview(.tickets, revision: scope.revision.text, project: scope.project.id, task: taskID)
            guard model.taskID == taskID, model.target.isNull else { return }
        }
        guard let form = model.makeForm(.ticket, taskID: taskID) else { return }
        var source = J.null
        if !promotion.isNull {
            let selection = promotion["source"]
            source = ["conversation_id": selection["conversation_id"], "messages": .array(selection["messages"].items.map {
                ["message_id": $0["message_id"], "content_hash": $0["content_hash"]]
            })]
        }
        var draft = TicketDraft(edit, scope: TicketScope(model), form: form, source: source)
        if let workflow { draft.workflow = workflow }
        if !promotion.isNull { draft.description = promotion["original_request"].text }
        model.saveForm(form, fields: draft.localFields)
        closeDrafts()
        editor = draft
        model.ticketHasEdits = true
        if !promotion.isNull { model.clearPromotion() }
    }

    private func resume(_ form: DesktopForm, scope: TicketScope) {
        guard scope.current, editor == nil, !model.hasDraft, model.pending?.formID == nil,
              model.formsAvailable, model.formStatus(form) == .saved, model.forms(.ticket).contains(form) else {
            model.showError("This local draft changed or has an unresolved save. Check the current project and request.")
            return
        }
        let original = form.scope
        model.openOverview(.tickets, revision: scope.revision.text, project: original.projectID, task: original.taskID)
        guard model.target.isNull, model.taskID == original.taskID, model.projectID == original.projectID,
              let fields = model.resumeForm(form) else { return }
        guard let draft = TicketDraft(resuming: form, fields: fields, scope: TicketScope(model)) else {
            model.showError("This draft cannot be restored safely. Copy its text and review the current ticket.")
            return
        }
        if model.parkedTicket?.id == form.id { model.parkedTicket = nil }
        closeDrafts()
        editor = draft
        model.ticketHasEdits = true
    }

    @ViewBuilder private func localDrafts(_ scope: TicketScope) -> some View {
        let forms = model.forms(.ticket)
        Text("Local drafts").font(.title2.bold())
        Text("Resume a draft or copy its text. Local changes stay on this Mac until you save to the project.")
        if model.pending?.formID != nil {
            Text("Check the saved request before resuming a draft.")
        }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if forms.isEmpty { Text("No local drafts in this project.").foregroundColor(.secondary) }
                ForEach(forms) { form in
                    TicketDraftRow(model: model, form: form) { resume(form, scope: scope) }
                    Divider()
                }
            }.padding(4)
        }
        if let request = requestedEdit, let block = startBlock(request.taskID) {
            Text(verbatim: block)
        }
        HStack {
            Button("Back to tickets") { closeDrafts() }.keyboardShortcut(.cancelAction)
            Spacer()
            if let request = requestedEdit {
                if scope.task.id != request.taskID || scope.task["version"] != request.version {
                    Text("The ticket changed. Go back and review it first.")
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
        model.ticketHasEdits = false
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
        guard model.taskID.isEmpty, model.sessionID.isEmpty, model.target.isNull, model.promotion.isNull,
              model.confirmation == nil, !model.ticketHasEdits else { return true }
        return model.creatingTicket || editor != nil ||
            choosingProject || !draftsProject.isEmpty || search != created.search || section != created.section
    }

    private func selectCreatedTicket() {
        guard let created else { return }
        guard !leftCreationContext else { self.created = nil; return }
        let matches = model.state["tasks"].items.filter { $0.id == created.task }
        if (matches.isEmpty || model.readOnly) && (model.refreshing || model.busy) { return }
        self.created = nil
        guard !model.readOnly else { return }
        guard matches.count == 1, matches[0]["project_id"].text == created.scope.projectID else {
            if model.message.isEmpty {
                model.showError("The service recorded the new ticket, but it is missing from this project. Refresh before creating another.")
            }
            return
        }
        search = ""
        model.taskID = created.task
        followSelection()
    }

    private func promotion(_ handoff: J) -> some View {
        let project = model.state["projects"].items.first { $0.id == handoff["project_id"].text }
        let source = handoff["source"]
        let linkOnly = handoff["link_only"].flag
        return VStack(alignment: .leading, spacing: 12) {
            Text("Create a draft from this conversation?").font(.title2)
            Text(verbatim: project?["display_name"].text ?? "Project unavailable")
            if !handoff["original_request"].text.isEmpty {
                Text(verbatim: handoff["original_request"].text).lineLimit(4).textSelection(.enabled)
            }
            if linkOnly {
                Text(verbatim: "Link conversation \(source["conversation_id"].text) without attaching messages. Import grants no permission to run an agent.")
            } else {
                Text("The service checks the exact selected messages when you save. Import grants no permission to run an agent.")
            }
            if !model.forms(.ticket).isEmpty {
                Text("This creates a separate local draft. Your other drafts stay on this Mac.")
            }
            if let block = startBlock("") { Text(verbatim: block) }
            HStack {
                Button("Import into new ticket") {
                    guard model.promotion == handoff, let project, model.project == project, !model.ticketHasEdits else { return }
                    guard !source["conversation_id"].text.isEmpty, case .array(let messages) = source["messages"],
                          messages.isEmpty == linkOnly else {
                        model.showError("The conversation selection is inconsistent. Discard this import and select the source again.")
                        return
                    }
                    begin(.create, scope: TicketScope(model), promotion: handoff)
                }.desktopAction(.primary).disabled(project != model.project || model.ticketHasEdits || startBlock("") != nil)
                Button("Discard import…", role: .destructive) { discardImport = true }
                    .alert("Discard this import?", isPresented: $discardImport) {
                        Button("Keep import", role: .cancel) {}
                        Button("Discard import", role: .destructive) {
                            if model.promotion == handoff { model.clearPromotion() }
                        }
                    } message: {
                        Text("The conversation stays unchanged. You will lose this unsaved selection.")
                    }
            }
            if !linkOnly {
                ScrollView { TicketExcerpts(messages: handoff["previews"].items) }
            }
        }
    }

    private func toolbar(_ scope: TicketScope) -> some View {
        let project = scope.project
        let paused = project["queue_paused"].flag
        let execution = scope.execution
        let forms = model.forms(.ticket)
        return HStack {
            if project.isNull {
                Text("Choose a project for local drafts, automatic start and defaults.").foregroundColor(.secondary)
            } else {
                Button("Local drafts (\(forms.count))") {
                    guard scope.current else { return }
                    requestedEdit = nil
                    draftsProject = project.id
                }.desktopAction(.secondary)
                if !model.formsAvailable {
                    Text("Draft storage unavailable.")
                    Button("Refresh") { model.refresh() }
                }
                VStack(alignment: .leading) {
                    Text(paused ? "Automatic start off" : "Automatic start on")
                    Text(scope.queueSummary).font(.caption).foregroundColor(.secondary)
                }
                Button(paused ? "Turn on…" : "Turn off…") {
                    scope.submit(scope.automaticStartChange)
                }
                .accessibilityLabel(paused ? "Turn on automatic start" : "Turn off automatic start")
                DesktopHelp("Automatic start", "Applies to every queued ticket in this project. Eligible tickets may start immediately and use provider quota. The service checks access, dependencies and capacity before each start.")
            }
            Spacer()
            Menu("More") {
                Button("Projects") { scope.open(.projects) }
                Button("Providers") { scope.open(.providers) }
                if let version = execution["default_version"].number {
                    Menu("Default · " + ticketLabel(execution["default_family"].text)) {
                        ForEach(["trip", "single_agent"], id: \.self) { family in
                            Button("Use \(ticketLabel(family)) for new tickets") {
                                let command: J = ["kind": "set_project_workflow_default", "project_id": .string(project.id),
                                                  "expected_version": .int(version), "family": .string(family)]
                                scope.submit(TicketRequest(command, "Change project default",
                                    "Preselect \(ticketLabel(family)) for new tickets. Existing tickets keep their workflow.", route: .workflow))
                            }.disabled(execution["default_family"].text == family &&
                                (execution["default_preset"].isNull || execution["default_preset"] == "single_agent"))
                        }
                    }.fixedSize()
                }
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
        let rows = model.state["tasks"].items.filter { row in
            guard scope.project.isNull || row["project_id"].text == scope.project.id else { return false }
            let status = row["archived"].flag ? "Archive" : row.finished ? "Completed" : "Active"
            return status == section && (needle.isEmpty || row.ticketName.localizedCaseInsensitiveContains(needle)
                || row["description"].text.localizedCaseInsensitiveContains(needle))
        }
        let lanes = ["awaiting_review", "backlog", "ready", "in_progress", "validation", "done", "cancelled"]
        let other = Set(rows.map { $0["lifecycle"].text }).subtracting(lanes).sorted()
        return VStack(alignment: .leading) {
            Picker("Show tickets", selection: Binding(get: { section }, set: { newSection in
                if section != newSection && !model.ticketHasEdits {
                    section = newSection
                    model.taskID = ""
                }
            })) {
                ForEach(["Active", "Completed", "Archive"], id: \.self) { Text($0).tag($0) }
            }.pickerStyle(.segmented).labelsHidden()
            HStack {
                TextField("Filter tickets", text: $search).focused($searching)
                Button { searching = true } label: { Image(systemName: "magnifyingglass") }
                    .desktopIcon("Find tickets", help: "Find tickets (⌘F)").keyboardShortcut("f")
            }
            HStack {
                Text(rows.count == 1 ? "1 project ticket" : "\(rows.count) project tickets").foregroundColor(.secondary)
                Spacer()
                Toggle("Group by status", isOn: $grouped)
            }.font(.callout)
            if rows.isEmpty && drafts.isEmpty {
                Text(needle.isEmpty ? "No tickets here." : "No tickets match this search.").foregroundColor(.secondary)
                if !needle.isEmpty { Button("Clear search") { search = "" } }
                Spacer()
            } else {
                List(selection: Binding<String?>(get: { scope.task.isNull ? nil : scope.task.id }, set: { id in
                    guard let id, scope.current, !model.ticketHasEdits, rows.contains(where: { $0.id == id }) else { return }
                    model.taskID = id
                })) {
                    if !drafts.isEmpty {
                        Section("Private · On this Mac") {
                            ForEach(drafts) { form in
                                VStack(alignment: .leading, spacing: 4) {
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
                            let items = rows.filter { $0["lifecycle"].text == lifecycle }
                            if !items.isEmpty {
                                Section(header: Text(ticketLabel(lifecycle))) { cards(items) }
                            }
                        }
                    } else { cards(rows) }
                }
            }
        }.padding(.trailing, 10).frame(maxHeight: .infinity, alignment: .top)
    }

    private func cards(_ rows: [J]) -> some View {
        ForEach(rows, id: \.id) { row in
            let project = model.state["projects"].items.first { $0.id == row["project_id"].text }
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: row["title"].text).font(.headline).lineLimit(2)
                Text(verbatim: "\(row.id) · \(ticketLabel(row["lifecycle"].text)) · \(priorityLabel(row["priority"].number ?? 0))")
                Text(verbatim: (project?["display_name"].text ?? "") + (row.single ? " · Single agent" : " · TRIP"))
                    .foregroundColor(.secondary).lineLimit(1)
                if let project, row.editable {
                    Text(verbatim: TicketQueueState(task: row, project: project, decisions: model.state["decisions"].items).progress.message).bold()
                } else if let ticket = model.workspaceIndex.tickets.first(where: { $0.id == row.id }),
                   ticket.status != ticketLabel(row["lifecycle"].text) {
                    Text(verbatim: ticket.status).bold()
                }
            }.font(.caption).padding(.vertical, 4).tag(row.id)
        }
    }
}

@MainActor
private func localDraftTitle(_ form: DesktopForm, _ model: DesktopModel) -> String {
    let taskID = form.scope.taskID
    if !form.fields["title"].text.isEmpty { return form.fields["title"].text }
    if taskID.isEmpty { return "Untitled ticket" }
    if model.formStatus(form) == .stale { return "Earlier ticket edits" }
    return model.state["tasks"].items.first {
        $0.id == taskID && $0["project_id"].text == form.scope.projectID
    }?["title"].text ?? "Ticket unavailable"
}

@MainActor
private struct TicketDraftRow: View {
    @ObservedObject var model: DesktopModel
    let form: DesktopForm
    let resume: () -> Void

    private var fields: J { form.fields }
    private var title: String { localDraftTitle(form, model) }

    var body: some View {
        let edit = TicketEdit(fields: fields, taskID: form.scope.taskID)
        let status = model.formStatus(form)
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                VStack(alignment: .leading) {
                    Text(verbatim: title).font(.headline).lineLimit(2)
                    Text(verbatim: edit?.title ?? "Unrecognized draft").foregroundColor(.secondary)
                }
                Spacer()
                if status == .saved && edit != nil {
                    Button("Resume", action: resume)
                        .disabled(!model.formsAvailable || model.pending?.formID != nil)
                        .accessibilityLabel(Text("Resume \(title)"))
                }
                Button("Discard…", role: .destructive) {
                    if model.forms(.ticket).contains(form) { _ = model.discardForm(form) }
                }.disabled(model.pending?.formID == form.id)
            }
            DesktopFormNotice(model: model, form: form)
            if let version = form.scope.taskVersion {
                Text(verbatim: "\(form.scope.taskID) · Version \(version)").font(.caption).textSelection(.enabled)
            }
            if status == .stale {
                Text(verbatim: "Original folder · " + form.scope.path).textSelection(.enabled)
            }
            if !fields["single"].isNull {
                Text(verbatim: (fields["single"].flag ? "Single agent" : "TRIP") +
                    (fields["main"].flag ? " · Original folder" : " · Separate copy"))
            }
            if !fields["source"].isNull {
                Text("Conversation linked · \(fields["source"]["messages"].items.count) references")
            }
            if !fields["description"].text.isEmpty {
                Text(verbatim: fields["description"].text).lineLimit(2).foregroundColor(.secondary)
            }
            DisclosureGroup("Saved text and settings") {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(["title", "description", "criteria", "dependency", "reference", "configuration", "profile"], id: \.self) { key in
                        if !fields[key].text.isEmpty {
                            Text(key == "criteria" ? "Checklist" : ticketLabel(key)).bold()
                            Text(verbatim: fields[key].text)
                        }
                    }
                    if let priority = fields["priority"].number { Text("Priority · " + priorityLabel(priority)) }
                    if !fields["checks"].items.isEmpty {
                        Text(verbatim: "Checks · " + fields["checks"].items.map(\.text).joined(separator: ", "))
                    }
                    ForEach(fields["roles"].fields.keys.sorted(), id: \.self) { role in
                        let choice = TicketRole(fields["roles"][role])
                        Text(verbatim: "\(ticketLabel(role)) · \(choice.provider) · \(choice.model) · \(choice.effort)")
                    }
                    if !fields["source"].isNull {
                        Text(verbatim: "Conversation · " + fields["source"]["conversation_id"].text)
                        Text(verbatim: fields["source"]["messages"].items.map {
                            $0["message_id"].text + " · " + $0["content_hash"].text
                        }.joined(separator: "\n"))
                    }
                    Text(verbatim: "Local draft · " + form.id.uuidString).font(.caption)
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }
        }
    }
}

@MainActor
private struct TicketEditor: View {
    let scope: TicketScope
    @Binding var draft: TicketDraft
    let finish: (J?) -> Void
    @FocusState private var writingTitle: Bool
    @State private var references: [J]?
    @State private var referenceError = ""
    @State private var reload = 0
    @State private var copied = false
    @State private var finishAfterWriter = false

    private var model: DesktopModel { scope.model }
    private var status: DesktopFormStatus { model.formStatus(draft.form) }
    private var stale: Bool {
        status == .stale || !draft.matchesProject(scope) || draft.task.id != scope.task.id
    }
    private var locked: Bool { stale || status == .uncertain }
    private var choosingWriter: Bool {
        (draft.edit == .create || draft.edit == .workflow) && draft.workflow.single
    }
    private var needsWriter: Bool {
        choosingWriter && (scope.execution["configurations"].items.isEmpty ||
            !scope.execution.writers.contains { TicketRole($0["current_revision"]).complete })
    }
    private var saveIssue: String? {
        if model.pending != nil { return "Check the saved request before saving to the project." }
        if !model.formsAvailable || !model.storageAvailable { return "Check local storage and refresh before saving to the project." }
        if model.forms(.ticket).contains(where: {
            $0.scope.taskID == draft.task.id && $0.id != draft.form.id && model.formStatus($0) == .uncertain
        }) {
            return "An earlier save is unresolved. Finish later and check Local drafts."
        }
        if !draft.source.isNull && references == nil {
            return referenceError.isEmpty ? "Checking conversation references…" : referenceError
        }
        return draft.issue(scope)
    }

    var body: some View {
        Group {
            if scope.page == .providers {
                VStack(alignment: .leading, spacing: 10) {
                    if stale {
                        recovery
                    } else {
                        Text("Your ticket is open. Save writer changes, then return to Tickets or save the draft and open a writer test.")
                            .foregroundColor(.secondary)
                    }
                    // Writer edits have their own validity and must survive a change to the ticket.
                    ProvidersView(model: model)
                        .environment(\.openTestFromDraft, parkForWriterTest)
                }
            } else if stale {
                recovery
            } else {
                editor
            }
        }
        .onChange(of: model.editedForm == nil) { clear in
            guard clear, finishAfterWriter else { return }
            finishAfterWriter = false
            if scope.page == .tickets && stale { finishRecovery() }
        }
    }

    private var recovery: some View {
        let text = draft.recoveryText
        let inWriterSetup = scope.page == .providers
        return VStack(alignment: .leading, spacing: 12) {
            if !inWriterSetup {
                Text("This ticket changed or is unavailable").font(.title2.bold())
                Text(verbatim: draft.project["display_name"].text + " · " + draft.edit.title)
                Text("Copy the text and settings now. Finish later keeps your local edits and returns to the board.")
            }
            if status == .failed || status == .uncertain {
                DesktopFormNotice(model: model, form: draft.form)
            }
            if !inWriterSetup {
                ScrollView {
                    Text(verbatim: text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
                Divider()
            }
            HStack {
                if inWriterSetup {
                    Text("The ticket changed. Save or copy your writer edits below before leaving.")
                        .fixedSize(horizontal: false, vertical: true)
                }
                Button(inWriterSetup ? "Copy ticket" : "Copy") {
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(text, forType: .string)
                    if !copied { model.showError("Couldn’t copy the edits. Select the text and try again.") }
                }.desktopAction(.secondary).disabled(text.isEmpty)
                if copied { Text("Ticket copied").foregroundColor(.secondary) }
                Spacer()
                let finishButton = Button("Finish later") { finishRecovery() }
                if inWriterSetup {
                    finishButton.desktopAction(.secondary)
                        .help("Keep the local ticket draft and return to the board.")
                } else {
                    finishButton.keyboardShortcut(.cancelAction).desktopAction(.primary)
                }
            }
        }
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(draft.edit.title).font(.title2.bold())
                Text(verbatim: draft.project["display_name"].text).foregroundColor(.secondary)
                DesktopHelp("Local drafts", "Edits save on this Mac, even with a blank title. Finish later keeps the draft in this project. Saving to the project removes this local copy. Queueing is a separate choice.")
            }
            if !draft.task.isNull { Text(verbatim: draft.task.ticketName).font(.headline).lineLimit(2) }
            GeometryReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        editorContent(width: proxy.size.width)
                    }.padding(6).frame(maxWidth: .infinity, alignment: .leading)
                }
                .disabled(locked)
            }
            Divider()
            footer
        }
        .onAppear { writingTitle = draft.edit == .create || draft.edit == .fields }
        .task(id: [scope.revision.text, String(reload)]) { await loadReferences() }
    }

    @ViewBuilder private func editorContent(width: CGFloat) -> some View {
        if draft.edit == .create || draft.edit == .fields {
            if width >= 820 {
                HStack(alignment: .top, spacing: 20) {
                    fields.frame(maxWidth: .infinity, alignment: .leading)
                    settings.frame(width: min(width * 0.42, 480), alignment: .leading)
                }
            } else {
                fields
                Divider()
                settings
            }
        } else {
            otherEdits
        }
    }

    @ViewBuilder private var otherEdits: some View {
        switch draft.edit {
        case .workflow:
            TicketWorkflowFields(value: $draft.workflow, execution: scope.execution, folder: scope.project["repository_path"].text)
            if draft.task.retired {
                Text("This preset is retired. Choose TRIP or select a current writer for Single agent.")
            }
            if draft.task["lifecycle"] == "ready" {
                Text("Saving returns this ticket to Drafts. Review its workspace before choosing Queue ticket again.")
            }
            if draft.task.mainCheckout && draft.task["lifecycle"] == "ready" &&
                draft.task["workflow"]["checkout_authorized"] == false {
                Text("Save the current choice to authorize access again from Drafts.")
            }
        case .role(let role): roleFields(role)
        case .addDependency:
            Picker("Depends on", selection: $draft.dependency) {
                Text("Choose a ticket").tag("")
                ForEach(draft.candidates(model.state["tasks"].items), id: \.id) {
                    Text(verbatim: $0.ticketName).tag($0.id)
                }
            }
        case .integration(let id):
            Text(verbatim: "Dependency · " + id)
            TextField("Integrated commit or branch", text: $draft.reference)
            Text("The service checks that the accepted changes are in this project’s history.")
        case .create, .fields: EmptyView()
        }
    }

    @ViewBuilder private var footer: some View {
        let issue = saveIssue
        let queueIssue = draft.ordinaryCreate ? draft.queueIssue(scope.project) : nil
        let blocked = locked || issue != nil || status == .failed || status == .unsaved
        DesktopFormNotice(model: model, form: draft.form)
        if let destination = model.ticketDestination, !locked {
            HStack {
                Button("Save on this Mac and open \(destination.label)") {
                    guard scope.current, model.ticketDestination == destination, !locked,
                          let form = savedDraft(), model.resumeForm(form) != nil else { return }
                    finish(nil)
                    model.navigate(destination)
                }.desktopAction(.primary)
                Button("Keep editing") { model.ticketDestination = nil }
            }
        }
        if !locked, let reason = issue ?? queueIssue {
            HStack {
                Text(verbatim: reason).fixedSize(horizontal: false, vertical: true)
                if !referenceError.isEmpty { Button("Check again") { reload += 1 } }
            }.font(.callout)
        }
        HStack {
            Button("Finish later") { finishLater() }
                .keyboardShortcut(.cancelAction).desktopAction(.secondary)
            Button("Discard…", role: .destructive) {
                if model.discardForm(draft.form) { finish(nil) }
            }.disabled(model.pending?.formID == draft.form.id)
            Spacer()
            if draft.ordinaryCreate {
                Button("Create and queue ticket…") { save(queue: true) }
                    .disabled(blocked || queueIssue != nil)
            }
            if choosingWriter && !needsWriter { writerSetup.desktopAction(.navigation) }
            Button(draft.edit.saveLabel + "…") { save(queue: false) }
                .keyboardShortcut("s").desktopAction(needsWriter ? .secondary : .primary)
                .disabled(blocked)
            if needsWriter { writerSetup.desktopAction(.primary) }
        }
    }

    private var writerSetup: some View {
        Button("Set up a writer") {
            guard scope.current, !locked, model.pending == nil, model.flushForms(),
                  model.formStatus(draft.form) == .saved else { return }
            model.openProviders(.writers)
        }.disabled(locked || model.pending != nil || status == .failed)
    }

    private func parkForWriterTest(revision: String, project: String, test: String) {
        let task = model.state["tasks"].items.first { $0.id == test } ?? .null
        let selection = task["workflow"]
        let admission = scope.execution.admission(profile: selection["profile_revision_id"].text,
                                                  configuration: selection["execution_config_revision_id"].text)
        guard model.page == .providers, model.ticketHasEdits, !locked, !model.readOnly,
              scope.revision.text == revision, model.state["revision"].text == revision,
              project == scope.project.id, project == model.projectID, !test.isEmpty,
              task["project_id"].text == project, task.single, admission["probe_task_id"].text == test else {
            model.showError("This test or draft changed. Check your ticket and the test in Writer profiles.")
            return
        }
        guard model.editedForm == nil, model.pending == nil, !model.busy, model.confirmation == nil else {
            model.showError("Finish your writer changes and check any pending request before opening this test.")
            return
        }
        guard let saved = savedDraft(), model.resumeForm(saved) != nil else { return }
        model.parkedTicket = saved
        finish(nil)
        model.openOverview(.decisions, revision: revision, project: project, task: test)
    }

    private func finishRecovery() {
        let form = draft.form
        guard stale, model.ticketHasEdits, !model.busy, !model.readOnly, model.confirmation == nil,
              model.page == scope.page, model.identity == form.scope.identity,
              model.projectID == form.scope.projectID else {
            model.showError("Check the original project and copy these edits before leaving.")
            return
        }
        if model.page == .providers {
            guard model.returnPage == .tickets else { return }
            model.goBack()
            guard model.page == .tickets else { return }
            // The writer guard unregisters on disappearance, after Back has been approved.
            if model.editedForm != nil {
                finishAfterWriter = true
                return
            }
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
        guard savedDraft() != nil else { return false }
        finish(nil)
        return true
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Title").font(.headline)
            TextField("Title", text: $draft.title).focused($writingTitle)
            Text("Description").font(.headline)
            TextEditor(text: $draft.description).frame(minHeight: 150).border(Color.secondary.opacity(0.35))
                .accessibilityLabel("Description")
            Text("Acceptance checklist · one item per line").font(.headline)
            TextEditor(text: $draft.criteria).frame(minHeight: 110).border(Color.secondary.opacity(0.35))
                .accessibilityLabel("Acceptance checklist, one item per line")
            if !draft.source.isNull {
                DisclosureGroup("Conversation references") {
                    Text(verbatim: draft.source["conversation_id"].text).textSelection(.enabled)
                    if let references { TicketExcerpts(messages: references) }
                    else { Text("Only the link and selected message identifiers are saved locally.") }
                }
            }
        }
    }

    private var settings: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Ticket settings").font(.headline)
            Picker("Priority", selection: $draft.priority) {
                ForEach([-1, 0, 1] as [Int64], id: \.self) { Text(priorityLabel($0)).tag($0) }
                if !(-1...1).contains(draft.priority) { Text(String(draft.priority)).tag(draft.priority) }
            }
            if draft.edit == .create { creation }
            else {
                Text(verbatim: draft.workflow.summary(scope.execution))
                Text("Use Workflow to change roles, checks or workspace separately.")
                if draft.task.single && draft.task["lifecycle"] == "ready" {
                    Text("Saving returns this Single agent ticket to Drafts.")
                }
            }
        }
    }

    @ViewBuilder private var creation: some View {
        TicketWorkflowFields(value: $draft.workflow, execution: scope.execution, folder: scope.project["repository_path"].text)
        if draft.ordinaryCreate {
            DisclosureGroup("TRIP role overrides") {
                ForEach(ticketRoles, id: \.self) { role in
                    let inherited = TicketRole(draft.project["settings"]["roles"][role])
                    VStack(alignment: .leading) {
                        Toggle("Override " + ticketLabel(role), isOn: Binding(
                            get: { draft.roles[role] != nil },
                            set: { draft.roles[role] = $0 ? inherited : nil }
                        ))
                        if draft.roles[role] != nil { roleFields(role) }
                        else { Text("Project default · " + inherited.summary).foregroundColor(.secondary) }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 5)
                }
            }
        } else {
            if draft.workflow.issue(scope.execution) == nil {
                Text("Save a draft first. Review the saved workflow and dependencies before choosing Queue ticket.")
            }
            if !draft.workflow.single { Text("This draft uses project roles. Set ticket overrides after saving.") }
            if !draft.roles.isEmpty {
                Button("Remove role overrides from draft") { draft.roles.removeAll() }
            }
        }
    }

    private func roleFields(_ role: String) -> some View {
        TicketRoleFields(scope: scope, role: role, value: Binding(
            get: { draft.roles[role] ?? TicketRole(.null) },
            set: { draft.roles[role] = $0 }
        ))
    }

    private func loadReferences() async {
        let source = draft.source
        guard !source.isNull, !locked, references == nil, scope.current else { return }
        referenceError = ""
        let selected = source["messages"].items
        var operation: J = ["action": selected.isEmpty ? "detail" : "messages",
                            "project_id": .string(scope.project.id), "conversation_id": source["conversation_id"]]
        if selected.isEmpty { operation["after"] = 0 }
        do {
            let response = try await model.read("/api/operation", body: ["kind": "conversation", "operation": operation])
            try Task.checkCancellation()
            guard scope.current, !locked, draft.source == source else { throw DesktopError.stale }
            let messages = Dictionary(grouping: response["result"]["messages"].items, by: \.id)
            var seen = Set<String>()
            references = try selected.map { item in
                let id = item["message_id"].text
                guard seen.insert(id).inserted, let matches = messages[id], matches.count == 1,
                      let message = matches.first, message["selectable"].flag,
                      message["source"]["conversation_id"] == source["conversation_id"],
                      message["content_hash"] == item["content_hash"] else { throw DesktopError.stale }
                return message
            }
        } catch {
            if !Task.isCancelled {
                referenceError = "The conversation or selected messages could not be verified. Keep this draft and check the source."
            }
        }
    }

    private func save(queue: Bool) {
        guard scope.current, !locked, saveIssue == nil, !queue || draft.queueIssue(scope.project) == nil,
              model.forms(.ticket).contains(where: { $0.id == draft.form.id && $0.fields == draft.localFields }) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let request = draft.request(execution: scope.execution, tasks: model.state["tasks"].items, queue: queue)
        scope.submit(request, form: draft.form) { result in
            finish(result)
        }
    }
}

private struct TicketWorkflowFields: View {
    @Binding var value: TicketWorkflow
    let execution: J
    let folder: String

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Picker("Workflow", selection: $value.single) {
                Text("TRIP").tag(false)
                Text("Single agent").tag(true)
            }.pickerStyle(.segmented)
            Text(value.single ? "One writer works in a saved conversation." : "TRIP uses separate roles for planning, implementation and review.")
            Picker("Workspace", selection: $value.main) {
                Text("Separate copy").tag(false)
                Text("Original folder").tag(true)
            }.pickerStyle(.segmented)
            if value.main {
                Text(verbatim: folder).textSelection(.enabled)
                Label("The writer can change your files, including edits you haven’t committed.", systemImage: "exclamationmark.triangle")
                Text("Some writers require a separate copy. Editing this folder may need a paid check and help from the person running the service.")
                HStack {
                    Button("Switch to separate copy") { value.main = false }
                    DesktopHelp("Original folder", "Queue ticket asks for access to this folder. LLMRelay checks compatibility before asking you to pay for verification. The service operator may need to record proof outside the app. If your folder or writer settings change, you may need to verify again.")
                }
            } else {
                Text("Recommended. The writer edits a separate copy, keeping your original folder unchanged.")
                    .foregroundColor(.secondary)
            }
            if value.single { singleSelection }
        }
    }

    @ViewBuilder private var singleSelection: some View {
        let config = value.configurationRow(execution)
        let missing = value.missingChecks(execution)
        if execution["configurations"].items.isEmpty || execution.writers.isEmpty {
            Text("Choose Set up a writer to open this project’s Writer profiles. Finish later keeps your draft.")
                .foregroundColor(.secondary)
        }
        Picker("Execution configuration", selection: Binding(get: { value.configuration }, set: { id in
            if id != value.configuration {
                value.configuration = id
                value.checks = []
            }
        })) {
            Text("Choose a configuration").tag("")
            if config.isNull && !value.configuration.isEmpty { Text("Unavailable configuration").tag(value.configuration) }
            ForEach(execution["configurations"].items, id: \.id) { row in
                Text(verbatim: "Revision \(row["revision"].number ?? 0) · \(row["approved_at"].localTime)").tag(row.id)
            }
        }
        Picker("Writer profile", selection: $value.profile) {
            Text("Choose a writer").tag("")
            if !value.profile.isEmpty && !execution.writers.contains(where: { $0["current_revision"].id == value.profile }) {
                Text("Unavailable profile revision").tag(value.profile)
            }
            ForEach(execution.writers, id: \.id) { row in
                let revision = row["current_revision"]
                Text(verbatim: row["display_name"].text + " · " + TicketRole(revision).summary).tag(revision.id)
            }
        }
        if !missing.isEmpty {
            Button("Remove unavailable checks") { value.checks.removeAll { missing.contains($0) } }
        }
        if !config["checks"].items.isEmpty {
            Text("Required checks").font(.headline)
            ForEach(config["checks"].items.filter { !$0.id.isEmpty }, id: \.id) { check in
                Toggle(isOn: Binding(get: { value.checks.contains(check.id) }, set: { selected in
                    value.checks.removeAll { $0 == check.id }
                    if selected { value.checks.append(check.id) }
                })) { Text(verbatim: check.checkLabel) }
            }
        }
        if !value.profile.isEmpty && !config.isNull {
            let admission = execution.admission(profile: value.profile, configuration: config.id)
            Text(admission.isNull ? "Verify this writer and configuration after saving." : "Writer verification · " + ticketLabel(admission["state"].text))
        }
    }
}

@MainActor
private struct TicketRoleFields: View {
    let scope: TicketScope
    let role: String
    @Binding var value: TicketRole
    @State private var catalog: J = .null
    @State private var catalogProvider = ""
    @State private var previousSelections: [String: TicketRole] = [:]
    @State private var error = ""

    var body: some View {
        let label = ticketLabel(role)
        let efforts = ["low", "medium", "high", "xhigh", "max", "ultra"]
        let defaults = scope.project["settings"]["roles"].fields.values
        let known = Array(defaults) + scope.task["role_settings"].items.map { $0["config"] }
        let models = known.filter { $0["provider"].text == value.provider }.map { $0["model"].text }
        let suggestions = Set(models + catalog["models"].items.map { $0["slug"].text }).filter { !$0.isEmpty }.sorted()
        VStack(alignment: .leading) {
            HStack {
                Picker("Provider", selection: Binding(get: { value.provider }, set: { provider in
                    guard provider != value.provider else { return }
                    if !value.provider.isEmpty { previousSelections[value.provider] = value }
                    var next = TicketRole(.null)
                    next.provider = provider
                    next.model = recommendedAgentModel(provider) ?? ""
                    next.effort = next.model.isEmpty ? "" : "high"
                    value = previousSelections[provider] ?? next
                })) {
                    Text("Choose").tag("")
                    ForEach(["codex", "claude", "agy"], id: \.self) { Text(ticketLabel($0)).tag($0) }
                }.accessibilityLabel(label + " provider")
                Picker("Effort", selection: $value.effort) {
                    if !efforts.contains(value.effort) { Text(value.effort.isEmpty ? "Choose" : value.effort).tag(value.effort) }
                    ForEach(efforts, id: \.self) { Text($0).tag($0) }
                }.accessibilityLabel(label + " effort")
            }
            TextField("Exact model", text: $value.model).accessibilityLabel(label + " exact model")
            HStack {
                Button(catalogProvider.isEmpty ? "Load local models" : "Loading…") {
                    catalogProvider = value.provider
                }.disabled(value.provider.isEmpty || !catalogProvider.isEmpty)
                if !suggestions.isEmpty {
                    Menu("Suggestions") {
                        ForEach(suggestions, id: \.self) { model in
                            Button(model) { value.model = model }
                        }
                    }.fixedSize().accessibilityLabel(label + " model suggestions")
                }
            }
            if !error.isEmpty { Text(verbatim: error).foregroundColor(.secondary) }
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
                guard scope.current, provider == value.provider else { throw DesktopError.stale }
                let response = try await scope.model.read(desktopPath("/api/model-catalog", ["provider": provider]))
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
    let scope: TicketScope
    let edit: (TicketEdit) -> Void
    @State private var tab = "Details"

    private var task: J { scope.task }
    private var model: DesktopModel { scope.model }

    private var status: String {
        if task["archived"].flag { return "Archived" }
        if task["lifecycle"] == "backlog" { return "Draft" }
        if task["lifecycle"] == "ready" { return "Queued" }
        return model.workspaceIndex.tickets.first { $0.id == task.id }?.status ?? ticketLabel(task["lifecycle"].text)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(verbatim: task["title"].text).font(.title3.bold()).textSelection(.enabled)
                .lineLimit(3).help(Text(verbatim: task["title"].text))
            HStack {
                Text(verbatim: "\(status) · \(task.single ? "Single agent" : "TRIP")")
                Spacer()
                if task.editable {
                    Button("Edit ticket") { edit(.fields) }.disabled(!task.completeFields)
                }
                Button("Decisions") { scope.open(.decisions) }.help("Review approvals, controls and recovery")
                Menu("More") {
                    Button("Sessions and permissions") { scope.open(.sessions) }
                    Button("History and activity") { scope.open(.history) }
                    Button("Ticket knowledge and recipes") { scope.open(.automation) }
                    Button("Conversations") { scope.open(.conversations) }
                }.fixedSize()
            }
            Picker("Ticket sections", selection: $tab) {
                ForEach(["Details", "Workflow", "Dependencies", "Reports", "Sources"], id: \.self) {
                    Text($0).tag($0)
                }
            }.pickerStyle(.segmented).labelsHidden()
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    switch tab {
                    case "Workflow":
                        workflow
                    case "Dependencies":
                        dependencies
                    case "Reports":
                        TicketRead(scope: scope, kind: .reports).id(scope.revision.text)
                    case "Sources":
                        TicketRead(scope: scope, kind: .sources).id(scope.revision.text)
                    default:
                        overview
                    }
                }.padding(3).frame(maxWidth: .infinity, alignment: .leading)
            }.id(tab)
        }
        .padding(.leading, 10)
        .onAppear { followTarget(scope.target) }
        .onChange(of: scope.target) { followTarget($0) }
    }

    private func followTarget(_ target: J) {
        if target["kind"] == "role_settings" && target["task_id"].text == task.id { tab = "Workflow" }
        if target["kind"] == "task" && target["task_id"].text == task.id { tab = "Details" }
    }

    @ViewBuilder private var overview: some View {
        let run = task["workflow"]["run"]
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
        if items.isEmpty && task["attention"] == "paused" && !task["active_attempt"].id.isEmpty {
            Text("This run is paused. Review Continue in Decisions to start it without changing automatic start.")
            Button("Review run") { scope.open(.decisions) }.desktopAction(.primary)
        } else if items.isEmpty && !task.editable && !task.finished && task["attention"] != "none" {
            Button("Review next steps in Decisions") { scope.open(.decisions) }.desktopAction(.navigation)
        }
        if !task.finished {
            TicketCheckout(scope: scope, tab: $tab, edit: edit)
        }
        DisclosureGroup("Ticket details") {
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
        order
        lifecycle
    }

    @ViewBuilder private var taskContent: some View {
        Text("Description").font(.headline)
        Text(verbatim: task["description"].text.isEmpty ? "No description." : task["description"].text).textSelection(.enabled)
        Text("Acceptance checklist").font(.headline)
        let criteria = task["acceptance_criteria"].items
        if criteria.isEmpty { Text("No criteria recorded.").foregroundColor(.secondary) }
        ForEach(criteria.indices, id: \.self) { index in
            Text(verbatim: "\(index + 1). " + criteria[index].text).textSelection(.enabled)
        }
        if !task["recipe_provenance"].isNull {
            let recipe = task["recipe_provenance"]
            Text(verbatim: "Recipe · \(recipe["recipe_name"].text) · revision \(recipe["recipe_revision"].number ?? 0)")
        }
        Button("Review ticket knowledge in Automation") { scope.open(.automation) }.desktopAction(.navigation)
        Text("Dependencies · \(task["dependencies"].items.count)").foregroundColor(.secondary)
    }

    @ViewBuilder private var order: some View {
        let order = task["manual_order"].number ?? 0
        HStack {
            Text("Priority · " + priorityLabel(task["priority"].number ?? 0))
            Text(verbatim: "Order · \(order)").foregroundColor(.secondary)
            DesktopHelp("Queue order", "Higher priority comes first. Within a priority, smaller numbers go first. The oldest ticket goes first in a tie.")
        }
        if task.editable && task.completeFields {
            if task.single && task["lifecycle"] == "ready" {
                Text("Changing order returns this ticket to Drafts.")
            }
            HStack {
                Button("Move earlier…") { move(-1) }.disabled(order == Int64.min)
                Button("Move later…") { move(1) }.disabled(order == Int64.max)
            }
        }
    }

    private func move(_ amount: Int64) {
        guard let current = task["manual_order"].number, task.editable else { return }
        let (order, overflow) = current.addingReportingOverflow(amount)
        guard !overflow else { return }
        var command = task.taskCommand("update_task", task.taskFields)
        command["manual_order"] = .int(order)
        let warning = task.single && task["lifecycle"] == "ready" ? " This returns the queued ticket to Drafts." : ""
        scope.submit(TicketRequest(command, amount < 0 ? "Move earlier" : "Move later",
                                   "Change manual order from \(current) to \(order) within this priority." + warning))
    }

    @ViewBuilder private var lifecycle: some View {
        if task["archived"].flag {
            Button("Restore to board…") {
                scope.submit(TicketRequest(task.taskCommand("restore"), "Restore to board", "Show this ticket on the board again. This does not start a run."))
            }
        } else {
            HStack {
                Button("Archive ticket…") {
                    scope.submit(TicketRequest(task.taskCommand("archive"), "Archive ticket", "Hide this ticket until restored from Archive."))
                }.disabled(!task["can_archive"].flag)
                if task["lifecycle"] == "backlog" {
                    Button("Delete draft…", role: .destructive) {
                        scope.submit(TicketRequest(task.taskCommand("delete_draft_task"), "Delete draft permanently",
                            "Permanently delete this project draft, role choices and dependencies. You cannot restore it. Local edits will no longer resume."))
                    }.desktopAction(.destructive).disabled(!task["draft_deletion"]["allowed"].flag)
                }
            }
            if !task["can_archive"].flag {
                Text("You can archive completed tickets and drafts that never started.").font(.callout)
            } else {
                Text("Archiving hides the ticket. Restore it from Archive.").font(.callout)
            }
            if task["lifecycle"] == "backlog" && !task["draft_deletion"]["allowed"].flag {
                if model.state["tasks"].items.contains(where: { row in
                    row["project_id"] == task["project_id"] && row["dependencies"].items.contains { $0["task_id"].text == task.id }
                }) {
                    Text("Other tickets depend on this draft. Remove those links before deleting it.")
                    Button("Review dependencies") { tab = "Dependencies" }.desktopAction(.navigation)
                } else {
                    Text("You can’t delete this draft. Keep its history or archive it when available.")
                }
                if !task["draft_deletion"]["reason"].text.isEmpty {
                    DisclosureGroup("Deletion details") {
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
            Text("The requested role revision is no longer current. Review the latest workflow separately.")
            Button("Show current workflow") { scope.open(.tickets) }
        } else {
            HStack {
                Text(task.mainCheckout ? "Original folder" : "Separate copy").font(.headline)
                Spacer()
                if task.editable {
                    Button("Change workflow or workspace") { edit(.workflow) }.disabled(scope.execution.isNull)
                }
            }
            if !workflow["admission_reason"].text.isEmpty {
                DisclosureGroup("Workflow details") {
                    Text(verbatim: workflow["admission_reason"].text).textSelection(.enabled)
                }
            }
            if task.single {
                TicketWriter(scope: scope)
            } else {
                TicketRoles(scope: scope, edit: edit)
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
            if row["verified_at"].isNull { Text("Waiting for integration.") }
            else { Text(verbatim: "Verified · \(row["integration_ref"].text) · \(row["verified_at"].localTime)").textSelection(.enabled) }
            if task.editable && !id.isEmpty {
                HStack {
                    if row["verified_at"].isNull { Button("Record integration") { edit(.integration(id)) } }
                    Button("Remove dependency…") {
                        let command = task.taskCommand("remove_dependency", ["depends_on_task_id": .string(id)])
                        scope.submit(TicketRequest(command, "Remove dependency", "Allow this ticket to proceed without waiting for \(name)."))
                    }
                }
            }
            Divider()
        }
        if task.editable { Button("Add dependency") { edit(.addDependency) } }
        else { Text("Only tickets that are on the board and haven’t started can change dependencies.").foregroundColor(.secondary) }
        let dependent = all.filter { row in row["dependencies"].items.contains { $0["task_id"].text == task.id } }
        if !dependent.isEmpty {
            Text("Required by").font(.headline)
            ForEach(dependent, id: \.id) { row in taskLink(row) }
        }
    }

    private func taskLink(_ row: J) -> some View {
        Button(row.ticketName) {
            guard scope.current, model.state["tasks"].items.contains(row) else { model.showError(DesktopError.stale.localizedDescription); return }
            model.taskID = row.id
        }.buttonStyle(.link)
    }
}

@MainActor
private struct TicketCheckout: View {
    let scope: TicketScope
    @Binding var tab: String
    let edit: (TicketEdit) -> Void
    @State private var consent: J = .null
    @State private var inspectingCheckout = false
    @State private var role = "implementer"

    private var task: J { scope.task }
    private var workflow: J { task["workflow"] }
    private var checkout: J { workflow["checkout_scope"] }
    private var consentKey: J { ["version": task["version"], "checkout": checkout] }
    private var scopeValid: Bool {
        task.workspaceCurrent && checkout["task_id"].text == task.id && checkout["project_id"].text == scope.project.id &&
            checkout["workspace_mode"] == "main_checkout" && checkout["selection_revision"] == workflow["selection_revision"] &&
            checkout["repository_identity"] == scope.project["repository_identity"] &&
            checkout["checkout_root"].text.hasPrefix("/") && checkout["checkout_root"] != "/" &&
            ["scope_hash", "selection_hash", "configuration_hash", "writer_policy_hash", "repository_identity"].allSatisfy {
                !checkout[$0].text.isEmpty
            }
    }

    private var queueIssue: String? {
        if scope.model.pending != nil { return "Check the saved request before queueing." }
        let state = scope.queueState
        guard state.canQueue else { return state.progress.message }
        if task.mainCheckout && (!scopeValid || consentKey != consent) {
            return "Review and allow access to this folder before queueing."
        }
        return nil
    }

    private var canPrepare: Bool {
        scope.queueState.canPrepare && (!task.mainCheckout || scopeValid) && scope.model.pending == nil
    }

    private var prepareLabel: String {
        DecisionContext(scope.model, page: .tickets).queuedWriterTest ? "Prepare this test only" : "Prepare this ticket only"
    }

    @ViewBuilder private func remedy(_ action: TicketQueueState.Remedy) -> some View {
        switch action {
        case .project:
            Button(scope.queueState.projectAction) {
                scope.model.openOverview(.projects, revision: scope.revision.text, project: scope.project.id, task: task.id)
            }
        case .workflow:
            Button("Review workflow") { tab = "Workflow" }
        case .content:
            Button("Edit ticket") { edit(.fields) }.disabled(!task.completeFields || !task.editable)
        case .dependencies:
            Button("Review dependencies") { tab = "Dependencies" }
        case .knowledge:
            Button("Open Automation") { scope.open(.automation) }
        case .conversations:
            Button("Open Conversations") { scope.open(.conversations) }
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
        if task["lifecycle"] == "backlog" {
            if let issue = queueIssue {
                Text(verbatim: issue)
            } else {
                Text(scope.project["queue_paused"].flag
                     ? "Eligible to queue. Automatic start is off."
                     : "Eligible to queue. A run may start immediately and use provider quota.")
            }
            HStack {
                if let action = progress.remedy {
                    remedy(action).desktopAction(.primary)
                }
                Button("Queue ticket") { queue() }
                    .desktopAction(progress.remedy == nil ? .primary : .secondary)
                    .disabled(queueIssue != nil)
            }
        } else {
            Text(verbatim: progress.message)
            if let action = progress.remedy {
                remedy(action).desktopAction(.primary)
            } else if state.canPrepare {
                Text("Prepare this ticket’s workspace, then choose Continue in Decisions. Automatic start stays off.")
                Button(prepareLabel + "…") { prepare() }
                    .desktopAction(.primary).disabled(!canPrepare)
                if scope.model.pending != nil { Text("Check the saved request first.") }
            }
        }
        if !reason.isEmpty {
            DisclosureGroup("Technical details") { Text(verbatim: reason).textSelection(.enabled) }
        }
    }

    private func prepare() {
        guard scope.current, canPrepare else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let command = task.taskCommand("control", ["action": "run_next"])
        let folder = task.mainCheckout ? "Use the authorized folder \(checkout["checkout_root"].text)." : "Create a separate copy."
        let detail = "\(folder) Prepare only this ticket, then pause. Automatic start stays off. Choose Continue in Decisions to run the agent and use provider quota."
        scope.submit(TicketRequest(command, prepareLabel, detail))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(task.workspaceCurrent ? (task.mainCheckout ? "Original folder" : "Separate copy") : "Workspace unavailable").font(.headline)
            if task.mainCheckout {
                if scopeValid {
                    Text(verbatim: checkout["checkout_root"].text).textSelection(.enabled)
                    Text("The writer can edit files and uncommitted work here. Cancelling leaves changes in place. Accepting won’t commit or merge them.")
                    Text("This folder may require a paid check and proof recorded outside the app.")
                    if task.editable {
                        Button("Review separate copy option") { edit(.workflow) }.disabled(scope.execution.isNull)
                    }
                    if task["lifecycle"] == "backlog" {
                        Toggle("Allow the writer to edit this folder when I choose Queue ticket", isOn: Binding(
                            get: { consent == consentKey }, set: { consent = $0 ? consentKey : .null }
                        ))
                    }
                } else { Text("Can’t verify the original folder. Check the project path and writer settings, then refresh.") }
                if !workflow["checkout_authorization_reason"].text.isEmpty {
                    DisclosureGroup("Access details") {
                        Text(verbatim: workflow["checkout_authorization_reason"].text).textSelection(.enabled)
                    }
                }
                if workflow["checkout_authorized"].flag && scopeValid {
                    Text("You’ve allowed access for this folder and writer policy.").font(.callout)
                } else if task["lifecycle"] == "ready" {
                    Text("In Workflow, save the workspace choice to return this ticket to Drafts for authorization.")
                }
                if !task.retired && (task["lifecycle"] == "ready" || task["lifecycle"] == "in_progress") {
                    verification
                }
            }
            if task["lifecycle"] == "backlog" || task["lifecycle"] == "ready" { queueActions }
        }
        .onChange(of: consentKey) { _ in consent = .null }
    }

    private func queue() {
        guard queueIssue == nil else { scope.model.showError(DesktopError.stale.localizedDescription); return }
        var command = task.taskCommand("make_ready")
        var detail = scope.project["queue_paused"].flag
            ? "Automatic start is off for this project. This ticket will wait in the queue."
            : "This ticket may start immediately and use provider quota. Review approvals and control the run in Decisions."
        if task.mainCheckout {
            command["checkout_authorization"] = ["scope_hash": checkout["scope_hash"]]
            let writer = task.single ? workflow["selected_profile_revision"] : task.setting("implementer")["config"]
            detail += "\n\nFor this ticket and writer policy, allow edits in \(checkout["checkout_root"].text), including uncommitted work. Cancelling leaves edits in place.\n\(TicketRole(writer).summary)"
        }
        scope.submit(TicketRequest(command, "Queue ticket", detail), success: { _ in consent = .null })
    }

    private var verification: some View {
        let attempt = task["active_attempt"].id
        let selectedRole = role
        let controls = scope.model.state["controls"].items.filter {
            $0["kind"] == "main_checkout_verify" &&
                ($0["payload"]["task_id"].text == task.id || (!attempt.isEmpty && $0["attempt_id"].text == attempt)) &&
                (attempt.isEmpty || $0["attempt_id"].isNull || $0["attempt_id"].text == attempt)
        }
        let pending = controls.first {
            !["finished", "cancelled", "rejected", "failed", "expired", "superseded"].contains($0["state"].text)
        }
        let active = scope.model.state["active_sessions"].items.contains { row in
            !attempt.isEmpty && row["task_id"].text == task.id && row["attempt_id"].text == attempt &&
                row["status"] != "launch_failed" && !(row["status"] == "exited" &&
                    (row["process_group_quiescent"].flag || row["process_group_quiescent"] == 1))
        }
        let profile = workflow["selected_profile_revision"]
        let config = TicketRole(task.single ? profile : task.setting(selectedRole)["config"])
        let valid = config.complete && (!task.single || (!profile.id.isEmpty && profile.id == workflow["profile_revision_id"].text))
        return VStack(alignment: .leading, spacing: 6) {
            if !task.single {
                Picker("Role to verify", selection: $role) {
                    ForEach(ticketRoles, id: \.self) { Text(ticketLabel($0)).tag($0) }
                }.disabled(pending != nil || inspectingCheckout)
            }
            Text(verbatim: config.summary)
            if let status = pending ?? controls.last {
                Text(verbatim: "Verification · \(ticketLabel(status["payload"]["actor"].text)) · \(ticketLabel(status["state"].text))")
                if status["state"] == "awaiting_native_evidence" {
                    Text("Ask the person running the service to record the result outside the app. Don’t repeat the paid check.")
                }
            }
            if active { Text("Wait for current sessions to stop before verifying another role.") }
            Button(inspectingCheckout ? "Checking CLI…" : "Verify original folder access") {
                inspectingCheckout = true
            }.disabled(inspectingCheckout || !scopeValid || !workflow["checkout_authorized"].flag || !valid || active || pending != nil)
            .task(id: inspectingCheckout) {
                guard inspectingCheckout else { return }
                defer { inspectingCheckout = false }
                do {
                    let (installation, check) = try await inspectSelection(config.config, model: scope.model)
                    guard selectedRole == role else { return }
                    guard scope.current else { throw DesktopError.stale }
                    if let issue = try mainCheckoutIssue(installation, check: check, single: task.single) {
                        scope.model.showError("Can’t verify access to the original folder. " + issue)
                        return
                    }
                    var command = task.taskCommand("verify_main_checkout")
                    if !task.single { command["role"] = .string(selectedRole) }
                    let actor = task.single ? "Single agent" : ticketLabel(selectedRole)
                    let detail = "\(actor) · \(config.summary)\n\(checkout["checkout_root"].text)\n\nRun a check in this folder. It can use paid model calls and create files. The person running the service may need to record proof outside the app before the writer can start."
                    scope.submit(TicketRequest(command, "Verify original folder access", detail, route: .workflow))
                } catch {
                    guard !Task.isCancelled, scope.identity == scope.model.identity,
                          scope.model.page == .tickets, scope.model.taskID == task.id else { return }
                    scope.model.showError("Could not verify CLI compatibility. " + error.localizedDescription)
                }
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
    @State private var checkingWriter = false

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
                Text("This preset is retired. Historical runs cannot resume.")
            }
            if let writer {
                Text(verbatim: writer["display_name"].text + " · " + TicketRole(writer["current_revision"]).summary).font(.headline)
            } else if workflow["selected_profile_revision"].id == profile {
                Text(verbatim: "Earlier writer revision · " + TicketRole(workflow["selected_profile_revision"]).summary)
            } else { Text("The selected profile is unavailable.") }
            if let configuration {
                Text("Execution configuration · revision \(configuration["revision"].number ?? 0)")
            }
            Text("Required checks · \(checks.count)")
            ForEach(checks.indices, id: \.self) { index in
                let check = configuration?["checks"].items.first { $0.id == checks[index].text }
                Text(verbatim: check?.checkLabel ?? "Unavailable check · " + checks[index].text)
            }
            Text("Ticket eligibility · " + ticketLabel(workflow["admission_state"].text))
            if !scope.task.finished && !scope.task.retired && !profile.isEmpty && !config.isEmpty {
                admission(profile: profile, config: config, writer: writer?["current_revision"] ?? workflow["selected_profile_revision"])
                if !run["attempt_id"].isNull {
                    Text("After a CLI update, review the writer in Providers. Replacing its verification may require a new ticket. This run keeps its history.")
                }
            }
            Button("Manage writer profiles and configurations") {
                guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                scope.model.openProviders(.writers)
            }.desktopAction(.navigation)
        }
    }

    @ViewBuilder private func admission(profile: String, config: String, writer: J) -> some View {
        let admission = scope.execution.admission(profile: profile, configuration: config)
        let probe = scope.model.state["tasks"].items.first { task in
            let workflow = task["workflow"]
            let run = workflow["run"]
            return task.id == admission["probe_task_id"].text && task["project_id"].text == scope.project.id &&
                task.single && workflow["preset"] == "single_agent" && workflow["workspace_mode"] == "isolated_worktree" &&
                workflow["profile_revision_id"].text == profile && workflow["execution_config_revision_id"].text == config &&
                (run.isNull || (run["probe_admission_id"] == admission["id"] &&
                    run["profile_revision_id"].text == profile && run["execution_config_revision_id"].text == config))
        }
        let run = probe?["workflow"]["run"] ?? .null
        let binding = "Profile \(profile)\nConfiguration \(config)"
        Divider()
        Text("Writer verification · " + (admission.isNull ? "Not prepared" : ticketLabel(admission["state"].text))).font(.headline)
        if !admission["state_reason"].text.isEmpty {
            DisclosureGroup("Verification details") {
                Text(verbatim: admission["state_reason"].text).textSelection(.enabled)
            }
        }
        if admission.isNull || admission["state"] == "invalidated" {
            Button("Prepare verification…") {
                let command: J = ["kind": "prepare_profile_admission", "project_id": .string(scope.project.id),
                                  "profile_revision_id": .string(profile), "execution_config_revision_id": .string(config)]
                scope.submit(TicketRequest(command, "Prepare verification", "Record this writer and configuration without a model call.\n" + binding, route: .workflow))
            }
        } else if admission["state"] == "pending" && !admission.id.isEmpty {
            if let probe {
                Text(verbatim: "Writer test · " + probe["title"].text)
                Text(verbatim: writerTestStatus(probe, project: scope.project, decisions: scope.model.state["decisions"].items))
                Button("Open test in Decisions") {
                    scope.model.openOverview(.decisions, revision: scope.revision.text, project: scope.project.id, task: probe.id)
                }.desktopAction(.navigation)
                DisclosureGroup("Run details") {
                    Text(verbatim: "\(probe.id)\n\(run["stage_reason"].text)").textSelection(.enabled)
                }
            }
            if let probe, probe["lifecycle"] == "done" && run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty {
                Button("Activate verification…") {
                    preflightWriterActivation(scope.model, admission: admission, task: probe, writer: writer) {
                        let command: J = ["kind": "activate_profile_admission", "project_id": .string(scope.project.id),
                                          "admission_id": .string(admission.id)]
                        scope.submit(TicketRequest(command, "Activate verification",
                            "Replace the previous verification for this writer and configuration. Runs tied to the old verification may require a new ticket.\n" + binding, route: .workflow))
                    }
                }
            } else if admission["probe_task_id"].isNull || probe?.finished == true {
                let selection = TicketRole(writer)
                Text("A writer test uses provider quota in a separate copy. Activation is a separate choice.")
                Button(checkingWriter ? "Checking writer version…" : "Review verification run…") {
                    checkingWriter = true
                }
                .disabled(checkingWriter || writer.id != profile || !selection.complete ||
                          !admission["probe_available"].flag || admission.fields["probe_unavailable_reason"] != J.null)
                .task(id: checkingWriter) {
                    guard checkingWriter else { return }
                    defer { checkingWriter = false }
                    do {
                        let result = try await inspectWriterProbe(selection.config, model: scope.model)
                        try Task.checkCancellation()
                        guard scope.current, TicketScope(scope.model).execution == scope.execution else { throw DesktopError.stale }
                        if let issue = result.issue {
                            scope.model.showError("Verification unavailable. " + issue)
                            return
                        }
                        let command: J = ["kind": "probe_profile_admission", "project_id": .string(scope.project.id),
                                          "admission_id": .string(admission.id)]
                        scope.submit(TicketRequest(command, "Queue verification run",
                            "Queue a writer test in a separate copy. This can use paid model calls. Activation remains separate.\nInstalled version \(result.version)\n" + binding, route: .workflow))
                    } catch {
                        guard !Task.isCancelled, scope.identity == scope.model.identity,
                              scope.model.page == .tickets, scope.model.taskID == scope.task.id else { return }
                        scope.model.showError("Could not verify the installed writer. " + error.localizedDescription)
                    }
                }
                if !admission["probe_unavailable_reason"].text.isEmpty { Text(verbatim: admission["probe_unavailable_reason"].text) }
            } else if probe == nil {
                Text("The earlier verification run could not be matched to this project. Refresh and review this writer in Providers.")
            }
        }
    }
}

@MainActor
private struct TicketRoles: View {
    let scope: TicketScope
    let edit: (TicketEdit) -> Void
    @State private var preparing = false

    var body: some View {
        let task = scope.task
        let defaults = scope.project["settings"]["roles"]
        let complete = ticketRoles.allSatisfy { TicketRole(defaults[$0]).complete }
        let focused = scope.target["kind"] == "role_settings"
        VStack(alignment: .leading, spacing: 10) {
            if task.editable {
                Button("Use project defaults") {
                    var command = task.taskCommand("update_task", task.taskFields)
                    var choices: J = [:]
                    var detail = "Replace all six role choices for this ticket. Verification and activation remain separate."
                    for role in ticketRoles {
                        choices[role] = defaults[role]
                        detail += "\n\(ticketLabel(role)) · \(TicketRole(defaults[role]).summary)"
                    }
                    command["role_overrides"] = choices
                    scope.submit(TicketRequest(command, "Use project defaults", detail))
                }.disabled(!complete || !task.completeFields)
                if !complete { Text("Complete the six role choices in Projects to use the defaults.") }
            }
            if !task.finished {
                Text("After a CLI update, check role preparation. Verify only the roles that need it. A running session keeps its current settings until a safe change.")
                if !focused { Toggle("Show role preparation and verification", isOn: $preparing) }
            }
            if !task.finished && (preparing || focused) {
                TicketRead(scope: scope, kind: .preparations, edit: edit).id(scope.revision.text)
            } else {
                TicketRoleRows(scope: scope, preparations: .null, edit: edit)
            }
            Button("Open Sessions for output and role changes") { scope.open(.sessions) }
        }
    }
}

@MainActor
private struct TicketRoleRows: View {
    let scope: TicketScope
    let preparations: J
    let edit: (TicketEdit) -> Void

    var body: some View {
        let focused = scope.target["role"].text
        let roles = ticketRoles.contains(focused) ? [focused] + ticketRoles.filter { $0 != focused } : ticketRoles
        ForEach(roles, id: \.self) { role in
            let task = scope.task
            let requested = task.setting(role)
            let effective = task.setting(role, effective: true)
            let config = TicketRole(requested["config"])
            let prepared = preparations.items.first { $0["role"].text == role }
            Divider()
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text(ticketLabel(role)).font(.headline)
                    if role == focused { Text("Requested revision").foregroundColor(.secondary) }
                    Spacer()
                    if task.canEditRoles { Button("Edit") { edit(.role(role)) }.accessibilityLabel("Edit " + ticketLabel(role)) }
                }
                if let revision = requested["revision"].number {
                    Text(verbatim: "Requested \(revision) · \(config.summary)")
                } else {
                    Text("Project default · " + TicketRole(scope.project["settings"]["roles"][role]).summary)
                }
                if let revision = effective["revision"].number {
                    Text(verbatim: "Effective \(revision) · \(TicketRole(effective["config"]).summary)").foregroundColor(.secondary)
                }
                if let prepared, config.complete {
                    TicketVerification(scope: scope, preparation: prepared)
                } else if !preparations.isNull && !requested.isNull {
                    Text("No current verification for this revision. Refresh and review the role.")
                }
            }
        }
    }
}

@MainActor
private struct TicketVerification: View {
    let scope: TicketScope
    let preparation: J
    @State private var checkingGroup = false

    private var role: String { preparation["role"].text }
    private var revision: J { preparation["requested_revision"] }
    private var projectDefault: Bool { preparation["task_profile_source"] == "project_default" }
    private var admission: J { preparation["runtime_admission"] }
    private var observedVersion: String { preparation["compatibility"]["observed_version"].text }
    private var effectiveSession: J? {
        let generation = scope.task.setting(role, effective: true)["effective_generation_id"].text
        guard !generation.isEmpty, !scope.task["active_attempt"].id.isEmpty else { return nil }
        return scope.model.state["active_sessions"].items.first {
            $0["task_id"] == scope.task["id"] && $0["attempt_id"] == scope.task["active_attempt"]["id"] &&
                $0["role"].text == role && $0["role_generation_id"].text == generation &&
                $0["provider"] == preparation["config"]["provider"] && $0["validation_cell"].isNull
        }
    }
    private var summary: String {
        let source = projectDefault ? "project default" : "ticket override"
        let version = observedVersion.isEmpty ? "" : "\nCLI at preparation · \(observedVersion)"
        return "\(ticketLabel(role)) · \(source) · revision \(revision.number ?? 0)\n\(TicketRole(preparation["config"]).summary)" + version
    }
    private var proof: Bool {
        let key = preparation["capability_key"]
        return preparation["status"] == "supported" && preparation["exact_runtime_authority"].flag &&
            preparation["qualification_contract"] == "functional-v2" && !key.text.isEmpty &&
            scope.model.state["capabilities"].items.contains {
                $0["provider"] == preparation["config"]["provider"] && $0["role"].text == role &&
                    $0["mode"] == "interactive_pty" && $0["status"] == "supported" &&
                    $0["proof"]["qualification_contract"] == "functional-v2" && $0["config_hash"] == key
            }
    }
    private var stopping: Bool {
        let generation = scope.task.setting(role, effective: true)["effective_generation_id"].text
        return !generation.isEmpty && scope.model.state["active_sessions"].items.contains { row in
            guard row["role_generation_id"].text == generation else { return false }
            if row["generation_status"] == "stopping" { return true }
            guard row["status"] == "exited" else { return false }
            return row["generation_status"] != "exited" ||
                !(row["process_group_quiescent"].flag || row["process_group_quiescent"] == 1) ||
                !(row["has_newer_generation"] == false || row["has_newer_generation"] == 0)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !observedVersion.isEmpty {
                Text(verbatim: "CLI at preparation · " + observedVersion)
                if let session = effectiveSession, !session["launch"]["executable_version"].text.isEmpty,
                   session["launch"]["executable_version"].text != observedVersion {
                    versionChange(session)
                }
            }
            if proof && projectDefault {
                Text("Project default · verified")
            } else if proof && preparation["task_profile_source"] == "task_override" {
                if preparation["task_profile_activated"].flag {
                    Text("Verified and active for this ticket")
                } else {
                    Button("Activate ticket profile…") {
                        let command = scope.task.taskCommand("activate_task_profile", [
                            "role": .string(role), "settings_revision": revision
                        ])
                        scope.submit(TicketRequest(command, "Activate ticket profile",
                            "\(summary)\nUse this verified setting for this ticket only. Activation does not replace a running session."))
                    }
                }
            } else if preparation["status"] == "unverified" && preparation["compatibility"]["status"] == "matched" &&
                (projectDefault || preparation["task_profile_source"] == "task_override") {
                Text(projectDefault ? "Verify this project default for the current CLI." : "Verify this override, then activate it for this ticket.")
                runtime
            } else {
                Text("Verification is unavailable. Check CLI compatibility in Providers or edit this role to choose a supported profile.")
                if !preparation["compatibility"]["message"].text.isEmpty {
                    Text(verbatim: preparation["compatibility"]["message"].text)
                }
                Button("Check providers") { scope.open(.providers) }
            }
            DisclosureGroup("Verification details") {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(["reason", "exact_runtime_reason", "task_profile_reason"], id: \.self) { key in
                        if !preparation[key].text.isEmpty { Text(verbatim: preparation[key].text) }
                    }
                    if !preparation["compatibility"]["message"].text.isEmpty {
                        Text(verbatim: preparation["compatibility"]["message"].text)
                    }
                    if !admission["failure_reason"].text.isEmpty { Text(verbatim: admission["failure_reason"].text) }
                }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }.font(.callout)
        }
    }

    @ViewBuilder private func versionChange(_ session: J) -> some View {
        Text(verbatim: "CLI changed since this session started with " + session["launch"]["executable_version"].text + ".")
            .foregroundColor(.orange)
        Text("Verification applies to new launches. It does not upgrade the existing session or guarantee it can resume.")
        if role == "manager" || ["implementer", "plan_reviewer", "code_reviewer", "final_verifier"].contains(role) {
            if revision == session["config_revision"] && scope.task.canEditRoles {
                Text("For a replacement, use Edit and save a new role revision first. You can keep the same model and effort.")
            }
            if role == "manager" {
                Text("After verification and any required activation, use Change manager at safe boundary in Decisions when offered.")
                Button("Review manager controls") { scope.open(.decisions) }
            } else {
                Text("After verification and any required activation, check replacement eligibility in Sessions. Use a verified checkpoint and handoff when offered.")
            }
        } else {
            Text("Check Decisions for ways to continue. Keep this ticket and its recorded work.")
        }
        Button("Review this session") {
            scope.openSession(session)
        }
    }

    private var recordedAdmission: J {
        let setups = scope.model.state["trip_setups"].items.filter { $0["project_id"].text == scope.project.id }
        let row = setups.lazy.flatMap { $0["runtime_admissions"].items }.first { $0.id == admission.id } ?? .null
        let probe = row["probes"].items.first { $0["role"].text == role } ?? .null
        guard !row.id.isEmpty, row["project_id"].text == scope.project.id,
              row["task_id"] == (projectDefault ? J.null : .string(scope.task.id)),
              row["scope_hash"] == admission["scope_hash"], !row["scope_hash"].text.isEmpty,
              row["state"] == admission["state"], row["fresh_call_count"] == admission["fresh_call_count"],
              probe["state"] == admission["probe_state"], probe["session_id"] == admission["session_id"],
              probe["capability_key"] == preparation["capability_key"], !probe["capability_key"].text.isEmpty,
              projectDefault || probe["settings_revision"] == revision else { return .null }
        return row
    }

    @ViewBuilder private var runtime: some View {
        let state = admission["probe_state"].text
        let recorded = recordedAdmission
        if stopping {
            Text("Wait for the previous session to stop before verifying this role.")
        } else if admission.isNull || ["failed", "stale"].contains(state) || ["failed", "stale"].contains(admission["state"].text) {
            Button(admission.isNull ? "Prepare verification" : "Prepare a new verification") {
                var command: J = ["kind": "trip", "action": "prepare_runtime_admission",
                                  "project_id": .string(scope.project.id), "role": .string(role),
                                  "expected_version": projectDefault ? scope.project["version"] : scope.task["version"]]
                if !projectDefault {
                    command["task_id"] = .string(scope.task.id)
                    command["settings_revision"] = revision
                }
                scope.submit(TicketRequest(command, "Prepare verification", summary + "\nPrepare a functional check. No model call starts yet."))
            }
        } else if recorded.isNull {
            Text("The recorded verification does not match this request. Refresh and check Projects.")
        } else {
            Text("Verification · " + ticketLabel(state))
            if admission["state"] == "pending_approval", let count = recorded["fresh_call_count"].number, count > 0 {
                let profiles = recorded["probes"].items.map {
                    ticketLabel($0["role"].text) + " · " + TicketRole($0["profile"]).summary + " · " + $0["executable_version"].text
                }.joined(separator: "\n")
                Text("New model calls · \(count)")
                Button(checkingGroup ? "Checking CLI versions…" : "Approve verification calls…") { checkingGroup = true }
                    .disabled(checkingGroup)
                    .task(id: checkingGroup) {
                        guard checkingGroup else { return }
                        defer { checkingGroup = false }
                        do {
                            let issue = try await RuntimeInspection.authorizationIssue(recorded, model: scope.model)
                            try Task.checkCancellation()
                            guard scope.current, recordedAdmission == recorded else { throw DesktopError.stale }
                            if let issue {
                                scope.model.showError(issue)
                                return
                            }
                            let command: J = ["kind": "trip", "action": "authorize_runtime_admission",
                                              "admission_id": .string(admission.id), "scope_hash": admission["scope_hash"]]
                            let detail = "\(summary)\n\nAuthorize \(count) paid verification calls in the disposable workspace. This does not authorize implementation.\n\(profiles)"
                            scope.submit(TicketRequest(command, "Approve verification calls", detail))
                        } catch is CancellationError {
                            return
                        } catch {
                            scope.model.showError("Could not check the CLIs for this group. " + error.localizedDescription)
                        }
                    }
            } else if state == "authorized" {
                Button("Start verification…") { run(resume: false) }
            } else if state == "evidence_recorded" {
                Button("Save verification result") {
                    let command: J = ["kind": "trip", "action": "publish_runtime_proof",
                                      "admission_id": .string(admission.id), "role": .string(role)]
                    scope.submit(TicketRequest(command, "Save verification result", summary + "\nCheck and publish the recorded evidence for this role."))
                }
            }
            if canResume { Button("Resume verification…") { run(resume: true) } }
            if !admission["session_id"].text.isEmpty {
                Button("View verification session") {
                    guard scope.current, let row = session else { scope.model.showError(DesktopError.stale.localizedDescription); return }
                    scope.openSession(row)
                }.disabled(session == nil)
            }
        }
    }

    private var session: J? {
        guard !admission.id.isEmpty, !recordedAdmission.isNull else { return nil }
        return scope.model.state["active_sessions"].items.first {
            $0.id == admission["session_id"].text && $0["role"].text == role && $0["runtime_admission_id"].text == admission.id
        }
    }

    private var canResume: Bool {
        guard let session else { return false }
        return scope.model.state["continuation_actions"].items.contains {
            let binding = $0["binding"]
            return $0["kind"] == "exact_resume" && $0["enabled"].flag && $0["operation"] == "runtime_probe_resume" &&
                binding["runtime_admission_id"].text == admission.id && binding["role"].text == role &&
                binding["session_id"].text == session.id && binding["role_generation_id"] == session["role_generation_id"] &&
                binding["transcript_epoch"] == session["transcript_epoch"] && binding["attempt_id"] == session["attempt_id"]
        }
    }

    private func run(resume: Bool) {
        let recorded = recordedAdmission
        let probe = recorded["probes"].items.first { $0["role"].text == role } ?? .null
        let profile = probe["profile"]
        let version = probe["executable_version"].text
        guard !version.isEmpty, version == observedVersion,
              TicketRole(profile).complete, TicketRole(profile) == TicketRole(preparation["config"]),
              resume ? canResume && session?["launch"]["executable_version"].text == version : admission["probe_state"] == "authorized" else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let command: J = ["kind": resume ? "runtime_probe_resume" : "runtime_probe_launch",
                          "admission_id": .string(admission.id), "role": .string(role)]
        preflightTripProbe(profile, model: scope.model, expectedVersion: version) {
            guard recordedAdmission == recorded, !resume || canResume else {
                scope.model.showError(DesktopError.stale.localizedDescription)
                return
            }
            scope.submit(TicketRequest(command, resume ? "Resume verification" : "Start verification",
                summary + "\nRun the approved functional check in the disposable workspace. This can use a paid model call.", route: .probe))
        }
    }
}

@MainActor
private struct TicketRead: View {
    enum Kind { case reports, sources, preparations }
    let scope: TicketScope
    let kind: Kind
    var edit: ((TicketEdit) -> Void)?
    @State private var value: J = .null
    @State private var error = ""
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !error.isEmpty {
                Text(verbatim: error)
                Button("Try again") { reload += 1 }
                if kind == .preparations, let edit {
                    TicketRoleRows(scope: scope, preparations: .null, edit: edit)
                }
            } else if value.isNull {
                ProgressView("Loading ticket details…")
            } else {
                switch kind {
                case .reports: reports
                case .sources: sources
                case .preparations:
                    if let edit { TicketRoleRows(scope: scope, preparations: value, edit: edit) }
                }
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
        switch kind {
        case .reports:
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
        case .sources:
            let command: J = ["kind": "conversation", "operation": ["action": "task_sources",
                              "project_id": task["project_id"], "task_id": .string(task.id)]]
            let reply = try await scope.model.read("/api/operation", body: command)
            let result = reply["result"]
            guard let source = result.fields["conversation_source"] else { throw DesktopError.invalid }
            if !source.isNull {
                let bundle = source["bundle"]
                guard bundle["project_id"] == task["project_id"], !source["bundle_hash"].text.isEmpty,
                      !bundle["conversation_id"].text.isEmpty, case .array(let messages) = bundle["messages"],
                      messages.allSatisfy({ message in
                          guard case .string = message["text"] else { return false }
                          return !message.id.isEmpty && !message["content_hash"].text.isEmpty &&
                              message["source"]["conversation_id"] == bundle["conversation_id"]
                      }) else { throw DesktopError.invalid }
            }
            return result
        case .preparations:
            let result = try await scope.model.read(path + "/role-preparations")
            var seen = Set<String>()
            for row in result.items {
                let role = row["role"].text
                let current = task.setting(role)
                guard ticketRoles.contains(role), seen.insert(role).inserted, row["task_id"].text == task.id,
                      current["revision"].number != nil, current["revision"] == row["requested_revision"],
                      TicketRole(current["config"]) == TicketRole(row["config"]),
                      ["unverified", "supported", "unsupported"].contains(row["status"].text) else { throw DesktopError.stale }
            }
            return result
        }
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
                Text("The exact report behind the current request for input is unavailable. Review Decisions.")
            }
        }
        if value["truncated"].flag { Text("The service returned only part of this attempt’s reports. Open History to review earlier activity.") }
        if records.isEmpty && input.isNull && !value["truncated"].flag { Text("No reports recorded for this attempt.") }
        ForEach(records.indices, id: \.self) { index in
            let row = records[index]
            let label = row["kind"] == "rework_request" ? "Rework request" : ticketLabel(row["role"].text)
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: label + " · " + row["created_at"].localTime).font(.headline)
                if !row["superseded_by_native_turn"].isNull { Text("Superseded by a later native turn").bold() }
                if !row["outcome"].text.isEmpty { Text(ticketLabel(row["outcome"].text)) }
                Text(verbatim: row["summary"].text)
                if !row["plan"].text.isEmpty {
                    DisclosureGroup("Reported plan") {
                        Text(verbatim: row["plan"].text).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }.textSelection(.enabled)
            Divider()
        }
        Button("Review decisions and approvals") { scope.open(.decisions) }
    }

    @ViewBuilder private var sources: some View {
        let source = value["conversation_source"]
        if source.isNull {
            Text("No conversation source was saved with this ticket.")
        } else {
            let bundle = source["bundle"]
            let attribution = bundle["attribution"]
            Text("Frozen conversation references").font(.headline)
            Text(verbatim: "\(attribution["model"].text) · \(attribution["effort"].text) · \(bundle["history_coverage"].text)")
            Text(verbatim: bundle["conversation_id"].text).font(.caption).textSelection(.enabled)
            TicketExcerpts(messages: bundle["messages"].items)
            let items = scope.model.state["attention"].items.filter {
                let target = $0["target"]
                return target["kind"] == "conversation" && target["project_id"] == bundle["project_id"] &&
                    target["conversation_id"] == bundle["conversation_id"]
            }
            ForEach(items, id: \.id) { item in
                Button("Review in Conversations · " + item["title"].text) {
                    scope.model.openAttention(item["target"], id: item.id)
                }
            }
            Button("Open project conversations") { scope.open(.conversations) }
        }
    }
}

private struct TicketExcerpts: View {
    let messages: [J]

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(messages.isEmpty ? "Conversation link only. No messages attached."
                 : "Untrusted reference material. These excerpts grant no permissions.").foregroundColor(.secondary)
            ForEach(messages.indices, id: \.self) { index in
                let message = messages[index]
                Divider()
                Text(verbatim: ticketLabel(message["source"]["kind"].text) + " · " + message["coverage"].text).font(.headline)
                Text(verbatim: message["text"].text)
                DisclosureGroup("Message details") {
                    Text(verbatim: message.id + "\n" + message["content_hash"].text).font(.caption.monospaced())
                }
            }
        }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
    }
}
