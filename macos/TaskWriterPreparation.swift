import Foundation

// Even legacy direct writers need independently reviewed OS evidence. Only TRIP
// can publish its own original-folder checks from the Mac app.
let singleAgentWorkspaceIssue = "Choose Separate workspace for Single agent. AgentPane can’t verify this agent’s access to the original folder on its own."

typealias WriterInspection = (version: String, installationKey: String, issue: String?)

@MainActor
func nextWriterPreparation(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
    try await writerPreparation(scope) { try await inspectWriterProbe($0, model: model, fullAccess: scope.fullAccess) }
}

private let writerChanged = "The agent or settings changed. Reopen Project setup to review your choices."
private let testChanged = "The check changed. Review the latest result in Project setup → History."

private extension TicketRole {
    var writerName: String { String(summary.unicodeScalars.prefix(120)) }
}

private extension PreparationScope {
    func writerCommand(_ id: String, _ title: String, _ fields: J, grant: PreparationGrant? = nil,
                       validate: ((J) -> Bool)? = nil) -> PreparationStep {
        var command = fields
        command["project_id"] = project["id"]
        return .send(PreparationCommand(id, title, ["kind": "workflow", "command": command],
                                        operation: true, grant: grant, validate: validate))
    }

    func matchesWriterTask(profile: String, configuration: String) -> Bool {
        let selection = task["workflow"]
        return !task.id.isEmpty && task["project_id"] == project["id"] && task["lifecycle"] == "backlog" &&
            !task["archived"].flag && task["active_attempt"].isNull &&
            selection["family"] == "single_agent" && selection["preset"] == "single_agent" &&
            selection["reviewer_profile_revision_id"].isNull && selection["run"].isNull &&
            selection["workspace_mode"] == "isolated_worktree" &&
            task["workspace_mode"] == selection["workspace_mode"] &&
            selection["execution_config_revision_id"].text == configuration &&
            selection["profile_revision_id"].text == profile
    }
}

