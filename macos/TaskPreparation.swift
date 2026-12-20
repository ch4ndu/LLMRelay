import Foundation
import SwiftUI

struct PreparationScope {
    let state: J
    let project: J
    let task: J
    let roles: [String: TicketRole]
    let writer: TicketRole?
    let configurationID: String
    let profileID: String
    let main: Bool
    let replies: [String: J]
    var checks: [String]? = nil
    var execution: J { state["workflow_execution"].items.first { $0["project_id"].text == project.id } ?? .null }
}

struct PreparationGrant: Equatable {
    let key: String
    let title: String
    let detail: String
    init(_ key: String, _ title: String, _ detail: String) {
        self.key = key
        self.title = title
        self.detail = detail
    }
}

struct PreparationCommand {
    let id: String
    let title: String
    let body: J
    let path: String
    let grant: PreparationGrant?
    let validate: ((J) -> Bool)?

    init(_ id: String, _ title: String, _ body: J, operation: Bool = false,
         grant: PreparationGrant? = nil, validate: ((J) -> Bool)? = nil) {
        self.id = id
        self.title = title
        self.body = body
        self.path = operation ? "/api/operation" : "/api/command"
        self.grant = grant
        self.validate = validate
    }
}

enum PreparationStep {
    case ready
    case writer(configuration: String, profile: String)
    case send(PreparationCommand)
    case chooseChecks([String])
    case reviewPermission(J)
    case writerSession(String, String)
    case wait(String)
    case blocked(String)
}

extension PreparationScope {
    static func team(_ task: J, in project: J) -> [String: TicketRole] {
        var result: [String: TicketRole] = [:]
        for role in RunRole.tripOrder {
            let setting = task.setting(role)["config"]
            let override = task["role_overrides"][role]
            let fallback = override.isNull ? project["settings"]["roles"][role] : override
            result[role] = TicketRole(setting.isNull ? fallback : setting)
        }
        return result
    }

    var queueStep: PreparationStep {
        if main && writer != nil { return .blocked(singleAgentWorkspaceIssue) }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        guard queue.canQueue else { return .blocked(queue.progress.message) }
        var command = task.taskCommand("make_ready")
        var effects = project["queue_paused"].flag
            ? "Automatic start is off. The task will wait in To do."
            : "Automatic start is on. Work can start immediately and use provider quota."
        if main {
            let checkout = task["workflow"]["checkout_scope"]
            guard checkout["task_id"] == task["id"], checkout["project_id"] == project["id"],
                  checkout["repository_identity"] == project["repository_identity"],
                  checkout["checkout_root"] == project["repository_path"],
                  checkout["workspace_mode"] == "main_checkout",
                  checkout["selection_revision"] == task["workflow"]["selection_revision"],
                  !["", "/"].contains(checkout["checkout_root"].text),
                  checkout.has("scope_hash", "selection_hash", "configuration_hash", "writer_policy_hash")
            else { return .blocked("Review the project folder and agent settings. Direct access couldn’t be verified.") }
            command["checkout_authorization"] = ["scope_hash": checkout["scope_hash"]]
            effects += "\n\nAllow \(roles["implementer"]?.summary ?? "the writer") to edit the original folder, including uncommitted work. Cancelling leaves edits in place."
        } else {
            effects += "\n\nWork starts in a separate copy of the saved commit. Local edits stay in the original folder."
        }
        if let notice = roles["manager"]?.managerWatchNotice { effects += "\n\n" + notice }
        let grant = PreparationGrant("queue", "Add to To do", task["title"].text + "\n\n" + effects)
        return .send(PreparationCommand("queue", "Adding to To do", command, grant: grant) { response in
            let result = response["result"]
            return result["entity_id"] == task["id"] && result["state"] == "ready" &&
                result["detail"]["checkout_authorization"]["scope_hash"] == command["checkout_authorization"]["scope_hash"]
        })
    }
}

@MainActor
final class TaskPreparation: ObservableObject {
    struct WriterDraft {
        let form: DesktopForm
        let complete: (String, String) -> Void
    }

