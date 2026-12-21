import Foundation
import SwiftUI

func taskAccessIssue(main: Bool, providers: [String]) -> String? {
    if main {
        return "Original folder edits take effect immediately and need the usual prompts. Choose Separate workspace for full access."
    }
    if providers.contains("agy") {
        return "Antigravity may need folder trust. Use Codex or Claude for full access, or keep the usual prompts."
    }
    return nil
}

func taskAccessNotice(usesClaude: Bool) -> String {
    let trust = usesClaude
        ? "Claude Code may ask you to trust the test folder and project separately. "
        : ""
    return trust + "Startup scripts (hooks), your Mac or your organization may require approval when a session opens."
}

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
    var fullAccess = false
    var grants: [String: PreparationGrant] = [:]
    var runtimeBatch: RuntimeCheckBatch?
    var execution: J { state["workflow_execution"].items.first { $0["project_id"].text == project.id } ?? .null }
    var usesClaude: Bool { writer.map { $0.provider == "claude" } ?? roles.values.contains { $0.provider == "claude" } }
    var checkNotice: String { fullAccess ? "\n\n" + taskAccessNotice(usesClaude: usesClaude) : "" }
}

struct PreparationGrant: Equatable {
    let key: String
    let title: String
    let detail: String
    let runtimeVersions: [String]?
    var setupVersions: [String: String] = [:]
    var setupPreview: String?
    init(_ key: String, _ title: String, _ detail: String, runtimeVersions: [String]? = nil) {
        self.key = key
        self.title = title
        self.detail = detail
        self.runtimeVersions = runtimeVersions
    }

    var reviewDetail: String {
        guard !setupVersions.isEmpty else { return detail }
        let versions = setupVersions.map { WorkspaceTicket.providerName($0.key) + " · " + $0.value }
        return detail + "\n\n" + versions.sorted().joined(separator: "\n")
    }
}

struct PreparationCommand {
    let id: String
    let title: String
    let body: J
    let path: String
    var grant: PreparationGrant?
    var runtimeBatch: RuntimeCheckBatch?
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
    case session(String, String)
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