@MainActor
func writerPreparation(_ scope: PreparationScope,
                       inspect: @MainActor (J) async throws -> WriterInspection) async throws -> PreparationStep {
    guard !scope.main, scope.task["workflow"]["workspace_mode"] != "main_checkout" else {
        return .blocked(singleAgentWorkspaceIssue)
    }
    guard let execution = WriterScope.validatedExecution(scope.state, projectID: scope.project.id) else {
        return .blocked("Refresh the project to load its agent settings.")
    }
    let settings = execution["configurations"].items
    let profiles = execution["profiles"].items.filter { $0["current_revision"]["purpose"] == "workspace_writer" }
    let savedConfig = scope.replies["writer-settings"]?["result"]
    let savedProfile = scope.replies["writer-profile"]?["result"]
    let configID = savedConfig?["entity_id"].text ?? scope.configurationID
    var profileID = savedProfile?["detail"]["profile_revision_id"].text ?? scope.profileID
    let config = settings.first { $0.id == configID } ?? .null
    // A suggested agent must never silently inherit custom instructions.
    if scope.projectSetup, profileID.isEmpty, savedProfile == nil, let choice = scope.writer {
        let emptyInstructions = desktopDigest("")
        let matches = profiles.filter {
            let revision = $0["current_revision"]
            return $0["display_name"].text == choice.writerName && TicketRole(revision) == choice &&
                revision["instructions_hash"].text == emptyInstructions
        }
        guard matches.count <= 1 else { return .blocked("Several saved agents match. Choose one by name.") }
        profileID = matches.first?["current_revision"].id ?? ""
    }
    let profile = profiles.first { $0["current_revision"].id == profileID } ?? .null
    let writer = profile["current_revision"]
    let choice = scope.writer ?? TicketRole(writer)
    guard choice.complete,
          configID.isEmpty ? settings.isEmpty : !config.isNull,
          profileID.isEmpty || (!writer.isNull && TicketRole(writer) == choice) else {
        return .blocked(writerChanged)
    }
    if let savedConfig {
        let prior = settings.first { $0.id == scope.configurationID }?["revision"] ?? 0
        guard config["revision"].follows(prior), config["content_hash"] == savedConfig["detail"]["content_hash"] else {
            return .blocked(writerChanged)
        }
    }
    if let savedProfile {
        guard !profile.id.isEmpty, profile["id"] == savedProfile["entity_id"],
              writer["instructions_hash"].text == desktopDigest("") else { return .blocked(writerChanged) }
    }
    if scope.projectSetup {
        guard scope.task.isNull, (settings.first?.id ?? "") == configID else { return .blocked(writerChanged) }
        if scope.checks == nil, config["checks"].items.isEmpty {
            let local = try await inspect(choice.config)
            if let issue = local.issue { return .blocked(issue) }
            return .chooseChecks([])
        }
    }
    let commands = scope.checks ?? []
    let addingTests = !commands.isEmpty && savedConfig == nil
    if scope.projectSetup && (configID.isEmpty || profileID.isEmpty || addingTests) {
        var changes = [choice.summary, "Starting commit \(scope.project["base_revision"].text)"]
        if scope.configurationID.isEmpty {
            changes.append("Use moderate coverage. " + writerDefaultDocumentationPolicy)
        } else if !commands.isEmpty {
            let previous = config["configuration"]
            if !previous["guidance"].items.isEmpty && previous["base_revision"] != scope.project["base_revision"] {
                return .blocked("The saved instructions refer to an older commit. Review those files before adding tests, or continue without a test.")
            }
            changes.append("Keep the current instructions and add tests in a new revision. You may need to recheck conversations or agents that use older settings.")
        }
        if !commands.isEmpty {
            changes.append("Save these tests in the workspace root, with a 10 minute limit each. You’ll approve execution separately.\n" + commands.joined(separator: "\n"))
        }
        if profileID.isEmpty {
            changes.append("Save a new agent with no extra instructions. It can edit a separate workspace after you approve access.")
        }
        changes.append("Saving won’t run an agent or execute tests.")
        let grant = PreparationGrant("writer-settings-\(scope.project.id)", "Save agent settings?", changes.joined(separator: "\n\n"),
                                     presentation: .init(heading: "Save agent settings?", button: "Save settings"))
        if configID.isEmpty || addingTests {
            guard config["checks"].items.isEmpty, commands.count <= 32,
                  commands.allSatisfy({ $0.utf8.count <= 4096 }) else { return .blocked(writerChanged) }
            let checks = commands.enumerated().map { index, text -> J in
                ["check_key": .string("test_\(index + 1)"), "command_kind": "exact_shell",
                 "shell_command": .string(text), "original_text": .string(text), "timeout_seconds": 600, "cwd": "."]
            }
            let previous = config["configuration"]
            let defaults: J = [
                "testing_coverage": configID.isEmpty ? "moderate" : previous["testing_coverage"],
                "documentation_policy": configID.isEmpty ? .string(writerDefaultDocumentationPolicy) : previous["documentation_policy"],
                "guidance_paths": .array(previous["guidance"].items.map { $0["path"] }), "checks": .array(checks)
            ]
            return scope.writerCommand("writer-settings", "Saving project settings",
                ["kind": "save_execution_configuration", "expected_revision": configID.isEmpty ? 0 : config["revision"],
                 "configuration": defaults], grant: grant)
        }
        var input = choice.config
        input["display_name"] = .string(choice.writerName)
        input["instructions_text"] = ""
        return scope.writerCommand("writer-profile", "Saving agent",
            ["kind": "save_agent_profile", "profile": input, "profile_id": .null, "expected_version": .null], grant: grant)
    }

    guard !profileID.isEmpty, !configID.isEmpty,
          scope.projectSetup || scope.matchesWriterTask(profile: profileID, configuration: configID) else { return .blocked(writerChanged) }
    let test = WriterTest(scope: scope, execution: execution, writer: writer, config: config)
    let action = test.nextAction()
    if case .stop(let reason) = action { return reason }
    let inspection = try await inspect(writer)
    if let issue = inspection.issue { return .blocked(issue) }
    guard !inspection.version.isEmpty, !inspection.installationKey.isEmpty else {
        return .blocked("AgentPane couldn’t identify this installation. Check it in Tools and try again.")
    }
    return test.checked(action, inspection: inspection)
}

