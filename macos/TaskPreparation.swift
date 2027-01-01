import Foundation
import SwiftUI

let tripReviewTerms = "New TRIP tasks include up to five automatic plan reviews, five code reviews and one fresh final review. One final repair includes a retained recheck and a fresh final follow-up. These calls can use credits. Later runs share unused allowances. Review limits and exceptions in Decisions."
let providerPromptNotice = "Full access covers Argus Prime’s approvals for this task. Your provider may still ask you to sign in, trust a folder or approve a tool. Check Watch for prompts when a session starts or goes quiet, even if you receive no notification."
private let limitedPromptNotice = "These permissions cover only the choices you review for this task. Your provider may still ask you to sign in, trust a folder or approve a tool. Check Watch for prompts when a session starts or goes quiet."

func taskAccessIssue(providers: [String]) -> String? {
    if providers.contains("agy") {
        return "Antigravity may need folder trust. Use Codex or Claude for full access, or keep the usual prompts."
    }
    return nil
}

func taskAccessNotice(usesClaude: Bool, limited: Bool = false) -> String {
    let trust = usesClaude
        ? "Claude Code may ask you to trust the test folder and project separately. "
        : ""
    let notice = limited ? limitedPromptNotice : providerPromptNotice
    return notice + " " + trust + "Startup scripts (hooks), your Mac or your organization may also require approval."
}

struct TaskChoices: Equatable {
    enum Start: String { case queue = "follow_queue", eligible = "when_eligible" }
    enum Commands: String { case ordinary, covered }
    enum Checks: String { case ask, reviewed }
    enum Progression: String { case manual, trip = "reviewed_trip" }
    enum Completion: String { case person = "human", local, fullAccess = "local_with_full_access" }

    var start = Start.queue
    var commands = Commands.ordinary
    var checks = Checks.ask
    var progression = Progression.manual
    var completion = Completion.person

    static let usual = Self()
    static let fullWithLocalDecision = Self(start: .eligible, commands: .covered, checks: .reviewed,
                                            progression: .trip, completion: .fullAccess)

    var value: J {
        ["start": .string(start.rawValue), "commands": .string(commands.rawValue), "checks": .string(checks.rawValue),
         "progression": .string(progression.rawValue), "completion": .string(completion.rawValue)]
    }
    var needsReview: Bool { self != .usual }
    var includesFullAccess: Bool { completion == .fullAccess }

    func applicable(single: Bool) -> Self {
        guard single else { return self }
        if includesFullAccess { return .usual }
        var kept = self
        kept.progression = .manual
        kept.completion = .person
        return kept
    }

    func allowed(single: Bool) -> Bool {
        applicable(single: single) == self && (!includesFullAccess || self == .fullWithLocalDecision)
    }

    func summary(single: Bool) -> String {
        if includesFullAccess { return "Full access with a separate local decision" }
        guard needsReview else { return "Usual prompts" }
        var lines = [start == .eligible ? "Starts when eligible, even in Manual mode" : "Follows the project queue",
                     commands == .covered ? "Eligible agent commands allowed" : "Agent commands use the usual prompts",
                     checks == .reviewed ? "Reviewed checks can run" : "Checks ask first"]
        if !single {
            lines.append(progression == .trip ? "Continues after independent plan review" : "You approve the plan and file changes")
            lines.append(completion == .local ? "Argus Prime can accept the result on this Mac" : "You review the result")
        }
        return lines.joined(separator: " · ")
    }
}

extension TaskChoices {
    init?(_ value: J) {
        guard value.fields.count == 5,
              let start = Start(rawValue: value["start"].text),
              let commands = Commands(rawValue: value["commands"].text),
              let checks = Checks(rawValue: value["checks"].text),
              let progression = Progression(rawValue: value["progression"].text),
              let completion = Completion(rawValue: value["completion"].text) else { return nil }
        self.init(start: start, commands: commands, checks: checks, progression: progression, completion: completion)
    }
}

private extension J {
    var singleAgent: Bool { self["workflow"]["family"] == "single_agent" }
    var isScopeHash: Bool { text.range(of: "^[a-f0-9]{64}$", options: .regularExpression) != nil }
}

extension J {
    func defaultChoices(single: Bool) -> TaskChoices {
        guard let choices = TaskChoices(self["settings"]["task_permissions"][single ? "single_agent" : "trip"]),
              !choices.includesFullAccess else { return .usual }
        return choices.applicable(single: single)
    }

    var savedChoices: TaskChoices? { TaskChoices(self["task_access"]["consent"]["choices"]) }

    var limitedAccess: Bool { !self["choices"].isNull || !self["status"].isNull }
    var accessTitle: String {
        guard limitedAccess else { return "Full access" }
        return TaskChoices(self["choices"])?.includesFullAccess == true ? "Full access with a separate local decision" : "Task permission"
    }
    var startsInManual: Bool {
        self["state"] == "active" && (limitedAccess ? self["starts_in_manual"].flag : true)
    }
    var coversChecks: Bool {
        self["state"] == "active" && (!limitedAccess || TaskChoices(self["choices"])?.checks == .reviewed)
    }
    var continuesTrip: Bool {
        self["state"] == "active" && (!limitedAccess || TaskChoices(self["choices"])?.progression == .trip)
    }
    var waitsForStart: Bool {
        self["state"] == "active" && TaskChoices(self["choices"])?.start == .queue && self["starts_in_manual"] == false
    }
    var pendingLocalDecision: Bool { self["pending_decision"]["grant_id"].present }
    var revocableGrant: J {
        self["state"].oneOf("active", "blocked") ? self["grant_id"] : self["pending_decision"]["grant_id"]
    }

    var serviceAcceptanceDate: Date? {
        let attempt = self["active_attempt"], status = self["task_access"]["status"]
        guard has("id", "project_id"), self["lifecycle"] == "done", attempt["status"] == "done",
              attempt["id"].present, attempt["human_acceptance_at"].isNull,
              self["workflow"].isNull || self["workflow"]["family"] == "trip",
              workspaceCurrent, self["workspace_mode"] == "isolated_worktree",
              status["state"] == "accepted_locally" else { return nil }
        return status["decided_at"].timestampDate
    }

    var acceptedByService: Bool { serviceAcceptanceDate != nil }

    var accessStatus: String? {
        let status = self["status"]
        let reason = status["message"].present ? " " + status["message"].text : ""
        switch status["state"].text {
        case "waiting": return waitsForStart ? "Authorized. Waiting for the queue or your Start." : "Authorized. Waiting to start."
        case "active": return "Argus Prime is using this permission for the current work."
        case "advancing": return "Argus Prime is moving this task to its next reviewed step."
        case "paused": return "This task is paused. Its permission is still in place."
        case "blocked": return "This permission needs your attention." + reason
        case "deciding": return "Argus Prime is checking the result for local acceptance."
        case "accepted_locally": return "Argus Prime accepted this result on this Mac. It wasn’t published or merged."
        case "declined": return "Argus Prime declined local acceptance." + reason + " Review the result yourself."
        case "withdrawn": return "This permission was withdrawn. The usual prompts apply."
        case "expired": return "This permission ended. The usual prompts apply."
        default: return nil
        }
    }

    func reviewedConsent(for choices: TaskChoices) -> J? {
        let consent = self["task_access"]["consent"], place = consent["workspace"], terms = consent["terms"]
        guard consent["state"] == "available", TaskChoices(consent["choices"]) == choices,
              choices.needsReview, choices.allowed(single: singleAgent), self["workspace_mode"] == "isolated_worktree",
              consent["scope_hash"].isScopeHash, consent["task_version"] == self["version"],
              place["folder"].text.hasPrefix("/"), place.has("starting_branch", "starting_commit", "task_branch"),
              case .array(let agents) = consent["agents"], agents.count == (singleAgent ? 1 : RunRole.tripOrder.count),
              agents.allSatisfy({ $0.has("provider", "model") }),
              case .array(let checks) = consent["checks"],
              checks.allSatisfy({ $0.has("id", "label", "command", "folder") && $0["timeout_seconds"].number != nil }),
              checks.isEmpty || terms["check_risk"].present,
              terms.has("start", "commands", "checks", "completion", "credits", "duration"),
              singleAgent || terms["progression"].present,
              terms["full_access"].present == choices.includesFullAccess,
              case .array(let limits) = terms["limits"], case .array(let stops) = terms["stops"],
              !limits.isEmpty, !stops.isEmpty, (limits + stops).allSatisfy(\.present),
              terms["next_decision"]["owner"].oneOf("person", "service"), terms["next_decision"]["decision"].present
        else { return nil }
        return consent
    }

