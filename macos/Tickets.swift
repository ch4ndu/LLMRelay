import Combine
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
                ? "Set up a configuration in Providers before saving this draft."
                : "Choose an execution configuration."
        }
        guard let writer = execution.writers.first(where: { $0["current_revision"].id == profile }),
              TicketRole(writer["current_revision"]).complete else {
            return execution.writers.isEmpty
                ? "Add a writer in Providers before saving this draft."
                : "Choose a current writer profile."
        }
        guard missingChecks(execution).isEmpty, Set(checks).count == checks.count, checks.count <= 32 else {
            return "Review the required checks. Choose up to 32 distinct checks from this configuration."
        }
        return nil
    }

    func summary(_ execution: J) -> String {
        var result = single ? "Single agent" : "TRIP"
        result += main ? " · Main checkout" : " · Isolated worktree"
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

    var automaticStartChange: TicketRequest {
        let turnOn = project["queue_paused"].flag
        let count = model.state["tasks"].items.filter {
            $0["project_id"].text == project.id && $0["lifecycle"] == "ready" && !$0["archived"].flag
        }.count
        let queued = count == 1 ? "1 ticket queued." : "\(count) tickets queued."
        let command: J = ["kind": "set_queue_paused", "project_id": .string(project.id),
                          "expected_version": project["version"], "paused": .bool(!turnOn)]
        let title = turnOn ? "Start queued tickets automatically" : "Turn off automatic start"
        let effect = turnOn
            ? "Eligible tickets may start immediately and use provider quota. This also applies to future tickets you queue here. Drafts stay in Drafts."
            : "Queued tickets in this project won’t start automatically. Running work continues."
        return TicketRequest(command, title, "\(queued) \(effect)")
    }

    func submit(_ request: TicketRequest, id: String = UUID().uuidString, success: ((J) -> Void)? = nil) {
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
        let detail = command["kind"] == "set_queue_paused"
            ? "\(name)\n\(request.detail)\n\n\(repository)"
            : "\(name)\n\(repository)\(subject)\n\n\(request.detail)"
        model.submit(path, body: request.body(id), confirm: request.title, detail: detail, validate: { [task] response in
            let result = response["result"]
            return result["operation_id"].text == id && request.matches(result, task: task)
        }) { response in
            let result = response["result"]
            switch result["state"].text {
            case "profile_pending", "settings_pending_project_activation":
                model.showError("The task was saved as a draft. Verify its roles and activate the requested settings before choosing Queue task.")
            case "start_baseline_stale":
                model.showError("The task was saved as a draft. Review the registered commit and workflow files in Projects.")
            case "selection_changed_make_ready_again", "admission_invalidated":
                model.showError("The task is back in drafts. Review the saved changes before choosing Queue task again.")
            case "main_verification_requested":
                model.showError("Verification was requested. Refresh to check the result before continuing.")
            default: break
            }
            success?(result)
        }
    }

    func open(_ page: DesktopPage) {
        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
        model.navigate(page)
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
        case .create: return "Save draft"
        case .fields: return "Save changes"
        case .workflow: return "Save workflow choice"
        case .role: return "Save role request"
        case .addDependency, .integration: return title
        }
    }
}

private struct TicketDraft: Equatable {
    let edit: TicketEdit
    let identity: DesktopIdentity?
    let target: J
    let project: J
    let task: J
    let promotion: J
    var title: String
    var description: String
    var criteria: String
    var priority: Int64
    var workflow: TicketWorkflow
    var roles: [String: TicketRole] = [:]
    var dependency = ""
    var reference = ""