// Negative inspections have no command to compare. Keep the exact check
// that was inspected so recovery cannot follow a replacement admission.
struct WriterProbeTarget: Equatable {
    let project, parent, task, admission, writer, config: J
    let action: String

    init?(_ scope: PreparationScope) {
        let receipt = (scope.replies["writer-refresh"] ?? scope.replies["writer-prepare"])?["result"]
        guard let id = receipt?["entity_id"].text, !id.isEmpty,
              let execution = WriterScope.validatedExecution(scope.state, projectID: scope.project.id),
              let item = execution["admissions"].items.first(where: { $0.id == id }),
              let profile = execution["profiles"].items.first(where: {
                  $0["current_revision"]["id"] == item["profile_revision_id"]
              }), let settings = execution["configurations"].items.first(where: {
                  $0["id"] == item["execution_config_revision_id"]
              }) else { return nil }
        let test = WriterTest(scope: scope, execution: execution, writer: profile["current_revision"], config: settings)
        guard TicketRole(test.writer) == scope.writer,
              scope.projectSetup || scope.matchesWriterTask(profile: test.writer.id, configuration: settings.id),
              case .control(let name, _) = test.nextAction(),
              !scope.state["active_sessions"].items.contains(where: { $0["task_id"] == test.probe["id"] }) else { return nil }
        project = scope.project
        parent = scope.task
        task = test.probe
        admission = item
        writer = test.writer
        config = settings
        action = name
    }

    var cancellation: J? {
        guard action == "run_next", task["lifecycle"] == "ready", task["active_attempt"].isNull,
              task["task_access"]["grant_id"].isNull, admission["state"] == "pending" else { return nil }
        return ["kind": "control", "task_id": task["id"], "expected_version": task["version"],
                "action": "cancel", "payload": ["queued_probe": admission["id"]]]
    }
}

struct WriterControl {
    let writer, config, task, owner, parent, body: J
    let grant: PreparationGrant
    let inspection: WriterInspection

    func matches(_ scope: PreparationScope) -> Bool {
        guard scope.project.id == owner.id,
              ["repository_identity", "repository_path", "base_revision", "display_name", "archived",
               "version", "settings", "queue_paused"].allSatisfy({ scope.project[$0] == owner[$0] }),
              scope.task == parent,
              let execution = WriterScope.validatedExecution(scope.state, projectID: owner.id),
              execution["profiles"].items.contains(where: { $0["current_revision"] == writer }),
              execution["configurations"].items.contains(config),
              !scope.projectSetup || execution["configurations"].items.first == config else { return false }
        let test = WriterTest(scope: scope, execution: execution, writer: writer, config: config)
        guard test.probe.id == task.id,
              ["version", "attention", "lifecycle", "task_access", "workspace_mode"].allSatisfy({
                  test.probe[$0] == task[$0]
              }),
              test.probe["workflow"]["selection_revision"] == task["workflow"]["selection_revision"],
              test.probe["workflow"]["admission_state"] == task["workflow"]["admission_state"],
              test.probe["active_attempt"]["phase"] == task["active_attempt"]["phase"],
              test.probe["active_attempt"]["status"] == task["active_attempt"]["status"],
              case .control(let name, let title) = test.nextAction(),
              case .send(let next) = test.checked(.control(name, title), inspection: inspection)
        else { return false }
        return next.body == body && next.grant == grant
    }
}

private struct WriterTest {
    let scope: PreparationScope
    let writer, config, admission, probe: J

    init(scope: PreparationScope, execution: J, writer: J, config: J) {
        self.scope = scope
        self.writer = writer
        self.config = config
        let receipt = (scope.replies["writer-refresh"] ?? scope.replies["writer-prepare"])?["result"]
        admission = execution["admissions"].items.first {
            $0["id"] == receipt?["entity_id"] && $0["profile_revision_id"] == writer["id"] &&
                $0["execution_config_revision_id"] == config["id"]
        } ?? .null
        probe = writerProbeTask(scope.state, project: scope.project, admission: admission, writer: writer, config: config)
    }

    enum Action {
        case prepare, verified, queue, activate
        case control(String, String)
        case stop(PreparationStep)
    }