    func matchesConsent(_ command: J) -> Bool {
        guard let choices = TaskChoices(command["choices"]), let consent = reviewedConsent(for: choices) else { return false }
        return command["task_id"] == self["id"] && command["expected_version"] == consent["task_version"] &&
            command["scope_hash"] == consent["scope_hash"] &&
            command["starting_commit"] == consent["workspace"]["starting_commit"]
    }

    func consentDetail(_ consent: J) -> String {
        let place = consent["workspace"], terms = consent["terms"]
        let checks = consent["checks"].items.map(\.reviewedCheck)
        let owner = terms["next_decision"]["owner"] == "service" ? "Argus Prime" : "You"
        var lines = [self["title"].text, terms["full_access"].text]
        lines.append("Separate workspace · " + place["folder"].text)
        lines.append("Starting branch · " + place["starting_branch"].text)
        lines.append("Starting commit · " + place["starting_commit"].text)
        lines.append("Task branch · " + place["task_branch"].text)
        lines.append(consent["agents"].items.map(\.reviewedAgent).joined(separator: "\n"))
        lines.append("Start\n" + terms["start"].text)
        lines.append("Agent commands\n" + terms["commands"].text)
        lines.append("Checks\n" + terms["checks"].text)
        if checks.isEmpty { lines.append("No project checks selected.") }
        else { lines += [terms["check_risk"].text] + checks }
        if !singleAgent { lines.append("TRIP steps\n" + terms["progression"].text) }
        lines.append("Result\n" + terms["completion"].text)
        lines.append("Next decision · " + owner + "\n" + terms["next_decision"]["decision"].reviewedDecision)
        lines += [terms["credits"].text, terms["duration"].text]
        lines.append("Limits\n" + terms["limits"].bullets)
        lines.append("What stops this work\n" + terms["stops"].bullets)
        lines += [self["description"].text, J.array(additionalTaskCriteria).bullets]
        return lines.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }
}

private extension J {
    var bullets: String { items.map { "• " + $0.text }.joined(separator: "\n") }

    var reviewedAgent: String {
        let role = self["role"].present ? self["role"].text.roleTitle : "Agent"
        let parts = [role, WorkspaceTicket.providerName(self["provider"].text), self["model"].text, self["effort"].text]
        return parts.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    var reviewedCheck: String {
        var lines = [self["label"].text, self["command"].text]
        if self["executable"].present { lines.append("Program · " + self["executable"].text) }
        let arguments = self["arguments"].items
        if !arguments.isEmpty { lines.append("Arguments\n" + J.array(arguments).bullets) }
        if self["shell_command"].present { lines.append("Shell command · " + self["shell_command"].text) }
        lines.append("Folder · " + self["folder"].text)
        lines.append("Time limit · \(self["timeout_seconds"].number ?? 0) seconds")
        return lines.joined(separator: "\n")
    }

    var reviewedDecision: String {
        switch text {
        case "approve_plan": return "Approve the plan"
        case "accept_locally": return "Accept the result on this Mac when every requirement passes"
        case "review_result": return "Review the result"
        default: return desktopWords(text)
        }
    }
}

struct TaskPermissionPicker: View {
    @Environment(\.studio) private var studio
    @Binding var choices: TaskChoices
    let single: Bool
    var allowsFullAccess = true

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if !choices.includesFullAccess {
                Picker("When to start", selection: $choices.start) {
                    Text("Follow the project queue").tag(TaskChoices.Start.queue)
                    Text("When eligible, even in Manual mode").tag(TaskChoices.Start.eligible)
                }
                Toggle("Allow eligible agent commands in the separate workspace", isOn: Binding(
                    get: { choices.commands == .covered }, set: { choices.commands = $0 ? .covered : .ordinary }))
                Toggle("Run the reviewed project checks without asking again", isOn: Binding(
                    get: { choices.checks == .reviewed }, set: { choices.checks = $0 ? .reviewed : .ask }))
                if !single {
                    Toggle("Continue after an independent review approves the plan", isOn: Binding(
                        get: { choices.progression == .trip }, set: { choices.progression = $0 ? .trip : .manual }))
                    Picker("Who accepts the result", selection: $choices.completion) {
                        Text("You review the result").tag(TaskChoices.Completion.person)
                        Text("Argus Prime, when every requirement passes").tag(TaskChoices.Completion.local)
                    }
                }
            }
            if !single && allowsFullAccess {
                Toggle("Full access with a separate local decision", isOn: Binding(
                    get: { choices.includesFullAccess }, set: { choices = $0 ? .fullWithLocalDecision : .usual }))
                if choices.includesFullAccess {
                    Text("Includes every permission above and can resume after an interruption. Argus Prime decides on the result separately.")
                        .font(studio.secondary).foregroundColor(studio.muted)
                }
            }
            if single {
                Text("You review every Single agent result.").font(studio.secondary).foregroundColor(studio.muted)
            } else if choices.completion != .person {
                Text("Local acceptance stays on this task’s branch. Pushing and merging are separate decisions.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
        }.fixedSize(horizontal: false, vertical: true)
    }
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
    var guides: [String]? = nil
    var fullAccess = false
    var choices: TaskChoices? = nil
    var needsGrant: Bool { fullAccess || choices != nil }
    var grants: [String: PreparationGrant] = [:]
    var runtimeBatch: RuntimeCheckBatch?
    var projectSetup = false
    var paidTests = false
    var replacement: ReplacementCheck?
    var execution: J { state["workflow_execution"].items.first { $0["project_id"].text == project.id } ?? .null }
    var usesClaude: Bool { writer.map { $0.provider == "claude" } ?? roles.values.contains { $0.provider == "claude" } }
    var accessNotice: String { taskAccessNotice(usesClaude: usesClaude, limited: choices != nil) }
    var checkNotice: String { needsGrant ? "\n\n" + accessNotice : "" }

    func teamSetups(matching id: J) -> [J] {
        state["trip_setups"].items.filter {
            $0["project_id"] == project["id"] && (id.isNull
                ? !["aborted", "superseded"].contains($0["state"].text) : $0["setup_operation_id"] == id)
        }
    }

    var reviewedSetup: J {
        if writer != nil { return execution["configurations"].items.first ?? .null }
        let id = project["trip"]["setup_operation_id"]
        let rows = teamSetups(matching: id)
        guard rows.count == 1, let setup = rows.first, !id.isNull || setup.hasStaleTeamGuides(in: project) else { return .null }
        return setup
    }

    var reviewBinding: [J] {
        let setup = reviewedSetup
        if writer != nil { return [project["version"], setup["id"], setup["content_hash"]] }
        return [project["version"], project["trip"]["setup_operation_id"], setup["setup_operation_id"], setup["state"],
                setup["proposal_hash"], setup["agents_file"], setup["proposal"]["guidance"], setup["guidance_base_revision"]]
    }
}

struct PreparationPresentation: Equatable {
    struct Point: Equatable {
        let symbol: String
        let title: String
        let detail: String
    }

    let heading: String
    let button: String
    var usage: String? = nil
    var points: [Point] = []
    var roster: String? = nil
    var explainTrip = false
}

struct PreparationGrant: Equatable {
    let key: String
    let title: String
    let detail: String
    var setupVersions: [String: String] = [:]
    var setupPreview: String?
    var paidSetupRoles: [String] = []
    let presentation: PreparationPresentation?

    init(_ key: String, _ title: String, _ detail: String, presentation: PreparationPresentation? = nil) {
        self.presentation = presentation
        self.key = key
        self.title = title
        self.detail = detail
    }