    let projectID: String
    let taskID: String
    let title: String
    private let identity: DesktopIdentity
    private let folder: [String]
    private let draft: WriterDraft?
    private let roles: [String: TicketRole]
    private let writer: TicketRole?
    private let configurationID: String
    private let profileID: String
    private let main: Bool
    private var version: J
    private var checkout: J = .null
    var checkingFolder: Bool { !checkout.isNull }
    private var replies: [String: J] = [:]
    private var grants: [String: PreparationGrant] = [:]
    private var planning: Task<Void, Never>?
    private var reviewedFolder = false
    fileprivate private(set) var waitingRevision: J = .null
    var requestID: UUID?
    @Published private(set) var status = "Checking what this task needs…"
    @Published private(set) var permission: J?
    @Published private(set) var writerSessionID: String?
    @Published private(set) var blocked = false
    @Published var checkText = ""
    @Published private(set) var choosingChecks = false
    private var checks: [String]?

    var commands: [String] {
        checkText.components(separatedBy: .newlines).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
    }

    func useChecks(_ model: DesktopModel) {
        guard choosingChecks, teamCheckIssue(commands) == nil, current(model) else { return }
        checks = commands
        choosingChecks = false
        advance(model)
    }

    init(identity: DesktopIdentity, project: J, task: J, draft: WriterDraft? = nil,
         writer: TicketRole?, configuration: String, profile: String, main: Bool) {
        self.identity = identity
        self.folder = TicketFolderReview.binding(project, identity)
        self.projectID = project.id
        self.taskID = draft?.form.scope.taskID ?? task.id
        self.version = task["version"]
        self.draft = draft
        self.writer = writer
        self.configurationID = configuration
        self.profileID = profile
        self.main = main
        self.roles = writer == nil ? PreparationScope.team(task, in: project) : [:]
        if draft == nil && writer == nil && main && task["lifecycle"].oneOf("ready", "in_progress") {
            self.checkout = task["workflow"]["checkout_scope"]
        }
        self.title = draft == nil ? task["title"].text : "Single agent"
    }

    func selected(_ model: DesktopModel) -> Bool {
        model.projectID == projectID && model.taskID == taskID &&
            (draft == nil ? model.page == .inbox || model.page == .tickets : model.page == .tickets)
    }

    func current(_ model: DesktopModel) -> Bool {
        let project = model.state.row("projects", projectID)
        guard model.identity == identity, !model.readOnly, selected(model) || checkingFolder,
              model.state["incarnation"].text == identity.incarnation,
              TicketFolderReview.binding(project, model.identity) == folder else { return false }
        if checkingFolder {
            let task = model.state.row("tasks", taskID), workflow = task["workflow"]
            let pickedUp = task["lifecycle"] == "in_progress" && (model.state["controls"].items +
                workflow["completed_checkout_checks"].items).contains { control in
                let payload = control["payload"]
                guard control["kind"] == "main_checkout_verify", control["attempt_id"] == task["active_attempt"]["id"],
                      payload["task_id"].text == taskID, payload["authorization"] == checkout,
                      payload["claimed_task_version"] == task["version"], payload["claimed_task_version"].number != nil,
                      payload["publish_functional"].flag, payload["actor"] == "manager" else { return false }
                if let saved = replies["checkout:manager"]?["result"] {
                    return saved["operation_id"] == control["id"] && saved["detail"]["probe_id"] == payload["probe_id"]
                }
                // Reattached after restart. The owner must consent to all remaining work.
                return grants.isEmpty && payload["queued_task_version"].number != nil
            }
            return (task["version"] == version || pickedUp) && task["lifecycle"].oneOf("ready", "in_progress") &&
                task["project_id"].text == projectID && task.id == taskID && !task["archived"].flag &&
                task["workspace_mode"] == "main_checkout" && workflow["family"] == "trip" &&
                workflow["checkout_authorized"].flag && workflow["checkout_scope"] == checkout &&
                checkout["task_id"] == task["id"] && checkout["project_id"] == project["id"] &&
                checkout["checkout_root"] == project["repository_path"] &&
                checkout["repository_identity"] == project["repository_identity"] &&
                checkout["selection_revision"] == workflow["selection_revision"] &&
                checkout.has("scope_hash", "selection_hash", "configuration_hash", "writer_policy_hash") &&
                PreparationScope.team(task, in: project) == roles
        }
        guard model.task["version"] == version else { return false }
        if let draft {
            return !model.draftDetached && model.formStatus(draft.form) == .saved &&
                model.forms(.ticket).contains(draft.form)
        }
        let task = model.task
        guard task["project_id"].text == projectID, task["lifecycle"] == "backlog",
              !task["archived"].flag, task["active_attempt"].isNull,
              task["workspace_mode"].text == (main ? "main_checkout" : "isolated_worktree") else { return false }
        if writer != nil {
            return task["workflow"]["family"] == "single_agent" &&
                task["workflow"]["profile_revision_id"].text == profileID &&
                task["workflow"]["execution_config_revision_id"].text == configurationID
        }
        return task["workflow"]["family"] != "single_agent" && PreparationScope.team(task, in: model.project) == roles
    }