    func nextAction() -> Action {
        // A matching pair of IDs can have historical or superseded tests.
        // Ask the host which record matches the current project and policy.
        guard scope.replies["writer-prepare"] != nil else {
            return .prepare
        }
        if let queued = scope.replies["writer-test"]?["result"] {
            guard queued["entity_id"] == admission["id"], queued["detail"]["probe_task_id"] == admission["probe_task_id"]
            else { return .stop(.blocked(testChanged)) }
        }
        if admission["state"] == "activated" { return .verified }
        guard admission["state"] == "pending", scope.replies["writer-activate"] == nil else {
            return .stop(.blocked(testChanged))
        }
        if admission["probe_task_id"].isNull {
            guard admission["probe_available"].flag, admission.fields["probe_unavailable_reason"] == J.null else {
                let reason = admission["probe_unavailable_reason"].text
                return .stop(.blocked(reason.isEmpty ? "Check this agent in Tools before trying again." : reason))
            }
            return .queue
        }
        let task = probe
        guard !task.isNull, task.id != scope.task.id, task["workspace_mode"] == "isolated_worktree",
              !task["archived"].flag, task["version"].number != nil else { return .stop(.blocked(testChanged)) }
        let run = task["workflow"]["run"], attempt = task["active_attempt"]
        switch task["lifecycle"].text {
        case "ready":
            let queue = TicketQueueState(task: task, project: scope.project, decisions: scope.state["decisions"].items)
            if task["attention"] == "run_next_requested" { return .stop(.wait("Preparing the agent test…")) }
            if queue.canPrepare && run.isNull {
                return control("run_next", "Preparing the agent test", task: task)
            }
            if queue.eligibleForChecks || queue.decision["reason_code"] == "scheduler.repository_claim_active" {
                return .stop(.wait("Waiting for the agent test to start…"))
            }
            return .stop(.blocked("Agent check paused. " + queue.progress.message + "\nOpen Project setup → History and choose View agent check."))
        case "awaiting_review":
            guard run["stage"] == "result_submitted_waiting_for_stop" else { return .stop(.blocked(testChanged)) }
            return .stop(.wait("Checking the agent’s test result…"))
        case "in_progress":
            guard !attempt.id.isEmpty, run["attempt_id"] == attempt["id"] else { return .stop(.blocked(testChanged)) }
            if run["stage"] == "blocked" && run["stage_reason"].present {
                return .stop(.blocked(run["stage_reason"].text + " Open History and choose View agent check."))
            }
            if let input = sessionStep(task, attempt: attempt) { return .stop(input) }
            if run["stage"] == "waiting_to_start" && attempt["status"] == "held" {
                guard canStartPreparedTest(task, attempt: attempt) else { return .stop(.blocked(testChanged)) }
                return control("continue", "Starting the agent test", task: task)
            }
            guard ["waiting_to_start", "writing", "result_submitted_waiting_for_stop"].contains(run["stage"].text) else {
                return .stop(.blocked("Open Project setup → History and choose View agent check. If the check failed, choose Cancel task before trying again."))
            }
            return .stop(.wait("Testing the agent in a separate copy…"))
        case "done":
            return run["stage"] == "probe_evidence_recorded" ? .activate : retryAction
        case "cancelled":
            return retryAction
        default: return .stop(.blocked(testChanged))
        }
    }

    // A terminal check may be replaced only with a fresh approval. A grant for
    // queuing or continuing a check never authorizes its replacement.
    private var retryAction: Action {
        let previous = ["writer-test", "writer-run_next-\(probe.id)", "writer-continue-\(probe.id)"]
        guard previous.allSatisfy({ scope.replies[$0] == nil }) else {
            return .stop(.blocked("The check ended without usable results. Dismiss this message, then check the agent again in Project setup."))
        }
        guard probe["lifecycle"].oneOf("done", "cancelled"), admission["probe_available"].flag,
              admission.fields["probe_unavailable_reason"] == J.null else {
            return .stop(.blocked(testChanged))
        }
        return .queue
    }

