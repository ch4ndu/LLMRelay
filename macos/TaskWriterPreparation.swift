import Foundation

typealias WriterInspection = (version: String, installationKey: String, issue: String?)

@MainActor
func nextWriterPreparation(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
    let prepared = scope.replies["writer-refresh"] ?? scope.replies["writer-prepare"]
    if !scope.main, !scope.paidTests, let writer = scope.writer, let prepared {
        let admission = scope.execution.row("admissions", prepared["result"]["entity_id"].text)
        if admission.fields["probe_task_id"] == .null {
            let (installation, check) = try await inspectSelection(writer.config, model: model)
            let inspection = try await writerInspection(installation, check: check, model: model,
                                                        fullAccess: scope.fullAccess, main: false)
            if let issue = inspection.issue { return .blocked(issue) }
            guard installation.mapsFirstUse("writer") else {
                return .blocked("\(providerName(writer.provider)) has no local Single agent mapping for this installation. Check AI tools or select another agent. For a compatible version, review paid tests in Project setup.")
            }
            return try await writerPreparation(scope, firstUse: true) { _ in inspection }
        }
    }
    return try await writerPreparation(scope) {
        try await inspectWriterProbe($0, model: model, fullAccess: scope.fullAccess, main: scope.main)
    }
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
            selection["workspace_mode"].text == (main ? "main_checkout" : "isolated_worktree") &&
            task["workspace_mode"] == selection["workspace_mode"] &&
            selection["execution_config_revision_id"].text == configuration &&
            selection["profile_revision_id"].text == profile
    }
}