    @MainActor init(_ edit: TicketEdit, scope: TicketScope, promotion: J) {
        self.edit = edit
        identity = scope.identity
        target = scope.target
        project = scope.project
        task = scope.task
        self.promotion = promotion
        title = task["title"].text
        description = promotion.isNull ? task["description"].text : promotion["original_request"].text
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

    var ordinaryCreate: Bool { edit == .create && promotion.isNull && !workflow.single && !workflow.main }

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
            return "This selection changed. Copy any edits you need, then discard this form and reopen the current item."
        }
        switch edit {
        case .create, .fields:
            guard !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return "Enter a title." }
            guard title.unicodeScalars.count <= 200 else { return "Use at most 200 characters for the title." }
            if edit == .fields {
                guard scope.task.editable, task.completeFields, task.taskFields == scope.task.taskFields else {
                    return "Task fields changed or are unavailable. Copy your edits and reopen the task."
                }
                return nil
            }
            guard task.isNull, promotion.isNull || promotion["project_id"].text == project.id else {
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
                return "Choose another available task in this project."
            }
        case .integration:
            guard scope.task.editable, scope.task["dependencies"].items.contains(where: {
                $0["task_id"].text == dependency && $0["verified_at"].isNull
            }) else { return "The dependency changed. Reopen the task." }
            if reference.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Enter the integrated commit or branch." }
        }
        return nil
    }

    func queueIssue(_ currentProject: J) -> String? {
        guard ordinaryCreate, currentProject["trip"]["readiness"] == "ready" else {
            return "You can save a draft now. Finish project setup before queuing it."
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
                if queue { detail += "\n\nIf automatic start is on, this ticket may start immediately and use provider quota." }
                return TicketRequest(command, queue ? "Create and queue task" : edit.saveLabel, detail)
            }
            command["selection"] = workflow.selection(creating: true)
            if !promotion.isNull {
                let source = promotion["source"]
                let messages: [J] = source["messages"].items.map {
                    ["message_id": $0["message_id"], "content_hash": $0["content_hash"]]
                }
                command["conversation_source"] = ["conversation_id": source["conversation_id"], "messages": .array(messages)]
                detail += messages.isEmpty
                    ? "\n\nLink conversation \(source["conversation_id"].text) without attaching any messages."
                    : "\n\nFreeze \(messages.count) reference messages from \(source["conversation_id"].text)."
            }
            return TicketRequest(command, edit.saveLabel, detail, route: .workflow)
        case .fields:
            var command = task.taskCommand("update_task", fields)
            command["manual_order"] = task["manual_order"]
            command["role_overrides"] = .null
            return TicketRequest(command, edit.saveLabel, text + "\n\nKeep the current workflow and role choices.")
        case .workflow:
            let command = task.taskCommand("set_task_workflow", ["selection": workflow.selection(creating: false)])
            let effect = task["lifecycle"] == "ready" ? "\nThis returns the queued task to drafts." : ""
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

@MainActor
struct TicketsView: View {
    @ObservedObject var model: DesktopModel
    @State private var editor: TicketDraft?
    @State private var created: (task: String, project: String)?
    @State private var section = "Active"
    @State private var search = ""
    @State private var grouped = true
    @State private var choosingProject = false
    @FocusState private var searching: Bool

    var body: some View {
        let scope = TicketScope(model)
        VStack(alignment: .leading, spacing: 10) {
            if let editor, editor.identity == scope.identity {
                TicketEditor(scope: scope, draft: editor, finish: finish)
            } else if model.state.isNull {
                Text("Refresh the workspace to load tickets.")
            } else if !model.promotion.isNull {
                promotion(model.promotion)
            } else if model.state["projects"].items.isEmpty {
                Text("Add a project before creating tickets.")
                Button("Open Projects") { model.navigate(.projects) }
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
                        begin(.create, scope: TicketScope(model))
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
            } else {
                toolbar(scope)
                Divider()
                HSplitView {
                    board(scope).frame(minWidth: 245, idealWidth: 285, maxWidth: 440)
                    if scope.task.isNull {
                        Text("Select a ticket or choose New ticket.").foregroundColor(.secondary)
                            .frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        TicketDetail(scope: scope, edit: { begin($0, scope: scope) })
                            .id(scope.task.id).frame(minWidth: 440, maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
            }
        }
        .padding(12).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear {
            followSelection()
            beginRequestedTicket()
        }
        .onChange(of: model.creatingTicket) { _ in beginRequestedTicket() }
        .onChange(of: model.taskID) { _ in followSelection() }
        .onChange(of: model.task["archived"]) { _ in followSelection() }
        .onChange(of: model.task["lifecycle"]) { _ in followSelection() }
        .onChange(of: model.state["revision"]) { _ in
            guard let created else { return }
            self.created = nil
            guard editor == nil, model.promotion.isNull, model.taskID.isEmpty, model.target.isNull,
                  model.projectID == created.project else { return }
            if model.state["tasks"].items.contains(where: { $0.id == created.task && $0["project_id"].text == created.project }) {
                model.taskID = created.task
            } else {
                model.showError("The service recorded the new ticket, but it is missing from this project. Refresh before creating another.")
            }
        }
    }

    private func beginRequestedTicket() {
        guard model.creatingTicket, model.page == .tickets else { return }
        model.creatingTicket = false
        guard !model.hasDraft, !model.state["projects"].items.isEmpty else { return }
        choosingProject = model.project.isNull
        if !choosingProject { begin(.create, scope: TicketScope(model)) }
    }

    private func followSelection() {
        let task = model.task
        if !task.isNull {
            choosingProject = false
            section = task["archived"].flag ? "Archive" : task.finished ? "Completed" : "Active"
        }
    }

    private func begin(_ edit: TicketEdit, scope: TicketScope, promotion: J = .null) {
        guard scope.current, editor == nil, !model.ticketHasEdits, !scope.project.isNull,
              !model.busy, model.confirmation == nil, promotion == model.promotion,
              promotion.isNull || promotion["project_id"].text == scope.project.id else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        if edit == .create || edit == .workflow {
            model.navigate(.tickets)
            if edit == .create { model.taskID = "" }
        }
        editor = TicketDraft(edit, scope: TicketScope(model), promotion: promotion)
        model.ticketHasEdits = true
        if !promotion.isNull { model.clearPromotion() }
    }

    private func finish(_ result: J?) {
        guard let original = editor else { return }
        editor = nil
        model.ticketHasEdits = false
        guard let result else { return }
        search = ""
        if original.edit == .create {
            section = "Active"
            created = (result["entity_id"].text, original.project.id)
        }
    }

    private func promotion(_ handoff: J) -> some View {
        let project = model.state["projects"].items.first { $0.id == handoff["project_id"].text }
        let source = handoff["source"]
        let linkOnly = handoff["link_only"].flag
        return VStack(alignment: .leading, spacing: 12) {
            Text("Create a draft from this conversation?").font(.title2)
            Text(verbatim: project?["display_name"].text ?? "Project unavailable")
            if linkOnly {
                Text(verbatim: "Link conversation \(source["conversation_id"].text) without attaching messages. Import grants no permission to run an agent.")
            } else {
                Text("The service checks the exact selected messages when you save. Import grants no permission to run an agent.")
            }
            HStack {
                Button("Import into new ticket") {
                    guard model.promotion == handoff, let project, !model.ticketHasEdits else { return }
                    guard !source["conversation_id"].text.isEmpty, case .array(let messages) = source["messages"],
                          messages.isEmpty == linkOnly else {
                        model.showError("The conversation selection is inconsistent. Discard this import and select the source again.")
                        return
                    }
                    model.projectID = project.id
                    begin(.create, scope: TicketScope(model), promotion: handoff)
                }.disabled(project == nil || model.ticketHasEdits)
                Button("Discard import", role: .destructive) {
                    if model.promotion == handoff { model.clearPromotion() }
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
        return HStack {
            if project.isNull {
                Menu("New ticket") {
                    ForEach(model.state["projects"].items, id: \.id) { row in
                        Button(row["display_name"].text) {
                            guard scope.current, model.state["projects"].items.contains(row) else { return }
                            model.projectID = row.id
                            begin(.create, scope: TicketScope(model))
                        }
                    }
                }
                Text("Choose a project to manage automatic start and defaults.").foregroundColor(.secondary)
            } else {
                Button("New ticket") { begin(.create, scope: scope) }.keyboardShortcut("n")
                Text(paused ? "Automatic start off" : "Automatic start on").foregroundColor(.secondary)
                Button(paused ? "Turn on…" : "Turn off…") {
                    scope.submit(scope.automaticStartChange)
                }
                .accessibilityLabel(paused ? "Turn on automatic start" : "Turn off automatic start")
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
            }
            Spacer()
            Button("Projects") { scope.open(.projects) }
            Button("Providers") { scope.open(.providers) }
        }
    }

    private func board(_ scope: TicketScope) -> some View {
        let needle = search.trimmingCharacters(in: .whitespacesAndNewlines)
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
                    .accessibilityLabel("Find tickets").keyboardShortcut("f")
            }
            HStack {
                Text(rows.count == 1 ? "1 ticket" : "\(rows.count) tickets").foregroundColor(.secondary)
                Spacer()
                Toggle("Group by status", isOn: $grouped)
            }.font(.callout)
            if rows.isEmpty {
                Text("No tickets match this view.").foregroundColor(.secondary)
                Spacer()
            } else {
                List(selection: Binding<String?>(get: { scope.task.isNull ? nil : scope.task.id }, set: { id in
                    guard let id, scope.current, !model.ticketHasEdits, rows.contains(where: { $0.id == id }) else { return }
                    model.taskID = id
                })) {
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
                if row["attention"] != "none" { Text(ticketLabel(row["attention"].text)).bold() }
            }.font(.caption).padding(.vertical, 4).tag(row.id)
        }
    }
}

@MainActor
private struct TicketEditor: View {
    let scope: TicketScope
    @State private var draft: TicketDraft
    let finish: (J?) -> Void
    @State private var discard = false
    @State private var submitted: TicketRequest?
    @State private var operationID = ""
    @State private var uncertain = false
    @FocusState private var writingTitle: Bool

    init(scope: TicketScope, draft: TicketDraft, finish: @escaping (J?) -> Void) {
        self.scope = scope
        self._draft = State(initialValue: draft)
        self.finish = finish
    }

    var body: some View {
        // The editor owns the unsaved text and request identity throughout setup.
        if scope.page == .providers {
            HStack {
                Button("Return to ticket") { scope.model.navigate(.tickets) }
                Text("Your ticket edits are still open. Save any writer changes before returning.")
                    .foregroundColor(.secondary)
            }
            if draft.matchesProject(scope) {
                ProvidersView(model: scope.model)
            } else {
                Text("The project changed. Return to the ticket to copy your edits.")
            }
        } else {
            editor
        }
    }

    private var editor: some View {
        let issue = draft.issue(scope)
        let queueIssue = draft.queueIssue(scope.project)
        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(draft.edit.title).font(.title2.bold())
                Text(verbatim: draft.project["display_name"].text).foregroundColor(.secondary)
                Spacer()
                Button("Discard…") { discard = true }.keyboardShortcut(.cancelAction)
            }
            if !draft.task.isNull { Text(verbatim: draft.task.ticketName).font(.headline) }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    switch draft.edit {
                    case .create, .fields:
                        fields
                        if draft.edit == .create { creation }
                    case .workflow:
                        TicketWorkflowFields(value: $draft.workflow, execution: scope.execution)
                        if draft.task.retired {
                            Text("This preset is retired. Choose TRIP or select a current writer for Single agent.")
                        }
                        if draft.task["lifecycle"] == "ready" {
                            Text("Saving returns this task to drafts. Review its checkout before choosing Queue task again.")
                        }
                    case .role(let role): roleFields(role)
                    case .addDependency:
                        Picker("Depends on", selection: $draft.dependency) {
                            Text("Choose a task").tag("")
                            ForEach(draft.candidates(scope.model.state["tasks"].items), id: \.id) {
                                Text(verbatim: $0.ticketName).tag($0.id)
                            }
                        }
                    case .integration(let id):
                        Text(verbatim: "Dependency · " + id)
                        TextField("Integrated commit or branch", text: $draft.reference)
                        Text("The service checks that the accepted changes are present in the current project history.")
                    }
                }.padding(4).frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            if uncertain {
                Text("Check the outcome before submitting another request. Copy these edits before discarding this form to review the board.")
            } else if let reason = issue ?? (draft.ordinaryCreate ? queueIssue : nil) {
                Text(verbatim: reason).foregroundColor(.secondary)
            }
            if (draft.edit == .create || draft.edit == .workflow) && draft.workflow.single &&
                draft.workflow.issue(scope.execution) != nil && !uncertain && draft.matchesProject(scope) {
                HStack {
                    Button("Set up a writer…") { scope.open(.providers) }
                        .disabled(scope.model.pending != nil)
                    Text("Keep this ticket open while you set up a writer in Providers.")
                        .foregroundColor(.secondary)
                }
            }
            HStack {
                Button(draft.edit.saveLabel) { save(queue: false) }.keyboardShortcut("s")
                if draft.ordinaryCreate {
                    Button("Create and queue task") { save(queue: true) }.disabled(queueIssue != nil)
                }
                if draft.edit == .workflow && draft.task.mainCheckout && draft.task["lifecycle"] == "ready" &&
                    draft.task["workflow"]["checkout_authorized"] == false {
                    Text("Save the current choice to authorize again from drafts.").font(.callout)
                }
            }.disabled(issue != nil || uncertain || scope.model.pending != nil)
        }
        .onAppear { writingTitle = draft.edit == .create || draft.edit == .fields }
        .onReceive(scope.model.$busy) { busy in
            if !busy, !uncertain, !operationID.isEmpty, scope.model.pending?.operationID == operationID { uncertain = true }
        }
        .alert("Discard these ticket edits?", isPresented: $discard) {
            Button("Keep editing", role: .cancel) {}
            Button("Discard edits", role: .destructive) { finish(nil) }
        }
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                TextField("Title", text: $draft.title).focused($writingTitle)
                Picker("Priority", selection: $draft.priority) {
                    ForEach([-1, 0, 1] as [Int64], id: \.self) { Text(priorityLabel($0)).tag($0) }
                    if !(-1...1).contains(draft.priority) { Text(String(draft.priority)).tag(draft.priority) }
                }.frame(width: 170)
            }
            Text("Description").font(.headline)
            TextEditor(text: $draft.description).frame(minHeight: 120).border(Color.secondary.opacity(0.35))
                .accessibilityLabel("Description")
            Text("Acceptance criteria · one per line").font(.headline)
            TextEditor(text: $draft.criteria).frame(minHeight: 92).border(Color.secondary.opacity(0.35))
                .accessibilityLabel("Acceptance criteria, one per line")
            if draft.edit == .fields {
                Text("Saving keeps the current roles and workflow. Use Workflow to change these separately.")
                if draft.task.single && draft.task["lifecycle"] == "ready" {
                    Text("Saving returns this Single agent task to drafts.")
                }
            }
        }
    }

    @ViewBuilder private var creation: some View {
        TicketWorkflowFields(value: $draft.workflow, execution: scope.execution)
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
                Text("Save a draft first. Review the saved workflow and dependencies before choosing Queue task.")
            }
            if !draft.workflow.single { Text("This draft uses project roles. Set task overrides after saving.") }
            if !draft.roles.isEmpty {
                Button("Remove role overrides from draft") { draft.roles.removeAll() }
            }
        }
        if !draft.promotion.isNull {
            DisclosureGroup("Conversation references") {
                Text(verbatim: draft.promotion["original_request"].text).textSelection(.enabled)
                TicketExcerpts(messages: draft.promotion["previews"].items)
            }
        }
    }

    private func roleFields(_ role: String) -> some View {
        TicketRoleFields(scope: scope, role: role, value: Binding(
            get: { draft.roles[role] ?? TicketRole(.null) },
            set: { draft.roles[role] = $0 }
        ))
    }

    private func save(queue: Bool) {
        guard !uncertain, draft.issue(scope) == nil, !queue || draft.queueIssue(scope.project) == nil else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let frozen = draft
        let request = frozen.request(execution: scope.execution, tasks: scope.model.state["tasks"].items, queue: queue)
        if submitted != request {
            submitted = request
            operationID = UUID().uuidString
        }
        scope.submit(request, id: operationID) { result in
            guard draft == frozen else {
                uncertain = true
                scope.model.showError("The submitted version was saved. Keep a copy of your newer edits before opening the saved task.")
                return
            }
            finish(result)
        }
    }
}