    private func control(_ action: String, _ title: String, task: J) -> Action {
        let id = "writer-\(action)-\(task.id)"
        guard scope.replies[id] == nil else { return .stop(.wait("Waiting for the agent test to start…")) }
        return .control(action, title)
    }

    private func sessionStep(_ task: J, attempt: J) -> PreparationStep? {
        let requests = scope.state["attention"].items.filter { row in
            let target = row["target"]
            return target["task_id"] == task["id"] && target["project_id"] == scope.project["id"] &&
                (target["attempt_id"].isNull || target["attempt_id"] == attempt["id"]) &&
                ["session", "permission_request"].contains(target["kind"].text)
        }
        if let permission = requests.first(where: { $0["target"]["kind"] == "permission_request" }) {
            let target = permission["target"]
            guard !permission.id.isEmpty, target["attempt_id"] == attempt["id"], scope.state.resolves(target) else {
                return .wait("Check the pending request in More → Sessions → Needs you.")
            }
            return .reviewPermission(permission)
        }
        // A superseded admission can still have a live session for these same settings.
        let active = scope.state["active_sessions"].items.filter {
            $0["task_id"] == task["id"] && $0["attempt_id"] == attempt["id"] && $0["status"] == "running"
        }
        if requests.isEmpty && active.isEmpty { return nil }
        guard active.count == 1, let session = active.first, !session.id.isEmpty,
              requests.allSatisfy({ $0["target"]["session_id"] == session["id"] }) else {
            return .wait("Check the agent’s status in More → Sessions.")
        }
        let prompt = session["native_prompt"]
        if !requests.isEmpty || (!prompt.isNull && !prompt["dismissed"].flag) {
            return .session(session.id, "Check the session for a current request.")
        }
        return task["workflow"]["run"]["stage"] == "writing"
            ? .session(session.id, "Testing the agent in a separate copy…") : nil
    }

    private func canStartPreparedTest(_ task: J, attempt: J) -> Bool {
        guard task["attention"] == "paused", attempt["phase"] == "agent_execution",
              !scope.state["active_sessions"].items.contains(where: {
            $0["task_id"] == task["id"] && $0["attempt_id"] == attempt["id"]
        }) else { return false }
        let decisions = scope.state["decisions"].items.filter { row in
            let subject = row["subject"]
            return subject["task_id"] == task["id"] && subject["project_id"] == task["project_id"] &&
                subject["attempt_id"] == attempt["id"]
        }
        guard decisions.count == 1, let decision = decisions.first else { return false }
        let observed = decision["observed_revision"]
        return observed["task_version"] == task["version"] && observed["attempt_phase"] == attempt["phase"] &&
            decision["control_policy"]["allowed_controls"].items.contains("continue")
    }

    private func matchesProof(_ inspection: WriterInspection) -> Bool {
        guard let proof = writerEvidence(scope.state, admission: admission, task: probe, writer: writer) else { return false }
        return proof["status"] == "supported" && proof["version"].text == inspection.version &&
            proof["writer_installation_key"].text == inspection.installationKey
    }