    var reviewDetail: String {
        guard !setupVersions.isEmpty else { return detail }
        let versions = setupVersions.map { WorkspaceTicket.providerName($0.key) + " · " + $0.value }
        return detail + "\n\n" + versions.sorted().joined(separator: "\n")
    }

    var recoveryDetail: String {
        guard let presentation else { return reviewDetail }
        var sections = [presentation.heading]
        if let usage = presentation.usage { sections.append(usage) }
        sections.append(reviewDetail)
        for point in presentation.points {
            sections.append(point.title + "\n" + point.detail)
        }
        if let roster = presentation.roster, !roster.isEmpty {
            sections.append("Roles and assignments\n" + roster)
        }
        return sections.joined(separator: "\n\n")
    }
}

struct PreparationCommand {
    let id: String
    let title: String
    let body: J
    let path: String
    var grant: PreparationGrant?
    var runtimeBatch: RuntimeCheckBatch?
    var writerControl: WriterControl?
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
    case wait(String, role: String? = nil)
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
        if let issue = task.savedRunIssue(in: state, project: project) { return .blocked(issue) }
        let access = task["task_access"]
        guard access["state"] == "available", access["scope_hash"].present, access["folder"].text.hasPrefix("/"),
              case .array(let agents) = access["agents"], agents.count == (writer == nil ? RunRole.tripOrder.count : 1),
              agents.allSatisfy(\.present),
              case .array(let checks) = access["checks"], checks.allSatisfy(\.present) else {
            let reason = access["reason"].present ? access["reason"].text : "Couldn’t verify full access for this task."
            return .blocked(reason + " The task stays in Drafts. Choose Queue task for the usual prompts.")
        }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        guard queue.canQueue else { return .blocked(queue.progress.message) }
        let authority = writer == nil
            ? "Argus Prime approves the plan after independent review. Only the Implementer can edit files. Other roles stay read-only."
            : "The selected agent can edit files in this workspace."
        let criteria = task.additionalTaskCriteria.map { "• " + $0.text }.joined(separator: "\n")
        let details = [
            "Full access for this task · " + task["title"].text,
            "Starts when eligible, even in Manual mode. Work, checks, resumes and reviewer-requested repairs can use credits without asking again.",
            "Agents checked locally will be assessed on this task. Missing evidence can pause work for your review.",
            "Separate workspace · " + access["folder"].text,
            task.taskConcurrency,
            state.workspacePlan(for: task).workspaceRunSummary,
            state.workspacePlan(for: task).reservationNotice,
            usesClaude ? "Project · " + project["repository_path"].text : "",
            writer == nil ? tripReviewTerms : "",
            authority + " Full access does not permit edits to the original folder. Agents can run commands within their existing restrictions. The Mac and provider still control network access.",
            "Pause or revoke access on the task. Access ends at review or cancellation. Acceptance and permission to push are separate decisions.",
            taskAccessNotice(usesClaude: usesClaude),
            "Open Needs you for failed checks. Sign in through your usual CLI.",
            agents.map(\.text).joined(separator: "\n"),
            checks.isEmpty ? "No project checks selected." :
                "These checks run on your Mac outside the agent’s sandbox. They can use the network and run scripts the agent changes. Only allow commands you trust.\n\n" +
                checks.map(\.text).joined(separator: "\n\n"),
            task["description"].text, criteria
        ]
        let grant = PreparationGrant("task-access", "Authorize and queue",
            details.filter { !$0.isEmpty }.joined(separator: "\n\n"),
            presentation: PreparationPresentation(heading: "Allow full access for this task?", button: "Authorize and queue"))
        let command = task.taskCommand("authorize_task_access", ["scope_hash": access["scope_hash"]])
        return .send(PreparationCommand("queue", "Authorizing this task", command, grant: grant))
    }

    var saveChoicesStep: PreparationStep? {
        guard let choices, task.savedChoices != choices else { return nil }
        return .send(PreparationCommand("choices", "Saving task permissions",
                                        task.taskCommand("set_task_access_choices", ["choices": choices.value])))
    }

    func choicesStep(_ choices: TaskChoices) -> PreparationStep {
        if let issue = task.savedRunIssue(in: state, project: project) { return .blocked(issue) }
        guard let consent = task.reviewedConsent(for: choices) else {
            let reason = task["task_access"]["consent"]["reason"]
            return .blocked((reason.present ? reason.text : "Couldn’t verify these permissions.") +
                " The task stays in Drafts. Choose Queue task for the usual prompts.")
        }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        guard queue.canQueue else { return .blocked(queue.progress.message) }
        let details = [task.consentDetail(consent), task.taskConcurrency,
                       state.workspacePlan(for: task).workspaceRunSummary, writer == nil ? tripReviewTerms : "", accessNotice]
        let grant = PreparationGrant("task-permissions", "Authorize and queue",
            details.filter { !$0.isEmpty }.joined(separator: "\n\n"),
            presentation: PreparationPresentation(heading: choices.includesFullAccess
                ? "Allow Full access with a separate local decision?" : "Allow these permissions for this task?",
                button: "Authorize and queue"))
        let command = task.taskCommand("authorize_task_access_choices", [
            "scope_hash": consent["scope_hash"], "starting_commit": consent["workspace"]["starting_commit"],
            "choices": choices.value
        ])
        return .send(PreparationCommand("queue", "Authorizing this task", command, grant: grant))
    }

    var queueStep: PreparationStep {
        if let issue = task.savedRunIssue(in: state, project: project) { return .blocked(issue) }
        let queue = TicketQueueState(task: task, project: project, decisions: state["decisions"].items)
        guard queue.canQueue else { return .blocked(queue.progress.message) }
        let command = task.taskCommand("make_ready")
        var effects = project["queue_paused"].flag
            ? "Manual mode. Open the task in Up next and choose Start when you’re ready."
            : "Automatic mode. Work can start immediately and use credits."
        let plan = state.workspacePlan(for: task)
        effects += "\n\nSeparate workspace · " + task.taskConcurrency + "\n" + plan.workspaceRunSummary
        effects += plan["fresh_plan_parent"].present ? "\n\n" + plan.reservationNotice :
            "\n\nArgus Prime checks this branch and any selected versions at reservation. Unselected edits stay in the original folder."
        effects += " The first real task can use provider credits. Missing evidence can pause work for your review."
        if writer == nil { effects += "\n\n" + tripReviewTerms }
        if let notice = roles["manager"]?.managerWatchNotice { effects += "\n\n" + notice }
        let grant = PreparationGrant("queue", "Queue task", task["title"].text + "\n\n" + effects)
        return .send(PreparationCommand("queue", "Queuing task", command, grant: grant) { response in
            let result = response["result"]
            return result["entity_id"] == task["id"] && result["state"] == "ready" &&
                result["detail"]["checkout_authorization"].isNull
        })
    }
}

@MainActor
final class TaskPreparation: ObservableObject {
    let projectID: String
    let taskID: String
    let title: String
    let projectSetup: Bool
    let paidTests: Bool
    let replacement: ReplacementCheck?
    var singleAgent: Bool { writer != nil }
    var projectRoles: [String: TicketRole] { roles }
    private let identity: DesktopIdentity
    private let folder: [String]
    private let freshPlan: J
    private let roles: [String: TicketRole]
    private let writer: TicketRole?
    private let configurationID: String
    private let profileID: String
    let main: Bool
    let fullAccess: Bool
    let choices: TaskChoices?
    var needsGrant: Bool { fullAccess || choices != nil }
    private var version: J
    private var replies: [String: J] = [:]
    private var grants: [String: PreparationGrant] = [:]
    private var runtimeBatch: RuntimeCheckBatch?
    private var planning: Task<Void, Never>?
    private var reviewedFolder = false
    private var inspectedTeam = false
    private var retriedWriterRead = false
    private var blockedProbe: WriterProbeTarget?
    fileprivate private(set) var waitingRevision: J = .null
    var requestID: UUID?
    private struct Progress: Equatable {
        var text: String
        var permission: J?
        var session: J?
        var role: String?
    }
    @Published private var progress = Progress(text: "Checking what this task needs…")
    var status: String {
        get { progress.text }
        set { update(newValue) }
    }
    var permission: J? { progress.permission }
    var waitingSession: J? { progress.session }
    var waitingRole: String? { progress.role }