    func approved(_ grant: PreparationGrant) -> Bool { grants[grant.key] == grant }

    // Each accepted receipt authorizes at most one transition. No consent survives
    // a changed instance, a stopped preparation, or a different task.
    func permits(_ step: PreparationCommand) -> Bool {
        guard !blocked, requestID == nil, !step.id.isEmpty, replies[step.id] == nil else { return false }
        let body = step.body
        let command = body["kind"] == "workflow" ? body["command"] : body
        guard command["project_id"].isNull || command["project_id"].text == projectID else { return false }
        if let grant = step.grant {
            guard !grant.key.isEmpty, !grant.title.isEmpty, !grant.detail.isEmpty,
                  grants[grant.key] == nil || approved(grant) else { return false }
        }
        if checkingFolder {
            guard step.grant != nil, step.path == "/api/operation" else { return false }
            if command["kind"] == "role_resume" { return step.id == "checkout:start" && command["session_id"].present }
            return command["kind"] == "verify_main_checkout" && command["task_id"].text == taskID &&
                command["publish_functional"].flag && RunRole.tripOrder.contains(command["role"].text) &&
                command["expected_version"] == version
        }
        switch command["kind"].text {
        case "trip":
            if command["action"].oneOf("inspect_project", "begin_setup", "save_setup_draft", "prepare_runtime_admission") {
                return true
            }
            return step.grant != nil && command["action"].oneOf("revise_setup_draft", "stop_setup_manager", "change_setup_manager",
                                                               "authorize_setup_probes", "adopt_installation",
                                                               "authorize_runtime_admission", "publish_runtime_proof")
        case "prepare_profile_admission": return writer != nil
        case "save_execution_configuration", "save_agent_profile", "probe_profile_admission", "activate_profile_admission":
            return writer != nil && step.grant != nil
        case "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume", "role_resume":
            return writer == nil && step.grant != nil
        case "activate_task_profile", "make_ready":
            return draft == nil && step.grant != nil && command["task_id"].text == taskID && command["expected_version"] == version
        case "control":
            return writer != nil && step.grant != nil && command["action"].oneOf("run_next", "continue") &&
                command["task_id"].present && command["task_id"].text != taskID
        default: return false
        }
    }

    func record(_ step: PreparationCommand, response: J) {
        requestID = nil
        if let grant = step.grant { grants[grant.key] = grant }
        replies[step.id] = response
        if step.id == "queue", main, writer == nil {
            checkout = response["result"]["detail"]["checkout_authorization"]
            guard checkout.has("scope_hash"), checkout["scope_hash"] == step.body["checkout_authorization"]["scope_hash"] else {
                block("Check the task’s original folder access before starting.")
                return
            }
        }
        if step.body["kind"] == "activate_task_profile" || step.id == "queue" {
            guard let old = version.number, let new = response["result"]["version"].number,
                  old < Int64.max, new == old + 1 else {
                block("The task changed while checking the team. Review its settings.")
                return
            }
            version = .int(new)
        }
        waitingRevision = .null
    }