    func checked(_ action: Action, inspection: WriterInspection) -> PreparationStep {
        let details = "\(TicketRole(writer).summary) · CLI \(inspection.version)\nConfiguration \(config["revision"].number ?? 0) · \(scope.project["base_revision"].text)"
        let key = "\(admission.id)-\(inspection.installationKey)"
        switch action {
        case .stop(let reason): return reason
        case .prepare:
            return scope.writerCommand("writer-prepare", "Checking previous tests",
                ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                 "execution_config_revision_id": config["id"]])
        case .verified:
            if !matchesProof(inspection) {
                guard scope.replies["writer-refresh"] == nil, scope.replies["writer-test"] == nil,
                      scope.replies["writer-activate"] == nil else { return .blocked(testChanged) }
                let grant = PreparationGrant("refresh-\(key)", "Prepare a new agent test?",
                    "\(details)\n\nThere’s no matching check for this installation. Your current approval stays in place until you activate the new one. Preparing won’t run an agent.",
                    presentation: .init(heading: "Prepare a new agent test?", button: "Prepare test"))
                let current = admission["id"]
                return scope.writerCommand("writer-refresh", "Preparing a new agent test",
                    ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                     "execution_config_revision_id": config["id"], "replace_admission_id": current], grant: grant) {
                    $0["result"]["state"] == "pending" && $0["result"]["entity_id"] != current
                }
            }
            return .writer(configuration: config.id, profile: writer.id)
        case .activate:
            guard matchesProof(inspection) else {
                return checked(retryAction, inspection: inspection)
            }
            let replaces = scope.execution["admissions"].items.contains {
                $0["profile_revision_id"] == writer["id"] && $0["execution_config_revision_id"] == config["id"] &&
                    $0["state"] == "activated"
            }
            let warning = replaces ? " This replaces an earlier check. Older tasks may be unable to resume." : ""
            let grant = PreparationGrant("activate-\(key)-\(probe.id)", "Enable Single agent",
                "\(details)\n\nThe test passed. Allow this agent to work on tasks in this project.\(warning) Enabling this agent won’t run a task.",
                presentation: .init(heading: "Use this agent for new tasks?", button: "Enable Single agent"))
            return scope.writerCommand("writer-activate", "Activating the verified agent",
                ["kind": "activate_profile_admission", "admission_id": admission["id"]], grant: grant)
        case .queue, .control:
            guard scope.state["scoped_writer_probes"] == true, admission["prepared_scope_hash"].present,
                  scope.project.has("repository_identity", "base_revision") else {
                return .blocked("Update the service and review a fresh agent test in Project setup.")
            }
            let expected: J = ["profile_revision_id": writer["id"], "execution_config_revision_id": config["id"],
                               "prepared_scope_hash": admission["prepared_scope_hash"], "base_revision": scope.project["base_revision"],
                               "writer_installation_key": .string(inspection.installationKey)]
            let existing: String
            if case .control = action, scope.replies["writer-test"] == nil {
                existing = admission["probe_task_id"].text
            } else {
                existing = ""
            }
            let title = existing.isEmpty ? "Run one agent test?" : "Resume agent test?"
            let effect = existing.isEmpty ? "This test replaces any earlier unapproved result." :
                "This continues the existing check. No new test will be queued."
            let hint = PreparationPresentation(
                heading: existing.isEmpty ? "Can this agent work on this project?" : "Resume this agent test?",
                button: existing.isEmpty ? "Check agent" : "Resume test",
                usage: "Uses your AI accounts’ allowance",
                points: [.init(symbol: "folder", title: "Changes stay in the separate copy",
                               detail: "Your original files and local edits stay unchanged.")]
            )
            let grant = PreparationGrant("test-\(key)-\(existing)", title,
                "\(details)\n\n\(effect) The agent can read and edit a separate copy. It can make multiple paid requests and start immediately, even in Manual mode. Your queue settings won’t change." + scope.checkNotice,
                presentation: hint)
            if case .control(let name, let title) = action {
                let binding = admission["probe_binding"]
                guard binding.matches(expected, "prepared_scope_hash", "base_revision", "writer_installation_key"),
                      name != "run_next" || probe["active_attempt"].isNull,
                      !scope.state["active_sessions"].items.contains(where: { $0["task_id"] == probe["id"] }) else {
                    return .blocked(name == "run_next" ?
                        "The installation or test changed. Cancel this queued check and review a fresh test." :
                        "The installation or test changed. Cancel the old test in History and review a fresh test.")
                }
                let payload: J = ["probe": expected, "project_id": scope.project["id"],
                                  "admission_id": admission["id"], "attempt_id": probe["active_attempt"]["id"]]
                let body: J = ["kind": "control", "task_id": probe["id"], "action": .string(name),
                               "expected_version": probe["version"], "payload": payload]
                var command = PreparationCommand("writer-\(name)-\(probe.id)", title, body, grant: grant)
                command.writerControl = WriterControl(writer: writer, config: config, task: probe, owner: scope.project,
                    parent: scope.task, body: body, grant: grant, inspection: inspection)
                return .send(command)
            }
            return scope.writerCommand("writer-test", "Queuing the agent test",
                ["kind": "probe_profile_admission", "admission_id": admission["id"], "expectation": expected], grant: grant)
        }
    }
}