    var taskAccessStep: PreparationStep {
        let access = task["task_access"]
        guard access["state"] == "available", access["scope_hash"].present, access["folder"].text.hasPrefix("/"),
              case .array(let agents) = access["agents"], agents.count == (writer == nil ? RunRole.tripOrder.count : 1),
              agents.allSatisfy(\.present),
              case .array(let checks) = access["checks"], checks.allSatisfy(\.present) else {
            let reason = access["reason"].present ? access["reason"].text : "Couldn’t verify full access for this task."
            return .blocked(reason + " The task stays in Drafts. Choose Prepare and queue for the usual prompts.")
        }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        guard queue.canQueue else { return .blocked(queue.progress.message) }
        let authority = writer == nil
            ? "AgentPane approves the plan after independent review. Only the Implementer can edit files. Other roles stay read-only."
            : "The selected agent can edit files in this workspace."
        let criteria = task.additionalTaskCriteria.map { "• " + $0.text }.joined(separator: "\n")
        let details = [
            "Full access for this task · " + task["title"].text,
            "Starts when eligible, even if automatic start is off. Work, checks, resumes and reviewer-requested repairs can use quota without asking again.",
            "Separate workspace · " + access["folder"].text,
            usesClaude ? "Before stepping away, check folder trust in Claude Code. The team’s test folder can be different from this project.\nProject · " + project["repository_path"].text : "",
            authority + " Agents can run commands within their existing restrictions. The Mac and provider still control network access.",
            "Pause or revoke access on the task. Access ends at review or cancellation. You decide whether to accept, apply or publish changes.",
            "Open Decisions for failed checks or Watch for folder trust and hook prompts. Sign in through your usual CLI. Your Mac or organization may require approval when work starts.",
            agents.map(\.text).joined(separator: "\n"),
            checks.isEmpty ? "No project checks selected." :
                "These checks run on your Mac outside the agent’s sandbox. They can use the network and run scripts the agent changes. Only allow commands you trust.\n\n" +
                checks.map(\.text).joined(separator: "\n\n"),
            task["description"].text, criteria
        ]
        let grant = PreparationGrant("task-access", "Authorize and queue", details.filter { !$0.isEmpty }.joined(separator: "\n\n"))
        let command = task.taskCommand("authorize_task_access", ["scope_hash": access["scope_hash"]])
        return .send(PreparationCommand("queue", "Authorizing this task", command, grant: grant))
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
    var draftFormID: UUID? { draft?.form.id }
    private let roles: [String: TicketRole]
    private let writer: TicketRole?
    private let configurationID: String
    private let profileID: String
    private let main: Bool
    let fullAccess: Bool
    private var version: J
    private var checkout: J = .null
    var checkingFolder: Bool { !checkout.isNull }
    private var replies: [String: J] = [:]
    private var grants: [String: PreparationGrant] = [:]
    private var runtimeBatch: RuntimeCheckBatch?
    private var approvedRuntimeVersions: [String]?
    var offersAccessChecks = false
    @Published var automaticallyCheckAccess = false
    private var planning: Task<Void, Never>?
    private var reviewedFolder = false
    private var inspectedTeam = false
    fileprivate private(set) var waitingRevision: J = .null
    var requestID: UUID?
    @Published private(set) var status = "Checking what this task needs…"
    @Published private(set) var permission: J?
    @Published private(set) var waitingSession: J?
    @Published private(set) var needsReview = false
    @Published private(set) var blocked = false
    @Published var checkText = ""
    @Published private(set) var choosingChecks = false
    private var checks: [String]?

    var commands: [String] {
        checkText.components(separatedBy: .newlines).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
    }

    func useChecks(_ model: DesktopModel) {
        guard choosingChecks, teamCheckIssue(commands) == nil, selected(model), current(model) else { return }
        checks = commands
        choosingChecks = false
        advance(model)
    }

    init(identity: DesktopIdentity, project: J, task: J, draft: WriterDraft? = nil,
         writer: TicketRole?, configuration: String, profile: String, main: Bool, fullAccess: Bool = false) {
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
        self.fullAccess = fullAccess
        self.roles = writer == nil ? PreparationScope.team(task, in: project) : [:]
        if draft == nil && writer == nil && main && task["lifecycle"].oneOf("ready", "in_progress") {
            self.checkout = task["workflow"]["checkout_scope"]
        }
        self.title = draft == nil ? task["title"].text : "Single agent"
    }

    func owns(_ form: DesktopForm) -> Bool {
        if let draft { return draft.form.id == form.id }
        return !taskID.isEmpty && form.scope.taskID == taskID && form.scope.projectID == projectID
    }

    func selected(_ model: DesktopModel) -> Bool {
        guard model.projectID == projectID, model.taskID == taskID else { return false }
        if let draft { return model.page == .tickets && model.editingTicketID == draft.form.id }
        return !model.ticketHasEdits && (model.page == .inbox || model.page == .tickets)
    }

    func current(_ model: DesktopModel) -> Bool {
        let project = model.state.row("projects", projectID)
        guard model.identity == identity, !model.readOnly, project.id == projectID, !project["archived"].flag,
              model.state["incarnation"].text == identity.incarnation,
              TicketFolderReview.binding(project, model.identity) == folder else { return false }
        // The form completion writes back to a specific open editor. Saved tasks,
        // in contrast, are bound to service rows and can outlive the selection.
        if let draft {
            return selected(model) && model.task["version"] == version && !model.draftDetached &&
                model.formStatus(draft.form) == .saved && model.forms(.ticket).contains(draft.form)
        }
        let task = model.state.row("tasks", taskID)
        guard !taskID.isEmpty, task.id == taskID, task["project_id"].text == projectID, !task["archived"].flag else {
            return false
        }
        if checkingFolder {
            let workflow = task["workflow"]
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
                task["workspace_mode"] == "main_checkout" && workflow["family"] == "trip" &&
                workflow["checkout_authorized"].flag && workflow["checkout_scope"] == checkout &&
                checkout["task_id"] == task["id"] && checkout["project_id"] == project["id"] &&
                checkout["checkout_root"] == project["repository_path"] &&
                checkout["repository_identity"] == project["repository_identity"] &&
                checkout["selection_revision"] == workflow["selection_revision"] &&
                checkout.has("scope_hash", "selection_hash", "configuration_hash", "writer_policy_hash") &&
                PreparationScope.team(task, in: project) == roles
        }
        guard task["version"] == version, task["lifecycle"] == "backlog", task["active_attempt"].isNull,
              task["workspace_mode"].text == (main ? "main_checkout" : "isolated_worktree") else { return false }
        if writer != nil {
            return task["workflow"]["family"] == "single_agent" &&
                task["workflow"]["profile_revision_id"].text == profileID &&
                task["workflow"]["execution_config_revision_id"].text == configurationID
        }
        return task["workflow"]["family"] != "single_agent" && PreparationScope.team(task, in: project) == roles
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
        case "authorize_task_access":
            return fullAccess && !main && draft == nil && step.id == "queue" &&
                step.grant?.key == "task-access" && grants["task-access"] == nil &&
                command["task_id"].text == taskID && command["expected_version"] == version && command["scope_hash"].present
        case "activate_task_profile", "make_ready":
            if fullAccess && command["kind"] == "make_ready" { return false }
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
        if let batch = step.runtimeBatch { runtimeBatch = batch }
        replies[step.id] = response
        if step.body["action"] == "adopt_installation", offersAccessChecks && automaticallyCheckAccess {
            approvedRuntimeVersions = step.grant?.runtimeVersions
            inspectedTeam = false
        }
        offersAccessChecks = false
        automaticallyCheckAccess = false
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
        requestID = nil
        permission = nil
        waitingSession = nil
        needsReview = false
        blocked = true
        status = reason
    }

    func cancel() {
        planning?.cancel()
        planning = nil
    }

    // A team-save opt-in can cover a single matching batch. Each actual
    // launch still needs that batch's exact admission and scope hash.
    private func prepareConsent(_ command: PreparationCommand) {
        automaticallyCheckAccess = false
        guard let grant = command.grant, !main, writer == nil, draft == nil else { return }
        offersAccessChecks = command.body["action"] == "adopt_installation" && grant.runtimeVersions != nil
        guard let versions = approvedRuntimeVersions else { return }
        approvedRuntimeVersions = nil
        guard command.body["kind"] == "trip", command.body["action"] == "authorize_runtime_admission",
              grant.runtimeVersions == versions, versions.count == RunRole.tripOrder.count,
              grant.key.hasPrefix("runtime:"), grants[grant.key] == nil else { return }
        grants[grant.key] = grant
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
        guard current(model) else {
            block("The task or project changed. Check your choices and try again.")
            return
        }
        if checkingFolder {
            // current() accepted the exact claim and the previously authorized scope.
            version = model.state.row("tasks", taskID)["version"]
        }
        let revision = model.state["revision"]
        guard revision != waitingRevision || (needsReview && selected(model)) else { return }
        let scope = PreparationScope(state: model.state, project: model.state.row("projects", projectID),
                                     task: draft == nil ? model.state.row("tasks", taskID) : .null,
                                     roles: roles, writer: writer, configurationID: configurationID,
                                     profileID: profileID, main: main, replies: replies, checks: checks, fullAccess: fullAccess,
                                     grants: grants, runtimeBatch: runtimeBatch)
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
                self.waitingSession = nil
                self.needsReview = false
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
                    self.prepareConsent(command)
                    if !self.selected(model), let grant = command.grant, !self.approved(grant) {
                        self.status = command.id == "queue"
                            ? "Checks passed. Return to the task to review it before adding it to To do."
                            : "Return to the task to review the next step."
                        self.needsReview = true
                        self.waitingRevision = revision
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
                case .session(let id, let text):
                    self.waitingSession = scope.state.row("active_sessions", id)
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
            } catch is CancellationError {
                // A navigation change cancels selection-bound reads. The next
                // refresh can plan again. Submitted requests never retry here.
                return
            } catch {
                if !Task.isCancelled && model.preparation === self && model.state["revision"] == revision {
                    self.block(error.localizedDescription)
                }
            }
        }
    }