    func block(_ reason: String) {
        permission = nil
        writerSessionID = nil
        blocked = true
        status = reason
    }

    func cancel() {
        planning?.cancel()
        planning = nil
    }

    func advance(_ model: DesktopModel) {
        guard model.preparation === self, !blocked, !choosingChecks, planning == nil, !model.busy,
              !model.refreshing, model.confirmation == nil, !model.readOnly else { return }
        if (replies["queue"] != nil && !checkingFolder) || replies["checkout:start"] != nil {
            model.preparation = nil
            return
        }
        guard model.pending == nil, requestID == nil else {
            block("Check the last request before continuing. It won’t be sent again automatically.")
            return
        }
        guard selected(model) || checkingFolder else { return }
        guard current(model) else {
            block("The task or project changed. Check your choices and try again.")
            return
        }
        if checkingFolder {
            // current() accepted the exact claim and the previously authorized scope.
            version = model.state.row("tasks", taskID)["version"]
        }
        let revision = model.state["revision"]
        guard revision != waitingRevision else { return }
        let scope = PreparationScope(state: model.state, project: model.state.row("projects", projectID),
                                     task: draft == nil ? model.state.row("tasks", taskID) : .null,
                                     roles: roles, writer: writer, configurationID: configurationID,
                                     profileID: profileID, main: main, replies: replies, checks: checks)
        planning = Task { [weak self, weak model] in
            guard let self, let model else { return }
            defer {
                self.planning = nil
                if !Task.isCancelled && model.state["revision"] != revision { self.advance(model) }
            }
            do {
                let step = try await self.next(scope, model: model)
                guard !Task.isCancelled, model.preparation === self, !self.blocked,
                      self.current(model), model.state["revision"] == revision, !model.busy,
                      model.confirmation == nil, model.pending == nil else { return }
                self.permission = nil
                self.writerSessionID = nil
                switch step {
                case .ready:
                    if self.checkingFolder { model.preparation = nil }
                    else { self.block("Couldn’t verify this task. Check the agent settings.") }
                case .writer(let configuration, let profile):
                    guard let draft = self.draft, !configuration.isEmpty, !profile.isEmpty else {
                        self.block("Check the selected agent before continuing.")
                        return
                    }
                    model.preparation = nil
                    draft.complete(configuration, profile)
                case .send(let command):
                    self.status = command.title
                    if !self.selected(model), let grant = command.grant, !self.approved(grant) {
                        self.status = "Open this task to review the remaining checks."
                        return
                    }
                    model.submitPreparation(command, for: self)
                case .chooseChecks(let suggestions):
                    self.checkText = suggestions.joined(separator: "\n")
                    self.status = "How should AgentPane check this project?"
                    self.choosingChecks = true
                case .reviewPermission(let item):
                    self.permission = item
                    self.status = "The agent needs permission to continue."
                    self.waitingRevision = revision
                case .writerSession(let id, let text):
                    self.writerSessionID = id
                    self.status = text
                    self.waitingRevision = revision
                case .wait(let text):
                    self.status = text
                    self.waitingRevision = revision
                    if self.checkingFolder && scope.task["lifecycle"] == "ready" &&
                        scope.task["workflow"]["queued_checkout_actor"] == "manager" {
                        model.queuedFolderChecks[self.taskID] = self
                        model.preparation = nil
                    }
                case .blocked(let text): self.block(text)
                }
            } catch {
                if !Task.isCancelled && model.preparation === self && model.state["revision"] == revision {
                    self.block(error.localizedDescription)
                }
            }
        }
    }