    private func update(_ text: String, permission: J? = nil, session: J? = nil, role: String? = nil, runtimeOwner: J? = nil) {
        let identity = session.map { row -> J in
            var identity: J = [:]
            for key in ["id", "task_id", "attempt_id", "provider", "role", "role_generation_id", "transcript_epoch",
                        "runtime_admission_id", "setup_operation_id"] {
                identity[key] = row[key]
            }
            if let runtimeOwner {
                identity["runtime_scope_hash"] = runtimeOwner["scope_hash"]
                identity["runtime_task_id"] = runtimeOwner["task_id"]
            }
            return identity
        }
        let next = Progress(text: text, permission: permission, session: identity, role: role)
        if next != progress { progress = next }
    }

    private func matchedSession(_ model: DesktopModel) -> AgentSession? {
        guard let prior = waitingSession, !prior.id.isEmpty, current(model) else { return nil }
        let row = model.state.row("active_sessions", prior.id)
        let agent = SessionScope(model).agent(row)
        guard agent.project.id == projectID,
              row.matches(prior, "task_id", "attempt_id", "role_generation_id", "transcript_epoch", "provider", "role"),
              row["setup_operation_id"] == prior["setup_operation_id"],
              row["runtime_admission_id"] == prior["runtime_admission_id"] else { return nil }
        if agent.isSetup {
            if let owner = agent.runtimeOwner {
                let role = row["role"].text
                let defaults = TicketRole(agent.project["settings"]["roles"][role])
                guard let chosen = roles[role], chosen == TicketRole(row["launch"]),
                      owner.fields["task_id"] == (chosen == defaults ? J.null : .string(taskID)),
                      owner["scope_hash"] == prior["runtime_scope_hash"],
                      owner["task_id"] == prior["runtime_task_id"] else { return nil }
            } else if row["runtime_admission_id"].present || !taskID.isEmpty { return nil }
        }
        return agent
    }

    func liveSession(_ model: DesktopModel) -> J? {
        guard let agent = matchedSession(model), agent.live else { return nil }
        return agent.session
    }

    enum VerifierProgress {
        case saved, closing, review, activity, delayed

        var needsReview: Bool { self == .review || self == .activity || self == .delayed }

        var message: String {
            switch self {
            case .saved: return "Final Verifier result saved. Checking whether Antigravity can close safely."
            case .closing: return "Final Verifier result saved. Antigravity is closing. Waiting for exit confirmation."
            case .review: return "Final Verifier result saved. Keyboard control changed after the check started. Open the terminal, review the session and exit Antigravity when it’s safe."
            case .activity: return "Final Verifier result saved. Antigravity recorded more activity. Check the session and exit Antigravity when it’s safe."
            case .delayed: return "Final Verifier result saved. Antigravity is still open. Check the session for a prompt or connection problem before exiting."
            }
        }
    }

    // An interrupt keeps the result visible but never makes a stopped session interactive.
    func verifierProgress(_ model: DesktopModel, now: Date = Date()) -> VerifierProgress? {
        guard waitingRole == "final_verifier", !blocked, !checkingAccess,
              let agent = matchedSession(model), agent.isSetup, agent.currentOwner else { return nil }
        let row = agent.session
        guard agent.setup["recoveries"].items.isEmpty, agent.setup.hasSavedVerifier(row),
              row["generation_status"] == "running", row["readiness"] == "idle_candidate", row["input_control"].isNull,
              model.state.setupRequest(for: row) == nil else { return nil }
        if row["status"] == "interrupt_requested" { return .closing }
        guard agent.live, row["native_prompt"].isNull || row["native_prompt"]["dismissed"].flag else { return nil }
        if row["agy_verifier_activity_changed"].flag || row["agy_verifier_activity_changed"] == 1 { return .activity }
        if row["agy_verifier_keyboard_changed"].flag || row["agy_verifier_keyboard_changed"] == 1 { return .review }
        return preparationInactive(row, now: now) ? .delayed : .saved
    }

    func scope(in state: J) -> PreparationScope {
        PreparationScope(state: state, project: state.row("projects", projectID),
                         task: projectSetup ? .null : state.row("tasks", taskID), roles: roles, writer: writer,
                         configurationID: configurationID, profileID: profileID, main: main, replies: replies,
                         checks: checks, guides: guides, fullAccess: fullAccess, choices: choices, grants: grants, runtimeBatch: runtimeBatch,
                         projectSetup: projectSetup, paidTests: paidTests, replacement: replacement)
    }
    @Published private(set) var needsReview = false
    @Published private(set) var blocked = false
    @Published var checkText = ""
    @Published private(set) var guidePaths: [String] = []
    private(set) var savedChecks: [String] = []
    private(set) var requiresAgentsFile = false
    private var reviewedRoot: J?
    private(set) var staleGuides = Set<String>()
    private var reviewBinding: [J]?
    private var guides: [String]?
    @Published private(set) var choosingChecks = false
    @Published private(set) var suggestedChecks: [String] = []
    @Published private(set) var checkingAccess = false
    private var checks: [String]?
    var selectedChecks: Bool { checks != nil }

    var reusedRoles: Set<String> {
        guard !checkingAccess,
              let receipt = replies.first(where: { $0.key.hasPrefix("team-authorize-") }) else { return [] }
        let detail = receipt.value["result"]["detail"]
        let retained = Set(setupRoles).subtracting(detail["affected_proof_roles"].items.map(\.text))
        return detail["reused_exact_proofs"].number == Int64(retained.count) ? retained : []
    }

    var commands: [String] {
        checkText.components(separatedBy: .newlines).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
    }

    private func chooseChecks(_ scope: PreparationScope, suggestions: [String]) {
        let setup = scope.reviewedSetup
        if singleAgent {
            let previous = setup["configuration"]
            guidePaths = previous["guidance"].items.map { $0["path"].text }
            if previous["base_revision"] != scope.project["base_revision"] { staleGuides = Set(guidePaths) }
            savedChecks = setup["checks"].items.map { $0["original_text"].text }
        } else {
            guard let paths = teamGuidePaths(setup) else {
                block("Couldn’t confirm project instructions. Review AGENTS.md and refresh Project setup.")
                return
            }
            guidePaths = paths
            requiresAgentsFile = setup["agents_file"]["exists"].flag
            reviewedRoot = setup["agents_file"]
            if setup.hasStaleOptionalGuides(in: scope.project) {
                staleGuides = Set(paths.filter { $0 != "AGENTS.md" })
            }
            savedChecks = teamCommands(setup["proposal"]["verification"])
        }
        reviewBinding = scope.reviewBinding
        waitingRevision = .null
        suggestedChecks = suggestions
        checkText = ""
        status = "Return to setup to review tests and project instructions."
        choosingChecks = true
    }

    func updateGuides(_ paths: [String], in model: DesktopModel) {
        guard choosingChecks, model.preparation === self, selected(model), current(model),
              model.pending == nil, model.confirmation == nil, !model.busy,
              !requiresAgentsFile || paths.contains("AGENTS.md"),
              paths.count <= 32 || paths.count < guidePaths.count,
              Set(paths).count == paths.count, paths.allSatisfy(containedGuidePath) else { return }
        staleGuides.formIntersection(paths)
        guidePaths = paths
    }

    func useChecks(_ model: DesktopModel) {
        guard choosingChecks, model.preparation === self, selected(model), current(model),
              model.pending == nil, model.confirmation == nil, !model.busy, model.storageAvailable,
              staleGuides.isEmpty, guidePaths.count <= 32, guidePaths.allSatisfy(containedGuidePath),
              Set(guidePaths).count == guidePaths.count, !requiresAgentsFile || guidePaths.contains("AGENTS.md") else { return }
        let chosen = !singleAgent && !savedChecks.isEmpty ? savedChecks : commands
        guard (singleAgent && chosen.isEmpty) || teamCheckIssue(chosen) == nil else { return }
        checks = chosen
        guides = guidePaths
        choosingChecks = false
        reviewedFolder = false
        status = "Checking your selection…"
        advance(model)
    }