    private func teamAccessIssue(_ model: DesktopModel) async throws -> String? {
        let profiles = RunRole.tripOrder.compactMap { roles[$0]?.config }
        let preview = try await RuntimeInspection.inspect(profiles, model: model)
        let local = RuntimeInspection(preview: preview, fullAccess: fullAccess)
        if approvedRuntimeVersions != nil {
            let setupID = model.state.row("projects", projectID)["trip"]["setup_operation_id"].text
            if !preview["preview_hash"].present ||
                grants["team-checks-" + setupID]?.setupPreview != preview["preview_hash"].text {
                approvedRuntimeVersions = nil
            }
        }
        for (role, profile) in zip(RunRole.tripOrder, profiles) {
            let installation = local.installation(profile)
            if let issue = local.issue(profile) {
                return role.roleTitle + " · " + issue
            }
            if role == "manager", let issue = managerTerminalIssue(installation) { return issue }
        }
        inspectedTeam = true
        return nil
    }

    private func next(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
        if fullAccess {
            let providers = writer.map { [$0.provider] } ?? roles.values.map(\.provider)
            if let issue = taskAccessIssue(main: main, providers: providers) { return .blocked(issue) }
            let access = scope.task["task_access"]
            guard access["state"].oneOf("available", "needs_preparation") else {
                let reason = access["reason"].present ? access["reason"].text : "Full access isn’t available."
                return .blocked(reason + " Choose Prepare and queue for the usual prompts.")
            }
        }
        let firstInspection = !reviewedFolder
        if writer == nil && !checkingFolder {
            guard roles.count == RunRole.tripOrder.count, roles.values.allSatisfy(\.complete) else {
                return .blocked("Choose a complete team preset for this task.")
            }
            if fullAccess && firstInspection, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
        }
        if firstInspection {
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
            let team = try await nextTeamPreparation(scope, model: model)
            guard case .ready = team else { return team }
            // An already active team can skip setup entirely. Inspect local CLI
            // eligibility once before asking for task-specific runtime evidence.
            if !inspectedTeam, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
            let runtime = try await nextRuntimePreparation(scope, model: model)
            // Preparing the admission can span refreshes. Compare the selected
            // files again before using the team's one-time paid consent.
            if approvedRuntimeVersions != nil, case .send(let command) = runtime,
               command.body["action"] == "authorize_runtime_admission",
               let issue = try await teamAccessIssue(model) { return .blocked(issue) }
            guard case .ready = runtime else { return runtime }
            // Recheck after paid setup if this took more than one turn.
            if fullAccess && !firstInspection, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
        }
        return fullAccess ? scope.taskAccessStep : scope.queueStep
    }
}