    private func next(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
        if !reviewedFolder {
            let inspection = try await ProjectInspection.inspect(path: scope.project["repository_path"].text, model: model)
            if let issue = TicketFolderReview(key: folder, inspection: inspection).change(in: scope.project) {
                return .blocked(issue)
            }
            reviewedFolder = true
        }
        if checkingFolder { return try await nextCheckoutPreparation(scope, model: model) }
        if writer != nil {
            let step = try await nextWriterPreparation(scope, model: model)
            guard case .writer(let config, let profile) = step, draft == nil else { return step }
            guard config == configurationID, profile == profileID else {
                return .blocked("Your agent selection changed. Choose the agent again.")
            }
        } else {
            guard roles.count == RunRole.tripOrder.count, roles.values.allSatisfy(\.complete) else {
                return .blocked("Choose a complete team preset for this task.")
            }
            let team = try await nextTeamPreparation(scope, model: model)
            guard case .ready = team else { return team }
            let runtime = try await nextRuntimePreparation(scope, model: model)
            guard case .ready = runtime else { return runtime }
        }
        return scope.queueStep
    }
}

@MainActor
extension DesktopModel {
    // The host owns queue order. Wait for its actual claim before continuing
    // already approved checks, even if the user is viewing another project.
    func continuePreparation() {
        if preparation == nil && !ticketHasEdits && !busy && confirmation == nil && pending == nil && !readOnly {
            for id in queuedFolderChecks.keys.sorted() {
                let row = state.row("tasks", id)
                if row["lifecycle"] == "ready" && row["workflow"]["queued_checkout_actor"] == "manager" { continue }
                let next = queuedFolderChecks.removeValue(forKey: id)
                if row["lifecycle"] == "in_progress" {
                    preparation = next
                    break
                }
            }
        }
        preparation?.advance(self)
    }

    private var canStartPreparation: Bool {
        preparation == nil && pending == nil && !busy && confirmation == nil && !readOnly &&
            storageAvailable && !projectID.isEmpty && project.id == projectID && !project["archived"].flag
    }

    func prepareWriter(form: DesktopForm, writer: TicketRole, configurationID: String, profileID: String,
                       main: Bool, completion: @escaping (String, String) -> Void) {
        guard canStartPreparation, page == .tickets, let identity, writer.complete,
              form.scope.kind == .ticket, form.scope.taskID == taskID, resumeForm(form) != nil else {
            showError("Check the saved draft and agent before continuing.")
            return
        }
        preparation = TaskPreparation(identity: identity, project: project, task: task,
                                      draft: .init(form: form, complete: completion), writer: writer,
                                      configuration: configurationID, profile: profileID, main: main)
        preparation?.advance(self)
    }

    func prepareCreatedTask(_ id: String) {
        if let identity, !id.isEmpty { preparingCreation = (identity, projectID, id) }
    }

    func beginCreatedPreparationIfNeeded() {
        guard let (origin, project, id) = preparingCreation else { return }
        preparingCreation = nil
        guard identity == origin, projectID == project, taskID == id, task["lifecycle"] == "backlog" else { return }
        beginTaskPreparation()
    }

    func beginFolderPreparation() {
        guard canStartPreparation, queuedFolderChecks[taskID] == nil, let identity, page == .inbox || page == .tickets,
              !taskID.isEmpty, task.id == taskID, task["lifecycle"].oneOf("ready", "in_progress"),
              task["workspace_mode"] == "main_checkout", task["workflow"]["family"] == "trip",
              task["workflow"]["checkout_authorized"].flag, !task["workflow"]["checkout_scope"].isNull else {
            showError("Review this task’s original folder access first.")
            return
        }
        preparation = TaskPreparation(identity: identity, project: project, task: task, writer: nil,
                                      configuration: "", profile: "", main: true)
        preparation?.advance(self)
    }