    init(identity: DesktopIdentity, project: J, task: J,
         writer: TicketRole?, configuration: String, profile: String, main: Bool, fullAccess: Bool = false, choices: TaskChoices? = nil,
         setupRoles: [String: TicketRole]? = nil, paidTests: Bool = false, replacement: ReplacementCheck? = nil,
         workspacePlan: J = .null) {
        self.identity = identity
        self.freshPlan = workspacePlan["fresh_plan_parent"].present ? workspacePlan : .null
        self.replacement = replacement
        self.projectSetup = setupRoles != nil
        self.paidTests = setupRoles != nil && paidTests
        self.folder = TicketFolderReview.binding(project, identity)
        self.projectID = project.id
        self.taskID = task.id
        self.version = task["version"]
        self.writer = writer
        self.configurationID = configuration
        self.profileID = profile
        self.main = main
        self.fullAccess = fullAccess
        self.choices = choices
        self.roles = setupRoles ?? (writer == nil ? PreparationScope.team(task, in: project) : [:])
        self.title = setupRoles != nil ? "Project setup · " + project["display_name"].text :
            task["title"].text
        if projectSetup { status = "Checking your project and installed tools…" }
    }

    func owns(_ form: DesktopForm) -> Bool {
        return !taskID.isEmpty && form.scope.taskID == taskID && form.scope.projectID == projectID
    }

    func selected(_ model: DesktopModel) -> Bool {
        if projectSetup { return model.projectID == projectID && model.page == .projects && model.addProjectRequest == nil }
        guard model.projectID == projectID, model.taskID == taskID else { return false }
        if let replacement {
            return model.page == .sessions && model.sessionID == replacement.sessionID && model.terminalOwner.isEmpty
        }
        return !model.ticketHasEdits && model.terminalOwner.isEmpty && model.queueFocus == nil &&
            (model.page == .inbox || model.page == .tickets)
    }

    func current(_ model: DesktopModel) -> Bool {
        let project = model.state.row("projects", projectID)
        guard model.identity == identity, !model.readOnly, project.id == projectID, !project["archived"].flag,
              model.state["incarnation"].text == identity.incarnation,
              TicketFolderReview.binding(project, model.identity) == folder else { return false }
        if projectSetup {
            if let reviewBinding, reviewBinding != scope(in: model.state).reviewBinding { return false }
            return taskID.isEmpty && !main && !needsGrant
        }
        let task = model.state.row("tasks", taskID)
        guard !taskID.isEmpty, task.id == taskID, task["project_id"].text == projectID, !task["archived"].flag,
              !main, task.isolatedTask, !model.state.endBlocksWork(task) else {
            return false
        }
        if let replacement {
            return !needsGrant && writer == nil && task["version"] == version &&
                replacement.matches(task, state: model.state) &&
                roles["implementer"] == TicketRole(task.setting("implementer")["config"])
        }
        let plan = model.state.workspacePlan(for: task)
        if !freshPlan.isNull || plan["fresh_plan_parent"].present {
            guard plan == freshPlan, plan.freshPlanMatches(task) else { return false }
        }
        guard task["version"] == version, task["lifecycle"] == "backlog", task["active_attempt"].isNull else { return false }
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
        guard !main, !blocked, requestID == nil, !step.id.isEmpty, replies[step.id] == nil else { return false }
        let body = step.body
        let command = body["kind"] == "workflow" ? body["command"] : body
        guard command["project_id"].isNull || command["project_id"].text == projectID else { return false }
        if projectSetup, let guides {
            let selected = J.array(guides.map(J.string))
            if command["kind"] == "save_execution_configuration" && command["configuration"]["guidance_paths"] != selected {
                return false
            }
            if command["action"].oneOf("save_setup_draft", "revise_setup_draft", "adopt_installation") {
                let proposal = command[command["action"] == "adopt_installation" ? "configuration" : "proposal"]
                guard let reviewedRoot, proposal["guidance"] == selected, proposal.matchesTeamRoot(reviewedRoot) else {
                    return false
                }
            }
        }
        if let grant = step.grant {
            guard !grant.key.isEmpty, !grant.title.isEmpty, !grant.detail.isEmpty,
                  grants[grant.key] == nil || approved(grant) else { return false }
        }
        if let replacement {
            guard step.id.hasPrefix("runtime:") else { return false }
            switch command["kind"].text {
            case "trip":
                if command["action"].oneOf("prepare_runtime_admission", "check_runtime_locally") {
                    return command["role"] == "implementer" && (command["task_id"].isNull ||
                        (command["task_id"].text == taskID && command["settings_revision"] == replacement.revision))
                }
                return step.grant != nil && (command["action"] == "authorize_runtime_admission" ||
                    (command["action"] == "publish_runtime_proof" && command["role"] == "implementer"))
            case "runtime_probe_launch", "runtime_probe_resume":
                return step.grant != nil && command["role"] == "implementer"
            case "activate_task_profile":
                return step.grant != nil && command["task_id"].text == taskID && command["role"] == "implementer" &&
                    command["settings_revision"] == replacement.revision && command["expected_version"] == version
            default: return false
            }
        }
        switch command["kind"].text {
        case "trip":
            if command["action"] == "check_setup_locally" {
                return projectSetup && !paidTests && writer == nil && step.grant != nil
            }
            if command["action"] == "check_runtime_locally" {
                return writer == nil && !paidTests && roles[command["role"].text] != nil &&
                    (command.fields["task_id"] == nil || (!projectSetup && command["task_id"].text == taskID &&
                        command["expected_version"] == version && command["settings_revision"].number != nil))
            }
            if command["action"] == "save_setup_draft" {
                return projectSetup && writer == nil && (command["proposal"]["guidance"] == .array([]) || step.grant != nil)
            }
            if command["action"].oneOf("inspect_project", "begin_setup", "prepare_runtime_admission") {
                return true
            }
            return step.grant != nil && command["action"].oneOf("revise_setup_draft", "stop_setup_manager", "change_setup_manager",
                                                               "authorize_setup_probes", "adopt_installation",
                                                               "authorize_runtime_admission", "publish_runtime_proof")
        case "prepare_profile_admission":
            guard writer != nil, body["kind"] == "workflow" else { return false }
            guard let prior = command.fields["replace_admission_id"] else { return step.id == "writer-prepare" }
            guard let prepared = replies["writer-prepare"]?["result"] else { return false }
            return step.id == "writer-refresh" && step.grant != nil && prior.present &&
                prepared["state"] == "activated" && prepared["entity_id"] == prior
        case "activate_first_use":
            guard let prepared = replies["writer-refresh"] ?? replies["writer-prepare"] else { return false }
            return writer != nil && !paidTests && step.grant != nil && body["kind"] == "workflow" &&
                prepared["result"]["entity_id"] == command["admission_id"] && prepared["result"]["state"] == "pending"
        case "save_execution_configuration", "save_agent_profile":
            return projectSetup && writer != nil && step.grant != nil
        case "probe_profile_admission", "activate_profile_admission":
            guard writer != nil, let grant = step.grant, !approved(grant), body["kind"] == "workflow",
                  let prepared = replies["writer-refresh"] ?? replies["writer-prepare"],
                  command["admission_id"].present, prepared["result"]["entity_id"] == command["admission_id"],
                  prepared["result"]["state"] == "pending"
            else { return false }
            if command["kind"] == "probe_profile_admission" {
                return step.id == "writer-test" && (!projectSetup || paidTests)
            }
            guard step.id == "writer-activate", command.has("probe_task_id", "attempt_id") else { return false }
            if let queued = replies["writer-test"] {
                return queued["result"]["detail"]["probe_task_id"] == command["probe_task_id"]
            }
            return true
        case "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume", "role_resume":
            return writer == nil && step.grant != nil
        case "authorize_task_access":
            return !projectSetup && fullAccess && step.id == "queue" &&
                step.grant?.key == "task-access" && grants["task-access"] == nil &&
                command["task_id"].text == taskID && command["expected_version"] == version && command["scope_hash"].present
        case "set_task_access_choices":
            return !projectSetup && !fullAccess && !main && step.id == "choices" && step.grant == nil && choices != nil &&
                command["task_id"].text == taskID && command["expected_version"] == version &&
                TaskChoices(command["choices"]) == choices
        case "authorize_task_access_choices":
            return !projectSetup && !fullAccess && !main && step.id == "queue" && choices?.needsReview == true &&
                step.grant?.key == "task-permissions" && grants["task-permissions"] == nil &&
                command["task_id"].text == taskID && command["expected_version"] == version &&
                command.has("scope_hash", "starting_commit") && TaskChoices(command["choices"]) == choices
        case "activate_task_profile", "make_ready":
            if command["kind"] == "make_ready" && (needsGrant || command.fields["checkout_authorization"] != nil) { return false }
            return !projectSetup && step.grant != nil && command["task_id"].text == taskID && command["expected_version"] == version
        case "control":
            return writer != nil && step.grant != nil && command["action"].oneOf("run_next", "continue") &&
                command["task_id"].present && command["task_id"].text != taskID
        default: return false
        }
    }