@MainActor
extension DesktopModel {
    // The host owns queue order. Wait for its actual claim before continuing
    // already approved checks, even if the user is viewing another project.
    func continuePreparation() {
        if preparation == nil && !busy && confirmation == nil && pending == nil && !readOnly {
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
        guard canStartPreparation, page == .tickets, editingTicketID == form.id, let identity, writer.complete,
              form.scope.kind == .ticket, form.scope.taskID == taskID, resumeForm(form) != nil else {
            showError("Check the saved draft and agent before continuing.")
            return
        }
        preparation = TaskPreparation(identity: identity, project: project, task: task,
                                      draft: .init(form: form, complete: completion), writer: writer,
                                      configuration: configurationID, profile: profileID, main: main)
        preparation?.advance(self)
    }

    func prepareCreatedTask(_ id: String, fullAccess: Bool = false) {
        if let identity, !id.isEmpty { preparingCreation = (identity, projectID, id, fullAccess) }
    }

    func beginCreatedPreparationIfNeeded() {
        guard let (origin, project, id, fullAccess) = preparingCreation else { return }
        preparingCreation = nil
        guard identity == origin, projectID == project, taskID == id, task["lifecycle"] == "backlog" else { return }
        beginTaskPreparation(fullAccess: fullAccess)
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

    func beginTaskPreparation(fullAccess: Bool = false) {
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
                                      main: task["workspace_mode"] == "main_checkout", fullAccess: fullAccess)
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
        guard let previous = run.waitingSession, !previous.id.isEmpty, run.current(model) else { return nil }
        let row = model.state.row("active_sessions", previous.id)
        guard row["status"] == "running", row.matches(previous, "task_id", "attempt_id", "role_generation_id", "transcript_epoch"),
              row["setup_operation_id"] == previous["setup_operation_id"],
              row["runtime_admission_id"] == previous["runtime_admission_id"] else { return nil }
        return row
    }

    private func open(_ active: J, revision: J, watch: WatchBinding?) {
        guard model.preparation === run, session == active, model.state["revision"] == revision else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let task = active["setup_operation_id"].isNull ? active["task_id"].text : ""
        model.openOverview(.sessions, revision: revision.text, project: run.projectID, task: task, session: active.id)
        if model.page == .sessions, model.projectID == run.projectID, model.sessionID == active.id,
           model.target.isNull, model.terminalOwner.isEmpty { model.requestedWatch = watch }
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 15)) { context in
            banner(now: context.date)
        }
    }

    private func banner(now: Date) -> some View {
        let revision = model.state["revision"]
        let active = session
        let watch = active.flatMap { model.preparationWatch($0, projectID: run.projectID) }
        let prompt = active.flatMap { preparationPrompt($0, now: now) }
        return HStack(spacing: 12) {
            if run.blocked || run.needsReview || run.permission != nil || prompt != nil {
                Image(systemName: "exclamationmark.triangle").foregroundColor(.orange)
            } else if !run.choosingChecks {
                ProgressView().controlSize(.small)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: run.title).font(.headline).lineLimit(1)
                Text(verbatim: run.status).fixedSize(horizontal: false, vertical: true)
                if let prompt {
                    Text(verbatim: prompt).foregroundColor(.orange).font(.callout)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if run.choosingChecks && run.selected(model) {
                    Text(run.fullAccess
                         ? "Enter one trusted command per line. You’ll review them together before authorizing this task."
                         : "Enter one test command per line. Keep only commands you trust. You’ll approve each check before it runs.")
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
            }
            if let item = run.permission, run.waitingRevision == revision {
                Button("Review permission") {
                    guard model.preparation === run, run.current(model), run.permission == item,
                          model.state["revision"] == revision else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.openAttention(item["target"], id: item.id)
                }
            } else if let active {
                Button(watch == nil ? "Open session" : watch?.interactive == true ? "Open terminal" : "Watch activity") {
                    open(active, revision: revision, watch: watch)
                }
            }
            Button(run.blocked ? "Dismiss" : "Stop preparing") { model.stopPreparation() }
                .help("Keep the draft and stop the next check. Sessions already running will continue.")
        }.padding(12).disabled(model.busy || model.confirmation != nil)
    }
}

func preparationPrompt(_ session: J, now: Date = Date()) -> String? {
    let prompt = session["native_prompt"]
    guard session["status"] == "running", session["input_control"].isNull, !prompt["dismissed"].flag else { return nil }
    let provider = WorkspaceTicket.providerName(session["provider"].text)
    if !prompt.isNull {
        guard session.promptMatchesCurrentRun else {
            return "This notice belongs to an earlier run. Review the current session."
        }
        return "\(provider) is waiting for your response. Review the request to continue."
    }
    if session["provider"].oneOf("claude", "agy"), session["readiness"] == "unknown",
       session["native_turn"]["accepted_hook_event_id"].isNull {
        return "\(provider) may be asking you to trust a folder. Check the terminal and verify the path before answering."
    }
    if let updated = session["updated_at"].timestampDate, now.timeIntervalSince(updated) >= 120 {
        return "No update from \(provider) for at least two minutes. Check the session for a prompt or a connection problem."
    }
    return nil
}