@MainActor
func writerPreparation(_ scope: PreparationScope, firstUse: Bool = false,
                       inspect: @MainActor (J) async throws -> WriterInspection) async throws -> PreparationStep {
    guard !scope.main || (!scope.projectSetup && !scope.fullAccess) else { return .blocked(writerChanged) }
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
    let previous = settings.first { $0.id == scope.configurationID } ?? .null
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
        let prior = scope.configurationID.isEmpty ? J.int(0) : previous["revision"]
        let saved = config["configuration"]
        guard config["revision"].follows(prior), config["content_hash"] == savedConfig["detail"]["content_hash"],
              saved["base_revision"] == scope.project["base_revision"],
              scope.guides == nil || saved["guidance"].items.map({ $0["path"].text }) == scope.guides else {
            return .blocked(writerChanged)
        }
    }
    if let savedProfile {
        guard !profile.id.isEmpty, profile["id"] == savedProfile["entity_id"],
              writer["instructions_hash"].text == desktopDigest("") else { return .blocked(writerChanged) }
    }
    if scope.projectSetup {
        guard scope.task.isNull, (settings.first?.id ?? "") == configID else { return .blocked(writerChanged) }
        if scope.checks == nil {
            let local = try await inspect(choice.config)
            if let issue = local.issue { return .blocked(issue) }
            return .chooseChecks([])
        }
    }
    let commands = scope.checks ?? []
    let prior = previous["configuration"]
    let savedPaths = prior["guidance"].items.map { $0["path"].text }
    let paths = scope.guides ?? savedPaths
    let olderCommit = !savedPaths.isEmpty && prior["base_revision"] != scope.project["base_revision"]
    let changedGuides = paths != savedPaths || (olderCommit && scope.guides != nil)
    let saveConfig = savedConfig == nil && (configID.isEmpty || !commands.isEmpty || changedGuides)
    if scope.projectSetup && (saveConfig || profileID.isEmpty) {
        guard paths.count <= 32, Set(paths).count == paths.count, paths.allSatisfy(containedGuidePath) else {
            return .blocked("Review the selected project instructions. Choose up to 32 different files.")
        }
        var changes = [choice.summary, "Starting commit \(scope.project["base_revision"].text)"]
        if scope.configurationID.isEmpty {
            changes.append("Use moderate coverage. " + writerDefaultDocumentationPolicy)
        } else if !commands.isEmpty || changedGuides {
            if olderCommit && scope.guides == nil {
                return .blocked("The saved instructions refer to an older commit. Review the files in Project setup.")
            }
            changes.append("Save a new revision and keep existing tests and policies. You may need to recheck agents that use older settings.")
        }
        changes.append(paths.isEmpty ? "No project instruction files selected." :
            "Project instructions shared with the agent\n" + paths.joined(separator: "\n"))
        if !commands.isEmpty {
            changes.append("Save these tests in the workspace root, with a 10 minute limit each. You’ll approve execution separately.\n" + commands.joined(separator: "\n"))
        }
        if profileID.isEmpty {
            changes.append("Save a new agent with no extra instructions. It can edit a separate workspace after you approve access.")
        }
        changes.append("Saving won’t run an agent or execute tests.")
        let grant = PreparationGrant("writer-settings-\(scope.project.id)", "Save agent settings?", changes.joined(separator: "\n\n"),
                                     presentation: .init(heading: "Save agent settings?", button: "Save settings"))
        if saveConfig {
            let retained = config["checks"].items
            guard retained.isEmpty || commands.isEmpty, retained.count + commands.count <= 32,
                  commands.allSatisfy({ $0.utf8.count <= 4096 }) else { return .blocked(writerChanged) }
            // Keep argv checks, working directories and limits intact across a guidance-only revision.
            let existing = retained.map { J.object($0.fields.filter { $0.key != "id" }) }
            let added = commands.enumerated().map { index, text -> J in
                ["check_key": .string("test_\(index + 1)"), "command_kind": "exact_shell",
                 "shell_command": .string(text), "original_text": .string(text), "timeout_seconds": 600, "cwd": "."]
            }
            let defaults: J = [
                "testing_coverage": configID.isEmpty ? "moderate" : prior["testing_coverage"],
                "documentation_policy": configID.isEmpty ? .string(writerDefaultDocumentationPolicy) : prior["documentation_policy"],
                "guidance_paths": .array(paths.map(J.string)), "checks": .array(existing + added)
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
    let action = test.nextAction(firstUse: firstUse)
    if case .stop(let reason) = action { return reason }
    let inspection = try await inspect(writer)
    if let issue = inspection.issue { return .blocked(issue) }
    guard J.string(inspection.version).present, J.string(inspection.installationKey).present else {
        return .blocked("Argus Prime couldn’t identify this installation. Check it in Settings → AI tools and try again.")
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

func recordedWriterAttempt(_ probe: J, admission: J) -> J? {
    let run = probe["workflow"]["run"]
    guard admission.has("id", "probe_task_id"), admission["probe_task_id"] == probe["id"],
          probe["lifecycle"] == "done", run["stage"] == "probe_evidence_recorded",
          run["probe_admission_id"] == admission["id"], run["attempt_id"].present,
          probe["active_attempt"].isNull || probe["active_attempt"]["id"] == run["attempt_id"] else { return nil }
    return run["attempt_id"]
}

enum PendingWriterAttempt {
    case current(J), changedBase, invalid

    init(_ probe: J, admission: J, project: J) {
        let active = probe["active_attempt"]
        // Unscoped checks have a null binding. The completed attempt still records its starting commit.
        guard admission["state"] == "pending", project.has("id", "base_revision"),
              probe["project_id"] == project["id"],
              let id = recordedWriterAttempt(probe, admission: admission),
              active["id"] == id, active["base_revision"].present,
              let binding = admission.fields["probe_binding"],
              binding.isNull || binding["base_revision"] == active["base_revision"] else {
            self = .invalid
            return
        }
        self = active["base_revision"] == project["base_revision"] ? .current(id) : .changedBase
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
        case prepare, verified, queue, local
        case activate(J)
        case control(String, String)
        case stop(PreparationStep)
    }

    private var reviewedTest: Bool {
        scope.replies.keys.contains {
            $0 == "writer-test" || $0.hasPrefix("writer-run_next-") || $0.hasPrefix("writer-continue-")
        }
    }

    private var reviewPendingReplacement: Bool {
        guard scope.projectSetup, scope.paidTests, !reviewedTest, scope.replies["writer-refresh"] == nil,
              scope.replies["writer-activate"] == nil, scope.replies["writer-local"] == nil else { return false }
        return scope.execution["admissions"].items.contains {
            $0["state"] == "pending" && $0["profile_revision_id"] == writer["id"] &&
                $0["execution_config_revision_id"] == config["id"] &&
                ($0.fields["probe_task_id"] == .null || $0["probe_task_id"].present)
        }
    }

    func nextAction(firstUse: Bool = false) -> Action {
        // A matching pair of IDs can have historical or superseded tests.
        // Ask the host which record matches the current project and policy.
        guard scope.replies["writer-prepare"] != nil else {
            return .prepare
        }
        if let queued = scope.replies["writer-test"]?["result"] {
            guard queued["entity_id"] == admission["id"], queued["detail"]["probe_task_id"].present,
                  queued["detail"]["probe_task_id"] == admission["probe_task_id"]
            else { return .stop(.blocked(testChanged)) }
        }
        for action in ["run_next", "continue"] {
            let prefix = "writer-" + action + "-"
            if scope.replies.keys.contains(where: { $0.hasPrefix(prefix) && $0 != controlID(action) }) {
                return .stop(.blocked(testChanged))
            }
        }
        if let activated = scope.replies["writer-activate"]?["result"] {
            guard admission["state"] == "activated", activated["entity_id"] == admission["id"],
                  let attempt = recordedWriterAttempt(probe, admission: admission),
                  activated["detail"]["probe_task_id"] == probe["id"],
                  activated["detail"]["attempt_id"] == attempt else { return .stop(.blocked(testChanged)) }
        }
        if let activated = scope.replies["writer-local"]?["result"] {
            guard firstUse, admission["state"] == "activated", activated["entity_id"] == admission["id"],
                  admission["first_use_id"] == activated["detail"]["first_use_id"] else { return .stop(.blocked(testChanged)) }
        }
        if admission["state"] == "activated" { return .verified }
        guard admission["state"] == "pending" else {
            return .stop(.blocked(testChanged))
        }
        if admission["probe_task_id"].isNull {
            guard !reviewedTest else { return .stop(.blocked(testChanged)) }
            if firstUse && !scope.main && !scope.paidTests {
                guard admission.fields["probe_task_id"] == .null, admission["prepared_scope_hash"].present,
                      admission.fields["first_use_id"] == nil else { return .stop(.blocked(testChanged)) }
                return .local
            }
            guard admission["probe_available"].flag, admission.fields["probe_unavailable_reason"] == J.null else {
                let reason = admission["probe_unavailable_reason"].text
                return .stop(.blocked(reason.isEmpty ? "Check this agent in Settings → AI tools before trying again." : reason))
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
            if task["attention"] == "run_next_requested" {
                return .stop(.wait(scope.state.taskWait(task) ?? "Preparing the agent test…"))
            }
            if queue.canPrepare && run.isNull {
                return control("run_next", "Preparing the agent test")
            }
            if queue.decision["reason_code"] == "scheduler.repository_claim_active" {
                return .stop(.wait(queue.progress.message))
            }
            if queue.eligibleForChecks {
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
                return control("continue", "Starting the agent test")
            }
            guard ["waiting_to_start", "writing", "result_submitted_waiting_for_stop"].contains(run["stage"].text) else {
                return .stop(.blocked("Open Project setup → History and choose View agent check. If the check failed, choose Cancel task before trying again."))
            }
            return .stop(.wait("Testing the agent in a separate copy…"))
        case "done":
            guard run["stage"] == "probe_evidence_recorded" else { return retryAction }
            switch PendingWriterAttempt(probe, admission: admission, project: scope.project) {
            case .current(let id): return .activate(id)
            case .changedBase: return retryAction
            case .invalid: return .stop(.blocked(testChanged))
            }
        case "cancelled":
            return retryAction
        default: return .stop(.blocked(testChanged))
        }
    }

    // A terminal check may be replaced only with a fresh approval. A grant for
    // queuing or continuing a check never authorizes its replacement.
    private var retryAction: Action {
        guard !reviewedTest else {
            return .stop(.blocked("This check has ended. Review History before choosing another paid test in Project setup."))
        }
        guard scope.projectSetup && scope.paidTests else {
            return .stop(.blocked("Review this check in Project setup → History. Choose Review paid tests in setup to request a new check."))
        }
        guard probe["lifecycle"].oneOf("done", "cancelled"), admission["probe_available"].flag,
              admission.fields["probe_unavailable_reason"] == J.null else {
            return .stop(.blocked(testChanged))
        }
        return .queue
    }

    private func controlID(_ action: String) -> String {
        let id = "writer-\(action)-\(probe.id)"
        return action == "continue" ? id + "-" + probe["workflow"]["run"]["attempt_id"].text : id
    }

    private func control(_ action: String, _ title: String) -> Action {
        guard scope.replies[controlID(action)] == nil else { return .stop(.wait("Waiting for the agent test to start…")) }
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
            return scope.writerCommand("writer-prepare", "Checking saved access",
                ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                 "execution_config_revision_id": config["id"]])
        case .verified:
            if admission["first_use_id"].present && !scope.main && !scope.paidTests &&
                scope.execution.localWriter(profile: writer.id, configuration: config.id) == admission {
                return .writer(configuration: config.id, profile: writer.id)
            }
            let reviewPending = reviewPendingReplacement
            if reviewPending || !matchesProof(inspection) {
                guard scope.replies["writer-refresh"] == nil, !reviewedTest,
                      scope.replies["writer-activate"] == nil, scope.replies["writer-local"] == nil else { return .blocked(testChanged) }
                let title = reviewPending ? "Review the replacement check?" : "Prepare an agent check?"
                let effect = reviewPending ? "Check the status of the pending test for these settings." :
                    "Look for an existing check or prepare one for these settings."
                let grant = PreparationGrant("refresh-\(key)", title,
                    "\(details)\n\n\(effect) Your current approval stays in place until you enable a replacement. This step won’t run an agent or use credits.",
                    presentation: .init(heading: title, button: reviewPending ? "Review check" : "Prepare check"))
                let current = admission["id"]
                return scope.writerCommand("writer-refresh", "Checking replacement access",
                    ["kind": "prepare_profile_admission", "profile_revision_id": writer["id"],
                     "execution_config_revision_id": config["id"], "replace_admission_id": current], grant: grant) {
                    $0["result"]["state"] == "pending" && $0["result"]["entity_id"] != current
                }
            }
            return .writer(configuration: config.id, profile: writer.id)
        case .local:
            let replaces = scope.execution["admissions"].items.contains {
                $0["profile_revision_id"] == writer["id"] && $0["execution_config_revision_id"] == config["id"] &&
                    $0["state"] == "activated"
            }
            let warning = replaces ? " This replaces an earlier activation. Older tasks may be unable to resume." : ""
            let grant = PreparationGrant("local-" + key, "Enable Single agent for separate workspaces",
                "\(details)\n\nCheck the tool and its permissions locally. No agent will start. The first real task can use provider credits and will pause if evidence is missing. Original folder access requires a separate check." + warning,
                presentation: .init(heading: "Use this agent in a separate workspace?", button: "Check and enable",
                                    usage: "Free · No model requests"))
            return scope.writerCommand("writer-local", "Checking the agent locally",
                ["kind": "activate_first_use", "admission_id": admission["id"]], grant: grant)
        case .activate(let attempt):
            let replaces = scope.execution["admissions"].items.contains {
                $0["profile_revision_id"] == writer["id"] && $0["execution_config_revision_id"] == config["id"] &&
                    $0["state"] == "activated"
            }
            // A same-key recheck leaves the active proof in place until this approval.
            let pending = admission.fields["pending_writer_check"]
            if let pending {
                guard pending.fields.count == 5,
                      pending.has("admission_id", "probe_task_id", "attempt_id", "version", "writer_installation_key"),
                      pending["admission_id"] == admission["id"], pending["probe_task_id"] == probe["id"],
                      pending["attempt_id"] == attempt else { return .blocked(testChanged) }
                guard pending["version"].text == inspection.version,
                      pending["writer_installation_key"].text == inspection.installationKey else {
                    return checked(retryAction, inspection: inspection)
                }
            } else if !matchesProof(inspection) {
                return checked(retryAction, inspection: inspection)
            }
            let warning = replaces || pending != nil ? " This replaces an earlier check. Older tasks may be unable to resume." : ""
            let result = "Test \(probe.id)\nAttempt \(attempt.text)"
            let grant = PreparationGrant("activate-\(key)-\(probe.id)-\(attempt.text)", "Enable Single agent",
                "\(details)\n\(result)\n\nThe test passed. Allow this agent to work on tasks in this project.\(warning) Enabling this agent won’t run a task.",
                presentation: .init(heading: "Use this agent for new tasks?", button: "Enable Single agent"))
            return scope.writerCommand("writer-activate", "Activating the verified agent",
                ["kind": "activate_profile_admission", "admission_id": admission["id"],
                 "probe_task_id": probe["id"], "attempt_id": attempt], grant: grant)
        case .queue, .control:
            if scope.projectSetup && !scope.paidTests {
                return .blocked("This agent has a separate test in progress or on record. Check History and select paid tests to review it, or choose another agent.")
            }
            guard scope.state["scoped_writer_probes"] == true, admission["prepared_scope_hash"].present,
                  scope.project.has("repository_identity", "base_revision") else {
                return .blocked("Update the service and review a fresh agent test in Project setup.")
            }
            let expected: J = ["profile_revision_id": writer["id"], "execution_config_revision_id": config["id"],
                               "prepared_scope_hash": admission["prepared_scope_hash"], "base_revision": scope.project["base_revision"],
                               "writer_installation_key": .string(inspection.installationKey)]
            let control: Bool
            if case .control = action { control = true } else { control = false }
            let resume = control && scope.replies["writer-test"] == nil
            let title = resume ? "Resume agent test?" : "Run one agent test?"
            let effect = resume ? "This continues the existing check. No new test will be queued." :
                "Run one new test. It replaces any previous unapproved result. Existing approvals stay in place until you enable a replacement."
            let hint = PreparationPresentation(
                heading: resume ? "Resume this agent test?" : "Run one paid agent test?",
                button: resume ? "Resume test" : "Run one test",
                usage: "Uses your AI accounts’ allowance",
                points: [.init(symbol: "folder", title: "Changes stay in the separate copy",
                               detail: "Your original files and local edits stay unchanged.")]
            )
            let attempt = probe["workflow"]["run"]["attempt_id"].text
            let grantKey = "test-\(key)-\(control ? "resume" : "queue")-\(probe.id)-\(attempt)"
            let previous = control ? scope.grants["writer-start-" + probe.id] : nil
            let grant = PreparationGrant(previous?.key ?? grantKey, title,
                "\(details)\n\n\(effect) The agent can read and edit a separate copy. It can make multiple paid requests and start immediately, even in Manual mode. Your queue settings won’t change." + scope.checkNotice,
                presentation: hint)
            if case .control(let name, let title) = action {
                let binding = admission["probe_binding"]
                guard previous == nil || (previous == grant && grant.key.hasPrefix("test-\(key)-")),
                      binding.matches(expected, "prepared_scope_hash", "base_revision", "writer_installation_key"),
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
                var command = PreparationCommand(controlID(name), title, body, grant: grant)
                command.writerControl = WriterControl(writer: writer, config: config, task: probe, owner: scope.project,
                    parent: scope.task, body: body, grant: grant, inspection: inspection)
                return .send(command)
            }
            return scope.writerCommand("writer-test", "Queuing the agent test",
                ["kind": "probe_profile_admission", "admission_id": admission["id"], "expectation": expected], grant: grant)
        }
    }
}