    func record(_ step: PreparationCommand, response: J) {
        requestID = nil
        reviewBinding = nil
        if let grant = step.grant {
            grants[grant.key] = grant
            // A queue approval can start only the probe returned by the service.
            if step.id == "writer-test" {
                grants["writer-start-" + response["result"]["detail"]["probe_task_id"].text] = grant
            } else if let control = step.writerControl, control.body["action"] == "run_next" {
                grants["writer-start-" + control.task.id] = grant
            }
        }
        if let batch = step.runtimeBatch { runtimeBatch = batch }
        replies[step.id] = response
        if step.body["kind"] == "activate_task_profile" || step.id == "queue" || step.id == "choices" {
            guard let old = version.number, let new = response["result"]["version"].number,
                  old < Int64.max, new == old + 1 else {
                block("The task changed during preparation. Review its settings.")
                return
            }
            version = .int(new)
        }
        waitingRevision = .null
    }

    func queuedCancellation(_ model: DesktopModel, in state: J) -> J? {
        guard blocked, selected(model), current(model), model.preparation === self,
              model.pending == nil, model.terminalOwner.isEmpty, state["scoped_writer_probes"] == true,
              let blockedProbe, WriterProbeTarget(scope(in: state)) == blockedProbe else { return nil }
        return blockedProbe.cancellation
    }

    func block(_ reason: String, probe: WriterProbeTarget? = nil) {
        blockedProbe = probe
        requestID = nil
        needsReview = false
        blocked = true
        update(reason, role: waitingRole)
    }

    func cancel() {
        planning?.cancel()
        planning = nil
    }

    // We can resume watching a paid test after a missed poll only when its
    // start was acknowledged. WriterTest revalidates the admission, profile,
    // task and attempt against the replacement snapshot before any next step.
    private var acknowledgedWriterTest: Bool {
        guard projectSetup, paidTests, singleAgent, !main, !needsGrant,
              let prepared = (replies["writer-refresh"] ?? replies["writer-prepare"])?["result"],
              let queued = replies["writer-test"]?["result"], queued["state"] == "probe_queued",
              prepared["entity_id"].present, queued["entity_id"] == prepared["entity_id"],
              queued["detail"]["probe_task_id"].present else { return false }
        let probe = queued["detail"]["probe_task_id"]
        let prefix = "writer-continue-\(probe.text)-"
        return replies.contains { key, reply in
            key.hasPrefix(prefix) && key.count > prefix.count &&
                reply["result"]["entity_id"] == probe && reply["result"]["state"] == "continued"
        }
    }

    // Preserve accepted steps and their receipts. Rebuild transient choices
    // against a verified snapshot, even when its revision hasn't advanced.
    func pauseForRefresh(missedPoll: Bool = false) {
        planning?.cancel()
        guard !blocked else { return }
        if singleAgent && replies["writer-prepare"] != nil && requestID == nil &&
            !(missedPoll && acknowledgedWriterTest) {
            block("The connection changed. Refresh and review the agent test in Project setup before continuing.")
            return
        }
        update("Reconnect and check the current setup step.")
        waitingRevision = .null
        reviewedFolder = false
        inspectedTeam = false
    }

    func advance(_ model: DesktopModel) {
        guard model.preparation === self, !blocked, !choosingChecks, planning == nil, !model.busy,
              !model.refreshing, model.confirmation == nil, !model.readOnly else { return }
        if replies["queue"] != nil {
            model.preparation = nil
            return
        }
        guard model.pending == nil, requestID == nil else {
            block("Delivery paused. Check the saved request before continuing. Don’t send it again.")
            return
        }
        guard current(model) else {
            block("The task or project changed. Check your choices and try again.")
            return
        }
        let revision = model.state["revision"]
        guard revision != waitingRevision || (needsReview && selected(model)) else { return }
        let scope = self.scope(in: model.state)
        let route = model.preparationRoute
        planning = Task { [weak self, weak model] in
            guard let self, let model else { return }
            var readCancelled = false
            defer {
                self.planning = nil
                if readCancelled || Task.isCancelled || model.state["revision"] != revision {
                    self.advance(model)
                }
            }
            do {
                let step = try await self.next(scope, model: model)
                guard !Task.isCancelled, model.preparation === self, !self.blocked,
                      self.current(model), !model.busy, model.confirmation == nil, model.pending == nil else { return }
                if case .send(let command) = step, let control = command.writerControl {
                    guard route == model.preparationRoute, self.selected(model),
                          control.matches(self.scope(in: model.state)) else {
                        self.block("The project, agent or permission changed. Review the test in Project setup.")
                        return
                    }
                } else if case .blocked(let reason) = step, self.singleAgent, self.replies["writer-prepare"] != nil {
                    let target = WriterProbeTarget(scope)
                    if model.state["revision"] != revision {
                        guard route == model.preparationRoute, target != nil,
                              target == WriterProbeTarget(self.scope(in: model.state)) else {
                            if !self.retriedWriterRead {
                                self.retriedWriterRead = true
                                return
                            }
                            self.block("The agent check changed during inspection. Refresh and review it in Project setup.")
                            return
                        }
                    }
                    self.block(reason, probe: target)
                    return
                } else if model.state["revision"] != revision { return }
                self.retriedWriterRead = false
                if self.needsReview { self.needsReview = false }
                switch step {
                case .ready:
                    if self.replacement != nil {
                        model.preparation = nil
                        model.showError("Implementer settings checked. Review replacement access in Watch before choosing Change provider.")
                    } else if self.projectSetup {
                        let key = ProjectSetupDraft.key(project: scope.project, identity: self.identity)
                        model.preferences.store.removeObject(forKey: key)
                        model.preparation = nil
                    } else { self.block("Couldn’t verify this task. Check the agent settings.") }
                case .writer: self.block("Refresh the project and check your agent selection.")
                case .send(let command):
                    let requiresApproval = command.grant.map { !self.approved($0) } ?? false
                    let differentProject = self.projectSetup && (self.projectID != model.projectID || model.addProjectRequest != nil)
                    if !self.selected(model), requiresApproval || differentProject {
                        self.status = self.projectSetup ? "Return to setup to review the next step." : command.id == "queue"
                            ? "Return to the task to review queueing and possible charges."
                            : "Return to the task to review the next step."
                        self.needsReview = true
                        self.waitingRevision = revision
                        return
                    }
                    let role = command.body["role"].text
                    self.update(command.title, role: role.isEmpty ? nil : role)
                    model.submitPreparation(command, for: self)
                case .chooseChecks(let suggestions):
                    self.chooseChecks(scope, suggestions: suggestions)
                case .reviewPermission(let item):
                    self.update("The agent needs permission to continue.", permission: item)
                    self.waitingRevision = revision
                case .session(let id, let text):
                    let session = scope.state.row("active_sessions", id)
                    self.update(text, session: session, role: session["role"].text,
                                runtimeOwner: SessionScope(model).agent(session).runtimeOwner)
                    self.waitingRevision = revision
                case .wait(let text, let role):
                    self.update(text, role: role)
                    self.waitingRevision = revision
                case .blocked(let text): self.block(text)
                }
            } catch is CancellationError {
                // Navigation can invalidate a read without cancelling this task
                // or changing the service revision. Replan after releasing the
                // in-flight read. advance still guards every pending request.
                if self.singleAgent, self.replies["writer-prepare"] != nil, !Task.isCancelled {
                    if self.retriedWriterRead {
                        self.block("The agent inspection was interrupted. Refresh and review the test in Project setup.")
                        return
                    }
                    self.retriedWriterRead = true
                }
                readCancelled = true
            } catch {
                if !Task.isCancelled && model.preparation === self &&
                    (model.state["revision"] == revision || (self.singleAgent && self.replies["writer-prepare"] != nil)) {
                    // Planning only reads. A failed delivery is handled by
                    // the request journal and never retried from this path.
                    if case DesktopError.unavailable = error { model.pollInterrupted() }
                    else { self.block(error.localizedDescription) }
                }
            }
        }
    }