private struct TicketWorkflowFields: View {
    @Binding var value: TicketWorkflow
    let execution: J

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Picker("Workflow", selection: $value.single) {
                Text("TRIP").tag(false)
                Text("Single agent").tag(true)
            }.pickerStyle(.segmented)
            Text(value.single ? "One writer works in a retained conversation." : "TRIP separates planning, implementation and review.")
            Picker("Workspace", selection: $value.main) {
                Text("Isolated worktree").tag(false)
                Text("Main checkout").tag(true)
            }.pickerStyle(.segmented)
            Text(value.main
                ? "The writer can edit existing files and uncommitted work. Review the exact folder and authorize access with Queue task."
                : "The writer uses a separate app-owned checkout.").foregroundColor(.secondary)
            if value.single { singleSelection }
        }
    }

    @ViewBuilder private var singleSelection: some View {
        let config = value.configurationRow(execution)
        let missing = value.missingChecks(execution)
        Picker("Execution configuration", selection: Binding(get: { value.configuration }, set: { id in
            if id != value.configuration { value.configuration = id; value.checks = [] }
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
            Text(admission.isNull ? "Prepare this writer’s admission after saving." : "Admission · " + ticketLabel(admission["state"].text))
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
                Picker("Provider", selection: $value.provider) {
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

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(verbatim: task.ticketName).font(.title3.bold()).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            HStack {
                Text(verbatim: "\(ticketLabel(task["lifecycle"].text)) · \(task.single ? "Single agent" : "TRIP")")
                Spacer()
                if task.editable {
                    Button("Edit ticket") { edit(.fields) }.disabled(!task.completeFields)
                }
                Button("Decisions") { scope.open(.decisions) }.help("Review approvals, controls and recovery")
                Menu("Open") {
                    Button("Sessions and permissions") { scope.open(.sessions) }
                    Button("History and activity") { scope.open(.history) }
                    Button("Task knowledge and recipes") { scope.open(.automation) }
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
        if !run["stage_reason"].text.isEmpty {
            Text(verbatim: run["stage_reason"].text)
        } else if !task["progress"]["waiting_reason"].text.isEmpty {
            Text(verbatim: task["progress"]["waiting_reason"].text)
        }
        ForEach(model.state["attention"].items.filter { $0["target"]["task_id"].text == task.id }, id: \.id) { item in
            let target = item["target"]
            HStack {
                Text(verbatim: item["title"].text).frame(maxWidth: .infinity, alignment: .leading)
                switch target["kind"].text {
                case "attempt", "recovery_record":
                    Button("Review in Decisions") { model.navigate(.decisions, target: target) }
                case "session", "permission_request":
                    Button("Review in Sessions") { model.navigate(.sessions, target: target) }
                case "role_settings":
                    Button("Review role") {
                        model.navigate(.tickets, target: target)
                        if model.target == target { tab = "Workflow" }
                    }
                default: EmptyView()
                }
            }
        }
        if !task.finished {
            TicketCheckout(scope: scope)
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
        Text("Acceptance criteria").font(.headline)
        let criteria = task["acceptance_criteria"].items
        if criteria.isEmpty { Text("No criteria recorded.").foregroundColor(.secondary) }
        ForEach(criteria.indices, id: \.self) { index in
            Text(verbatim: "\(index + 1). " + criteria[index].text).textSelection(.enabled)
        }
        if !task["recipe_provenance"].isNull {
            let recipe = task["recipe_provenance"]
            Text(verbatim: "Recipe · \(recipe["recipe_name"].text) · revision \(recipe["recipe_revision"].number ?? 0)")
        }
        Button("Review task knowledge in Automation") { scope.open(.automation) }
        Text("Dependencies · \(task["dependencies"].items.count)").foregroundColor(.secondary)
    }

    @ViewBuilder private var order: some View {
        let order = task["manual_order"].number ?? 0
        HStack {
            Text("Priority · " + priorityLabel(task["priority"].number ?? 0))
            Text(verbatim: "Order · \(order)").foregroundColor(.secondary)
            if task.editable && task.completeFields {
                Spacer()
                Button("Earlier") { move(-1) }.disabled(order == Int64.min)
                Button("Later") { move(1) }.disabled(order == Int64.max)
            }
        }
    }

    private func move(_ amount: Int64) {
        guard let current = task["manual_order"].number, task.editable else { return }
        let (order, overflow) = current.addingReportingOverflow(amount)
        guard !overflow else { return }
        var command = task.taskCommand("update_task", task.taskFields)
        command["manual_order"] = .int(order)
        let warning = task.single && task["lifecycle"] == "ready" ? " This returns the queued task to drafts." : ""
        scope.submit(TicketRequest(command, amount < 0 ? "Move earlier" : "Move later",
                                   "Change manual order from \(current) to \(order) within this priority." + warning))
    }

    @ViewBuilder private var lifecycle: some View {
        if task["archived"].flag {
            Button("Restore ticket") {
                scope.submit(TicketRequest(task.taskCommand("restore"), "Restore ticket", "Show this ticket on the board again."))
            }
        } else {
            HStack {
                Button("Archive ticket") {
                    scope.submit(TicketRequest(task.taskCommand("archive"), "Archive ticket", "Hide this ticket until restored from Archive."))
                }.disabled(!task["can_archive"].flag)
                if task["lifecycle"] == "backlog" {
                    Button("Delete draft…", role: .destructive) {
                        scope.submit(TicketRequest(task.taskCommand("delete_draft_task"), "Delete draft",
                            "Permanently delete this draft and its role choices and dependencies. You cannot restore it."))
                    }.disabled(!task["draft_deletion"]["allowed"].flag)
                }
            }
            if !task["can_archive"].flag {
                Text("Only completed tasks and drafts that have never started can be archived.").font(.callout)
            }
            if !task["draft_deletion"]["reason"].text.isEmpty {
                Text(verbatim: task["draft_deletion"]["reason"].text).font(.callout)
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
                Text(task.mainCheckout ? "Main checkout" : "Isolated worktree").font(.headline)
                Spacer()
                if task.editable {
                    Button("Change workflow or workspace") { edit(.workflow) }.disabled(scope.execution.isNull)
                }
            }
            if !workflow["admission_reason"].text.isEmpty { Text(verbatim: workflow["admission_reason"].text) }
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
                    Button("Remove dependency") {
                        let command = task.taskCommand("remove_dependency", ["depends_on_task_id": .string(id)])
                        scope.submit(TicketRequest(command, "Remove dependency", "Allow this task to proceed without waiting for \(name)."))
                    }
                }
            }
            Divider()
        }
        if task.editable { Button("Add dependency") { edit(.addDependency) } }
        else { Text("Only unstarted, unarchived tasks can change dependencies.").foregroundColor(.secondary) }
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

    private var readiness: J {
        scope.model.state["decisions"].items.first {
            $0["reason_code"] == "task.backlog_readiness" && $0["subject"]["task_id"].text == task.id &&
                $0["subject"]["project_id"].text == scope.project.id && $0["observed_revision"]["task_version"] == task["version"]
        } ?? .null
    }

    private var needsProjectSetup: Bool {
        task.needsTripSetup(in: scope.project) || readiness["primary_blocker"]["code"] == "task.project_ready"
    }

    private var queueIssue: String? {
        guard task.workspaceCurrent else { return "Refresh to confirm the workspace before queueing." }
        if task.retired { return "Choose a supported workflow before queueing this retired preset." }
        if needsProjectSetup { return "Finish project setup before queuing this draft." }
        let decision = readiness
        let action = decision["next_action"]
        let binding = action["binding"]
        guard task["lifecycle"] == "backlog", action["operation"] == "make_ready", action["enabled"].flag,
              decision["control_policy"]["allowed_controls"].items.contains("make_ready"),
              binding["task_id"].text == task.id, binding["project_id"].text == scope.project.id,
              binding["expected_task_version"] == task["version"] else {
            let reason = decision["primary_blocker"]["message"].text
            return reason.isEmpty ? "Queue task is unavailable. Refresh and review Decisions." : reason
        }
        if task.mainCheckout && (!scopeValid || consentKey != consent) {
            return "Review and authorize the current checkout before queueing."
        }
        return nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(task.workspaceCurrent ? (task.mainCheckout ? "Main checkout" : "Isolated worktree") : "Workspace unavailable").font(.headline)
            if task.mainCheckout {
                if scopeValid {
                    Text(verbatim: checkout["checkout_root"].text).textSelection(.enabled)
                    Text("The writer can edit existing files and uncommitted work here. Cancelling leaves these changes in place. Acceptance does not commit or merge them.")
                    if task["lifecycle"] == "backlog" {
                        Toggle("Allow the writer to edit this folder when I choose Queue task", isOn: Binding(
                            get: { consent == consentKey }, set: { consent = $0 ? consentKey : .null }
                        ))
                    }
                } else { Text("The checkout scope is unavailable. Check the project path and writer settings, then refresh.") }
                if !workflow["checkout_authorization_reason"].text.isEmpty {
                    Text(verbatim: workflow["checkout_authorization_reason"].text).font(.callout)
                }
                if workflow["checkout_authorized"].flag && scopeValid {
                    Text("Authorized for the current checkout and writer policy.").font(.callout)
                } else if task["lifecycle"] == "ready" {
                    Text("In Workflow, save the workspace choice to return this task to drafts for authorization.")
                }
                if !task.retired && (task["lifecycle"] == "ready" || task["lifecycle"] == "in_progress") {
                    verification
                }
            }
            if task["lifecycle"] == "backlog" {
                if let reason = queueIssue { Text(verbatim: reason).font(.callout) }
                if readiness["primary_blocker"]["code"] == "task.project_ready",
                   !readiness["primary_blocker"]["message"].text.isEmpty {
                    DisclosureGroup("Technical details") {
                        Text(verbatim: readiness["primary_blocker"]["message"].text).textSelection(.enabled)
                    }
                }
                HStack {
                    Button("Queue task") { queue() }.disabled(queueIssue != nil)
                    if needsProjectSetup {
                        Button("Open project setup") { scope.open(.projects) }
                    }
                }
            } else if task["lifecycle"] == "ready" {
                Text(scope.project["queue_paused"].flag ? "Automatic start is off for this project." : "Eligible queued work can start automatically.")
            }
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
            detail += "\n\nAllow the writer to edit \(checkout["checkout_root"].text), including uncommitted work.\n\(TicketRole(writer).summary)"
        }
        scope.submit(TicketRequest(command, "Queue task", detail), success: { _ in consent = .null })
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
                    Text("Waiting for the service operator to publish matching evidence.")
                }
            }
            if active { Text("Wait for current sessions to stop before verifying another role.") }
            Button(inspectingCheckout ? "Checking CLI…" : "Verify Main checkout access") {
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
                        scope.model.showError("Main checkout verification unavailable. " + issue)
                        return
                    }
                    var command = task.taskCommand("verify_main_checkout")
                    if !task.single { command["role"] = .string(selectedRole) }
                    let actor = task.single ? "Single agent" : ticketLabel(selectedRole)
                    let detail = "\(actor) · \(config.summary)\n\(checkout["checkout_root"].text)\n\nRequest a native verification run in the authorized folder. This can use paid model calls and create verification files. The request alone does not establish access."
                    scope.submit(TicketRequest(command, "Verify Main checkout access", detail, route: .workflow))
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
            Text("Task admission · " + ticketLabel(workflow["admission_state"].text))
            if !scope.task.finished && !scope.task.retired && !profile.isEmpty && !config.isEmpty {
                admission(profile: profile, config: config, writer: writer?["current_revision"] ?? workflow["selected_profile_revision"])
                if !run["attempt_id"].isNull {
                    Text("After a CLI change, review the writer and configuration in Providers. If you replace its verification, start a new task. This run keeps its original evidence and history.")
                }
            }
            Button("Manage profiles and configurations in Providers") { scope.open(.providers) }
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
        Text("Writer admission · " + (admission.isNull ? "Not prepared" : ticketLabel(admission["state"].text))).font(.headline)
        if !admission["state_reason"].text.isEmpty { Text(verbatim: admission["state_reason"].text) }
        if admission.isNull || admission["state"] == "invalidated" {
            Button("Prepare admission") {
                let command: J = ["kind": "prepare_profile_admission", "project_id": .string(scope.project.id),
                                  "profile_revision_id": .string(profile), "execution_config_revision_id": .string(config)]
                scope.submit(TicketRequest(command, "Prepare admission", "Record this combination without a model call.\n" + binding, route: .workflow))
            }
        } else if admission["state"] == "pending" && !admission.id.isEmpty {
            if let probe {
                Text(verbatim: "Probe · \(probe.ticketName)\n\(run["stage_reason"].text)")
            }
            if let probe, probe["lifecycle"] == "done" && run["stage"] == "probe_evidence_recorded" && !run["attempt_id"].text.isEmpty {
                Button("Activate admission") {
                    preflightWriterActivation(scope.model, admission: admission, task: probe, writer: writer) {
                        let command: J = ["kind": "activate_profile_admission", "project_id": .string(scope.project.id),
                                          "admission_id": .string(admission.id)]
                        scope.submit(TicketRequest(command, "Activate admission",
                            "Use this probe for the writer and configuration. This replaces any previous activation for this pair. Runs tied to the old verification may require a new task.\n" + binding, route: .workflow))
                    }
                }
            } else if admission["probe_task_id"].isNull || probe?.finished == true {
                let selection = TicketRole(writer)
                Button(checkingWriter ? "Checking writer version…" : "Check version and probe…") {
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
                            scope.model.showError("Probe unavailable. " + issue)
                            return
                        }
                        let command: J = ["kind": "probe_profile_admission", "project_id": .string(scope.project.id),
                                          "admission_id": .string(admission.id)]
                        scope.submit(TicketRequest(command, "Queue probe run",
                            "Queue one disposable task in its own worktree. This uses a paid model call. Activation remains separate.\nInstalled version \(result.version)\n" + binding, route: .workflow))
                    } catch {
                        guard !Task.isCancelled, scope.identity == scope.model.identity,
                              scope.model.page == .tickets, scope.model.taskID == scope.task.id else { return }
                        scope.model.showError("Could not verify the installed writer. " + error.localizedDescription)
                    }
                }
                if !admission["probe_unavailable_reason"].text.isEmpty { Text(verbatim: admission["probe_unavailable_reason"].text) }
            } else if probe == nil {
                Text("The earlier probe could not be matched to this project. Refresh and review this writer in Providers.")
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
                    var detail = "Replace all six task role choices. Verification and activation remain separate."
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
                    Text("No task setting. Project default · " + TicketRole(scope.project["settings"]["roles"][role]).summary)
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
        let source = projectDefault ? "project default" : "task override"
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
                    Text("Verified and active for this task")
                } else {
                    Button("Activate task profile") {
                        let command = scope.task.taskCommand("activate_task_profile", [
                            "role": .string(role), "settings_revision": revision
                        ])
                        scope.submit(TicketRequest(command, "Activate task profile",
                            "\(summary)\nUse this verified setting for this task only. Activation does not replace a running session."))
                    }
                }
            } else if preparation["status"] == "unverified" && preparation["compatibility"]["status"] == "matched" &&
                (projectDefault || preparation["task_profile_source"] == "task_override") {
                Text(projectDefault ? "Verify this project default for the current CLI." : "Verify this task override, then activate it for this ticket.")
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
            Text("Check Decisions for available continuation options. Keep this task and its recorded work.")
        }
        Button("Review this session") {
            guard scope.current else { scope.model.showError(DesktopError.stale.localizedDescription); return }
            scope.model.sessionID = session.id
            scope.model.navigate(.sessions)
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
                    if row["task_id"].text != scope.task.id { scope.model.taskID = "" }
                    scope.model.sessionID = row.id
                    scope.model.navigate(.sessions)
                }.disabled(session == nil)
            }
        }
    }

    private var session: J? {
        scope.model.state["active_sessions"].items.first {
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
                    scope.model.navigate(.conversations, target: item["target"])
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