    func beginTaskPreparation() {
        guard canStartPreparation, let identity, page == .inbox || page == .tickets,
              !taskID.isEmpty, task.id == taskID, task["project_id"].text == projectID,
              task["lifecycle"] == "backlog", task["active_attempt"].isNull, !task["archived"].flag,
              task["workspace_mode"].oneOf("main_checkout", "isolated_worktree") else {
            showError("Open a saved task and finish any pending request before preparing it.")
            return
        }
        let selection = task["workflow"]
        let configuration = selection["execution_config_revision_id"].text
        let profile = selection["profile_revision_id"].text
        var writer: TicketRole?
        if selection["family"] == "single_agent" {
            let execution = state["workflow_execution"].items.first { $0["project_id"].text == projectID }
            let saved = execution?["profiles"].items.first { $0["current_revision"].id == profile }
            let choice = TicketRole(saved?["current_revision"] ?? .null)
            guard choice.complete, !configuration.isEmpty, !profile.isEmpty else {
                showError("This agent has changed. Choose a current agent in Task settings.")
                return
            }
            writer = choice
        } else if !selection.isNull && selection["family"] != "trip" {
            showError("Choose a current workflow in Task settings.")
            return
        }
        preparation = TaskPreparation(identity: identity, project: project, task: task, writer: writer,
                                      configuration: configuration, profile: profile,
                                      main: task["workspace_mode"] == "main_checkout")
        preparation?.advance(self)
    }

    func stopPreparation() {
        preparation?.cancel()
        preparation = nil
    }
}

struct TaskPreparationBanner: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var run: TaskPreparation

    private var session: J? {
        let project = model.state.row("projects", run.projectID)
        let setup = project["trip"]["setup_operation_id"]
        let task = model.state.row("tasks", run.taskID)
        return model.state["active_sessions"].items.first { row in
            guard row["status"] == "running", !row.id.isEmpty else { return false }
            if run.checkingFolder { return row["task_id"].text == run.taskID }
            if task["workflow"]["family"] == "single_agent" {
                return run.waitingRevision == model.state["revision"] && row.id == run.writerSessionID
            }
            return setup.present && row["setup_operation_id"] == setup
        }
    }

    var body: some View {
        let revision = model.state["revision"]
        HStack(spacing: 12) {
            if run.blocked {
                Image(systemName: "exclamationmark.triangle").foregroundColor(.orange)
            } else if run.selected(model) && !run.choosingChecks {
                ProgressView().controlSize(.small)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: run.title).font(.headline).lineLimit(1)
                Text(verbatim: run.status).fixedSize(horizontal: false, vertical: true)
                if run.choosingChecks && run.selected(model) {
                    Text("Enter one test command per line. Keep only commands you trust. You’ll approve each check before it runs.")
                        .font(.callout).foregroundColor(.secondary)
                    TextEditor(text: $run.checkText).font(.body.monospaced()).frame(height: 64)
                        .accessibilityLabel("Project test commands")
                    if let issue = teamCheckIssue(run.commands) {
                        Text(verbatim: issue).foregroundColor(.orange)
                    }
                    Button("Use these checks") { run.useChecks(model) }
                        .disabled(teamCheckIssue(run.commands) != nil || !run.current(model) || model.busy)
                }
            }
            Spacer()
            if !run.selected(model), !run.taskID.isEmpty {
                Button("Return to task") {
                    model.openOverview(.inbox, revision: model.state["revision"].text,
                                       project: run.projectID, task: run.taskID)
                    if run.selected(model) { model.refresh() }
                }
            } else if let item = run.permission, run.waitingRevision == revision {
                Button("Review permission") {
                    guard model.preparation === run, run.current(model), run.permission == item,
                          model.state["revision"] == revision else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.openAttention(item["target"], id: item.id)
                }
            } else if let active = session {
                Button("Open session") {
                    guard model.preparation === run, run.current(model), session == active,
                          model.state["revision"] == revision else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.openOverview(.sessions, revision: revision.text,
                                       project: run.projectID, task: active["setup_operation_id"].isNull ? active["task_id"].text : "",
                                       session: active.id)
                }
            }
            Button(run.blocked ? "Dismiss" : "Stop preparing") { model.stopPreparation() }
                .disabled(model.busy || model.confirmation != nil)
                .help("Keep the draft and stop the next check. Sessions already running will continue.")
        }.padding(12)
    }
}