    private func teamAccessIssue(_ model: DesktopModel) async throws -> String? {
        let profiles = RunRole.tripOrder.compactMap { roles[$0]?.config }
        guard profiles.count == RunRole.tripOrder.count else { throw DesktopError.stale }
        let local = try await RuntimeInspection.inspect(profiles, model: model)
        for (role, profile) in zip(RunRole.tripOrder, profiles) {
            if let issue = local.issue(profile, role: role, fullAccess: needsGrant) {
                return role.roleTitle + " · " + issue
            }
        }
        inspectedTeam = true
        return nil
    }

    private func next(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
        guard scope.supportsWorkspace else { return .blocked(retiredCheckoutNotice) }
        if replacement != nil {
            return try await nextRuntimePreparation(scope, model: model)
        }
        if !projectSetup, let issue = scope.state.workspaceRunIssue(for: scope.task) {
            return .blocked(issue)
        }
        if needsGrant {
            let providers = writer.map { [$0.provider] } ?? roles.values.map(\.provider)
            if let issue = taskAccessIssue(providers: providers) { return .blocked(issue) }
            let access = scope.task["task_access"]
            guard access["state"].oneOf("available", "needs_preparation") else {
                let reason = access["reason"].present ? access["reason"].text : "Task permissions aren’t available."
                return .blocked(reason + " Choose Queue task for the usual prompts.")
            }
        }
        if let step = scope.saveChoicesStep {
            guard replies["choices"] == nil else { return .blocked("Review the saved task permissions before continuing.") }
            return step
        }
        let consent = scope.task["task_access"]["consent"]
        if choices != nil, consent["state"] == "unavailable" {
            return .blocked(consent["reason"].text + " Choose Queue task for the usual prompts.")
        }
        let firstInspection = !reviewedFolder
        if writer == nil {
            guard roles.count == RunRole.tripOrder.count, roles.values.allSatisfy(\.complete) else {
                return .blocked("Choose a complete TRIP team in Project setup.")
            }
            if needsGrant && firstInspection, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
        }
        if firstInspection {
            let isolated = !projectSetup
            let inspection = try await ProjectInspection.inspect(path: scope.project["repository_path"].text, model: model, headOnly: isolated)
            if let issue = TicketFolderReview(key: folder, inspection: inspection).change(in: scope.project, isolated: isolated) {
                return .blocked(issue)
            }
            reviewedFolder = true
        }
        if writer != nil {
            if projectSetup && !checkingAccess && scope.checks != nil {
                checkingAccess = true
            }
            let step = try await nextWriterPreparation(scope, model: model)
            guard case .writer(let config, let profile) = step else { return step }
            if projectSetup {
                guard scope.execution.readyWriters.contains(where: {
                    $0["execution_config_revision_id"].text == config && $0["profile_revision_id"].text == profile
                }) else { return .blocked("The project hasn’t confirmed this agent yet. Refresh and check the agent again.") }
                return .ready
            }
            guard config == configurationID, profile == profileID else {
                return .blocked("Your agent selection changed. Choose the agent again.")
            }
        } else {
            let team = try await nextTeamPreparation(scope, model: model)
            guard case .ready = team else { return team }
            if projectSetup && !checkingAccess { checkingAccess = true }
            // An already active team can skip setup entirely. Inspect local CLI
            // eligibility once before asking for task-specific runtime evidence.
            if !inspectedTeam, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
            let runtime = try await nextRuntimePreparation(scope, model: model)
            guard case .ready = runtime else { return runtime }
            if projectSetup {
                guard scope.execution.tripReady else { return .blocked("Access changed. Refresh and recheck this team.") }
                return .ready
            }
            // Recheck after paid setup if this took more than one turn.
            if needsGrant && !firstInspection, let issue = try await teamAccessIssue(model) { return .blocked(issue) }
        }
        if let choices { return scope.choicesStep(choices) }
        return fullAccess ? scope.taskAccessStep : scope.queueStep
    }
}

@MainActor
extension DesktopModel {
    func continuePreparation() {
        preparation?.advance(self)
    }

    private var canStartPreparation: Bool {
        preparation == nil && pending == nil && !busy && confirmation == nil && !readOnly &&
            terminalOwner.isEmpty && queueFocus == nil &&
            storageAvailable && !projectID.isEmpty && project.id == projectID && !project["archived"].flag
    }

    func prepareReplacement(_ check: ReplacementCheck) {
        guard task.isolatedTask, canStartPreparation, let identity, page == .sessions, sessionID == check.sessionID,
              terminalOwner.isEmpty, task["project_id"] == project["id"], check.matches(task, state: state) else {
            showError("Review the stopped Implementer and finish any pending request before checking access.")
            return
        }
        preparation = TaskPreparation(identity: identity, project: project, task: task, writer: nil,
                                      configuration: "", profile: "", main: false, replacement: check)
        preparation?.advance(self)
    }

    func beginProjectSetup(roles: [String: TicketRole], writer: TicketRole?, profile: String = "", paidTests: Bool = false) {
        guard canStartPreparation, let identity, page == .projects,
              writer?.complete ?? setupRoles.allSatisfy({ roles[$0]?.complete == true }) else {
            showError("Finish any pending request and review the agent choices before continuing.")
            return
        }
        let execution = state.workflowForProject(projectID)
        let configuration = writer == nil ? "" : execution["configurations"].items.first?.id ?? ""
        preparation = TaskPreparation(identity: identity, project: project, task: .null, writer: writer,
                                      configuration: configuration, profile: profile, main: false, setupRoles: roles, paidTests: paidTests)
        preparation?.advance(self)
    }

    func prepareCreatedTask(_ result: J, selection: J, startingBranch: J?, fullAccess: Bool,
                            choices: TaskChoices? = nil, savesOnly: Bool = false) {
        if let identity, result["entity_id"].present {
            preparingCreation = (identity, projectID, result["entity_id"].text, result["version"], selection, startingBranch, fullAccess, choices, savesOnly)
        }
    }

    func beginCreatedPreparationIfNeeded() {
        guard let (origin, project, id, version, selection, branch, fullAccess, choices, savesOnly) = preparingCreation else { return }
        preparingCreation = nil
        guard identity == origin, projectID == project, taskID == id, task["lifecycle"] == "backlog" else { return }
        let workflow = task["workflow"]
        guard task["version"] == version, task.isolatedTask, selection["workspace_mode"] == "isolated_worktree",
              branch?.sameBranch(state.workspacePlan(for: task)["branch"]) == true,
              workflow["allow_parallel"].flag == selection["allow_parallel"].flag,
              (workflow.isNull ? "trip" : workflow["family"]) == selection["family"],
              selection["family"] != "single_agent" ||
                workflow.matches(selection, "profile_revision_id", "execution_config_revision_id", "check_ids") else {
            showError("The saved workspace or workflow differs from your choice. Review the task before queueing it.")
            return
        }
        if savesOnly, let choices {
            saveTaskChoices(choices)
        } else {
            beginTaskPreparation(fullAccess: fullAccess, choices: choices)
        }
    }

    func beginTaskPreparation(fullAccess: Bool = false, choices: TaskChoices? = nil) {
        guard canStartPreparation, let identity, page == .inbox || page == .tickets,
              !taskID.isEmpty, task.id == taskID, task["project_id"].text == projectID,
              task["lifecycle"] == "backlog", task["active_attempt"].isNull, !task["archived"].flag,
              task.isolatedTask else {
            showError("Open a saved task and finish any pending request before preparing it.")
            return
        }
        if let issue = taskQueueEditIssue ?? task.savedTaskIssue(in: state, project: project) ?? state.workspaceRunIssue(for: task) {
            showError(issue)
            return
        }
        if let choices {
            guard !fullAccess, choices.needsReview, choices.allowed(single: task.singleAgent),
                  task["workspace_mode"] == "isolated_worktree" else {
                showError("Review this task’s permission choices before continuing.")
                return
            }
        }
        startSavedPreparation(identity: identity, fullAccess: fullAccess, choices: choices)
    }

    private func startSavedPreparation(identity: DesktopIdentity, fullAccess: Bool, choices: TaskChoices? = nil) {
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
                                      main: false, fullAccess: fullAccess, choices: choices,
                                      workspacePlan: state.workspacePlan(for: task))
        preparation?.advance(self)
    }

    func stopPreparation() {
        preparation?.cancel()
        preparation = nil
    }
}

struct TaskPreparationBanner: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var run: TaskPreparation

    private var session: J? { run.liveSession(model) }

    private var permission: J? {
        guard let item = run.permission, run.current(model),
              model.state.offers(item["target"], attentionID: item.id), model.state.resolves(item["target"])
        else { return nil }
        return item
    }

    private func open(_ active: J, revision: J, watch: WatchBinding?) {
        guard model.preparation === run, session == active, model.state["revision"] == revision,
              model.terminalOwner.isEmpty, model.preparationWatch(active, projectID: run.projectID) == watch else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let task = SessionScope(model).agent(active).ownerTaskID
        model.openOverview(.sessions, revision: revision.text, project: run.projectID, task: task, session: active.id)
        if model.page == .sessions, model.projectID == run.projectID, model.sessionID == active.id,
           model.taskID == task, model.target.isNull, model.terminalOwner.isEmpty,
           session == active, !model.readOnly {
            model.sessionTab = 0
            model.requestedWatch = watch
        }
    }

    var now: Date?

    var body: some View {
        if let now { banner(now: now) }
        else {
            TimelineView(.periodic(from: .now, by: 15)) { context in
                banner(now: context.date)
            }
        }
    }

    private func banner(now: Date) -> some View {
        let revision = model.state["revision"]
        let active = session
        let watch = active.flatMap { model.preparationWatch($0, projectID: run.projectID) }
        let request = active.flatMap { model.state.setupRequest(for: $0) }
        let verifier = run.verifierProgress(model, now: now)
        let prompt = request == nil && verifier == nil ? active.flatMap { preparationPrompt($0, now: now) } : nil
        let stale = (run.waitingSession != nil && active == nil) || (run.permission != nil && permission == nil)
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.gap) {
                Group {
                    if run.blocked || run.needsReview || permission != nil || prompt != nil || request != nil || verifier?.needsReview == true {
                        Image(systemName: "exclamationmark.triangle").foregroundColor(studio.colors.warning)
                    } else if !run.choosingChecks {
                        ProgressView().controlSize(.small)
                    }
                }.frame(width: 20, height: 20)
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: run.title).font(studio.body.weight(.semibold)).fixedSize(horizontal: false, vertical: true)
                    Text(verbatim: verifier?.message ?? (stale ? "Checking the latest session status…" : run.status))
                        .foregroundColor(run.blocked ? studio.colors.bad : .primary)
                        .fixedSize(horizontal: false, vertical: true)
                    if let prompt {
                        Text(verbatim: prompt).foregroundColor(studio.colors.warning).font(studio.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer()
                returnAction(revision)
                Group {
                    if let cancellation = run.queuedCancellation(model, in: model.state) {
                        Button("Cancel queued check") {
                            guard model.state["revision"] == revision,
                                  run.queuedCancellation(model, in: model.state) == cancellation else {
                                model.showError(DesktopError.stale.localizedDescription)
                                return
                            }
                            var body = cancellation
                            body["operation_id"] = .string(UUID().uuidString)
                            model.submit("/api/command", body: body, confirm: "Cancel this queued agent check?",
                                detail: "Cancel only the unstarted check for \(model.project["display_name"].text). No replacement will start. Review a fresh test in Project setup.") { _ in
                                if model.preparation === run { run.block("Agent check cancelled. Dismiss this message and review a fresh test in Project setup.") }
                            }
                        }.desktopAction(.secondary)
                    } else if let item = permission {
                        Button("Review permission") {
                            guard model.preparation === run, run.current(model), permission == item,
                                  model.state["revision"] == revision else {
                                model.showError(DesktopError.stale.localizedDescription)
                                return
                            }
                            model.openAttention(item["target"], id: item.id)
                        }
                    } else if let active, request == nil, model.page != .sessions {
                        let label = watch?.interactive == true ? "Open terminal" : "Watch activity"
                        Button(prompt != nil || watch == nil || verifier?.needsReview == true ? "Check session" : label) {
                            open(active, revision: revision, watch: watch)
                        }
                    } else {
                        Color.clear.frame(width: 0, height: 1)
                    }
                }.frame(minWidth: 152)
                Button(run.blocked ? "Dismiss" : run.projectSetup ? "Stop setup" : "Stop preparing") {
                    model.stopPreparation()
                }.help("Stop the next check. Sessions already running will continue.")
            }
            if let request, run.selected(model) {
                if model.pending != nil {
                    Text("Delivery paused. Check the saved request before continuing. Don’t send it again.")
                } else {
                    PermissionCard(scope: SessionScope(model), request: request, openedSession: nil)
                        .id([request.id, String(request["revision"].number ?? -1), active?["transcript_epoch"].text ?? ""])
                }
            }
        }.padding(studio.gap).background(studio.colors.soft)
            .disabled(model.busy || model.confirmation != nil || model.readOnly || !model.terminalOwner.isEmpty)
    }

    @ViewBuilder private func returnAction(_ revision: J) -> some View {
        if !run.selected(model), run.projectSetup {
            Button("Return to setup") {
                model.openOverview(.projects, revision: model.state["revision"].text, project: run.projectID)
                if run.selected(model) { run.advance(model) }
            }
        } else if let check = run.replacement, !run.selected(model) {
            Button("Return to agent change") {
                model.openOverview(.sessions, revision: revision.text, project: run.projectID, task: run.taskID)
                if model.page == .sessions, model.projectID == run.projectID, model.taskID == run.taskID,
                   model.terminalOwner.isEmpty, run.current(model) {
                    model.sessionID = check.sessionID
                    model.sessionTab = 1
                    model.refresh()
                }
            }
        } else if !run.selected(model), !run.taskID.isEmpty {
            Button("Return to task") {
                model.openOverview(.inbox, revision: model.state["revision"].text,
                                   project: run.projectID, task: run.taskID)
                if run.selected(model) { model.refresh() }
            }
        }
    }
}

private func preparationInactive(_ session: J, now: Date) -> Bool {
    guard let updated = session["updated_at"].timestampDate else { return false }
    return now.timeIntervalSince(updated) >= 120
}

func preparationPrompt(_ session: J, now: Date = Date()) -> String? {
    let prompt = session["native_prompt"]
    guard session["status"] == "running", session["input_control"].isNull, !prompt["dismissed"].flag else { return nil }
    let provider = WorkspaceTicket.providerName(session["provider"].text)
    if !prompt.isNull {
        guard session.promptMatchesCurrentRun else {
            return "This notice belongs to an earlier run. Review the current session."
        }
        return "Check the current \(provider) session for a prompt."
    }
    if session["provider"].oneOf("claude", "agy"), session["readiness"] == "unknown",
       session["native_turn"]["accepted_hook_event_id"].isNull {
        if session["provider"] == "agy" { return "Open the terminal to check Antigravity tools or the test folder." }
        return "\(provider) may be asking you to trust a folder. Check the terminal and verify the path before answering."
    }
    if preparationInactive(session, now: now) {
        return "No update from \(provider) for at least two minutes. Check the session for a prompt or a connection problem."
    }
    return nil
}
