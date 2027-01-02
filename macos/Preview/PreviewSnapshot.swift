import Foundation

struct PreviewSnapshot {
    let origin: Date
    let identity: DesktopIdentity
    let status: ServiceStatus
    let workspace: WorkspaceSnapshot
    let attention: BackgroundControl.Attention
    let state: J
    let review, plan, implementation, waiting, cancelled, draft, defaultDraft: J
    let notes: PreviewNotes
    let chatReviews: [J]
    let rounds: J
    let comparisonKeys: [J]
    let reportRecords: [J]
    let savedReports: J
    let harborLedger: [J]
    let roleSelections: [J]
    let roleInspection: J
    let initialChat: ChatTarget
    let chatOutput: [ChatTarget: Data]
    let savedPlan: J
    let compatibility: J = ["sequence": .null, "expires_at": .null, "updated_at": .null, "last_checked_at": .null,
                            "automatic": false, "local_checks": false, "expired": false, "problem": .null]

    static let nativeReview: J = [
        "version": 1,
        "claude": ["available": true, "reason": "", "review_key": .string(desktopDigest("preview claude")),
                   "executable": "/Preview-Only/bin/claude", "profiles": [J.nativeChatProfile]],
        "shell": ["available": true, "reason": "", "review_key": .string(desktopDigest("preview shell")),
                  "executable": "/Preview-Only/bin/zsh"],
        "environment": [["name": "HOME", "value": "/Preview-Only", "origin": "AgentPane service"],
                        ["name": "TERM", "value": "xterm-256color", "origin": "AgentPane terminal"]],
        "environment_note": "These sample values don’t come from this Mac.",
        "disclosures": [
            "This is your own terminal with your normal Mac account access. It can reach ordinary files outside the starting folder.",
            "It can change files and branches, run Git hooks, make commits and start jobs that keep running.",
            "Claude uses your own sign-in, settings, skills, hooks and permission choices. Sending may incur charges.",
            "Claude keeps its own conversation history. AgentPane does not record this terminal.",
            "Selected checkout lets managed tasks continue in separate worktrees, including local review commits. They share Git history with this folder. Other projects that overlap this folder or share its repository wait until the terminal closes.",
            "Choose folder pauses managed work in every project that contains the folder, sits inside it or shares its Git repository through a linked checkout until this terminal closes.",
            "With either choice, setup that copies live files or runs commands waits until this terminal closes. Target checkpoints, publication, merge, relinking and workspace cleanup wait too.",
            "A repository can have one open chat at a time.",
            "AgentPane data, backups and controls stay protected. Nothing typed here approves a task or an AgentPane request.",
            "Programs that start their own macOS sandbox may not run here. Programs that run as another user cannot receive input.",
            "Closing ends the terminal and its tracked work. Jobs you started in the background can continue. After 8,192 tracked processes the folder can stay held until the Mac restarts.",
        ]
    ]

    func initialCursor(for target: ChatTarget) -> Int64? {
        chatOutput[target].map { Int64($0.count) }
    }

    init(routes: Data, origin: Date, incarnation: UUID) throws {
        guard routes.count <= NativeClient.responseLimit else { throw DesktopError.tooLarge }
        let seed = try JSONDecoder().decode(J.self, from: routes)
        let revision = seed["revision"].text
        guard let cursor = Int64(revision), cursor >= 0, String(cursor) == revision,
              origin.timeIntervalSinceReferenceDate.isFinite, J.string(incarnation.uuidString).planUUID
        else { throw DesktopError.invalid }
        self.origin = origin
        let session = incarnation.uuidString.lowercased()
        let root = "/Preview-Only/Session-" + session
        let identity = DesktopIdentity(instanceKey: desktopDigest(root), incarnation: session)
        self.identity = identity
        status = ServiceStatus(instance_key: identity.instanceKey, data_dir: root, incarnation: session,
                               generation: nil, installed: false, login_enabled: false, login_pending: nil,
                               desired_running: true, pending_installation: false, observed: .running,
                               startup_state: nil, installed_executable_sha256: nil, bundledSHA256: nil,
                               has_workspace_data: true)

        let roles = seed["roles"]
        (roleSelections, roleInspection) = try Self.inspection(roles)
        let harbor = try Self.project(seed["harbor"], roles: roles)
        let quay = try Self.project(seed["quay"], roles: roles)
        let story = seed["review"], boarding = seed["plan"]
        guard harbor["repository_path"] != quay["repository_path"], seed["service_day_note"].present,
              story.has("check", "verification", "handoff"),
              boarding.has("check", "feedback"), seed["waiting"]["blocker"].present else { throw DesktopError.invalid }
        var result = try Self.task(story, project: harbor, lifecycle: "awaiting_review", order: 1)
        var consent = try Self.task(boarding, project: harbor, lifecycle: "in_progress", order: 2)
        var running = try Self.task(seed["implementation"], project: quay, lifecycle: "in_progress", order: 3)
        var queued = try Self.task(seed["waiting"], project: quay, lifecycle: "ready", order: 4)
        let cancelled = try Self.task(seed["cancelled"], project: harbor, lifecycle: "cancelled", order: 5)
        // One draft has its own Codex and Claude team. The other inherits Antigravity, so it can't take task permissions.
        let draft = try Self.task(seed["draft"], project: harbor, lifecycle: "backlog", order: 6)
        let defaultDraft = try Self.task(seed["default_draft"], project: harbor, lifecycle: "backlog", order: 7)
        func ago(_ minutes: Int) -> J {
            .string(origin.addingTimeInterval(-60 * Double(minutes)).ISO8601Format())
        }
        let (first, earlier) = try Self.round(story["first"], attempt: story["attempt_id"], project: harbor,
                                              parent: harbor["base_revision"], date: ago(46))
        let (second, saved) = try Self.round(story["second"], attempt: story["attempt_id"], project: harbor,
                                             parent: first["commit"], date: ago(18))
        let copyID: J = "cutoff-review-copy"
        let publication: J = ["id": "cutoff-publication", "completed_at": saved["created_at"], "snapshot_id": saved["id"]]
        // TRIP selects a separate copy for feedback before a person decides what to keep.
        var copy = saved
        copy["id"] = copyID
        copy["kind"] = "accepted"
        copy["created_at"] = ago(4)
        result["snapshots"] = [earlier, saved, copy]
        result["attention"] = "needs_human_review"
        result["priority"] = 1
        var attempt = try Self.attempt(story, project: harbor, phase: "awaiting_human_review", approved: ago(70))
        attempt["candidate_publication"] = publication
        attempt["candidate_hash"] = second["candidate_hash"]
        attempt["accepted_snapshot_id"] = copyID
        attempt["manager_conformance_revision"] = 1
        result["active_attempt"] = attempt
        let notes = try PreviewNotes(seed["service_day_note"], task: result, approvedAt: ago(75), checkedAt: ago(74),
                                     savedAt: ago(73), deliveredAt: ago(68))
        result["knowledge"] = notes.taskProjection
        consent["active_attempt"] = try Self.attempt(boarding, project: harbor, phase: "awaiting_plan_approval", approved: .null)
        running["active_attempt"] = try Self.attempt(seed["implementation"], project: quay, phase: "implementation", approved: ago(8))

        let check = Self.check(story, project: harbor)
        let planCheck = Self.check(boarding, project: harbor)
        let failed = Self.run(check, attempt: attempt, round: first, date: ago(42), passed: false)
        let repaired = Self.run(check, attempt: attempt, round: second, date: ago(15), passed: true)
        let selections = try [Self.selection(result, check: check, latest: repaired),
                              Self.selection(consent, check: planCheck, latest: .null)]
        var sessions: [J] = []
        func reviewRecord(_ id: J, kind: J, hash: J, verdict: J, feedback: J, minutesAgo: Int) -> J {
            let task = kind == "plan" ? consent : result
            let start = ago(minutesAgo + 1), finish = ago(minutesAgo)
            let role = kind == "plan" ? "plan_reviewer" : kind == "final" ? "final_verifier" : "code_reviewer"
            let generation = J.string("generation-" + id.text)
            let sessionID = J.string("session-" + id.text)
            let attemptID = task["active_attempt"]["id"]
            sessions.append(["id": sessionID, "project_id": task["project_id"], "task_id": task["id"],
                             "attempt_id": attemptID, "role_generation_id": generation, "role": .string(role),
                             "provider": roles[role]["provider"], "status": "exited", "generation_status": "exited",
                             "transcript_epoch": .null, "setup_operation_id": .null, "updated_at": finish,
                             "process_identity": ["observed_started_at": start]])
            return ["id": id, "kind": kind, "attempt_id": attemptID, "candidate_hash": hash, "verdict": verdict,
                    "feedback": feedback, "created_at": start, "updated_at": finish, "delivery_state": "finished",
                    "session_id": sessionID, "role_generation_id": generation, "settings_revision": 1]
        }
        let prior = reviewRecord("code-1", kind: "code", hash: first["candidate_hash"], verdict: "request_changes",
                                 feedback: story["first"]["finding"], minutesAgo: 40)
        let current = reviewRecord("code-2", kind: "code", hash: second["candidate_hash"], verdict: "approved",
                                   feedback: story["second"]["finding"], minutesAgo: 12)
        let final = reviewRecord("final-2", kind: "final", hash: second["candidate_hash"], verdict: "approved",
                                 feedback: story["verification"], minutesAgo: 7)
        let approvedPlan = reviewRecord("boarding-review", kind: "plan", hash: consent["active_attempt"]["plan_hash"],
                                        verdict: "approved", feedback: boarding["feedback"], minutesAgo: 25)
        result["reviews"] = [prior, current, final]
        consent["reviews"] = [approvedPlan]
        Self.bindReviews(&result, sessions: sessions, check: check, runs: [failed, repaired], candidate: saved)
        Self.bindReviews(&consent, sessions: sessions, check: planCheck, runs: [], candidate: .null)

        let resultRequest = Self.request(&result, date: copy["created_at"], title: "Result ready for your review",
                                         reason: story["handoff"])
        let planRequest = Self.request(&consent, date: approvedPlan["updated_at"], title: "Plan ready for your approval",
                                       reason: boarding["feedback"])
        let requests = [resultRequest, planRequest]
        let writer = Self.liveSession(Self.liveWriter, task: running, decisions: 2, deliveries: 1, started: ago(8))
        let manager = Self.liveSession(Self.liveManager, task: running, decisions: 1, deliveries: 0, started: ago(9))
        sessions += [writer, manager]
        var sent = Self.permission("preview-sent", session: writer, task: running, command: "git diff --stat",
                                   reason: "Check which files changed.", asked: ago(6), deadline: ago(-480))
        for (key, value) in ["revision": 2, "state": "approved_once", "actionable": false, "delivery_state": "reserved",
                             "decision_kind": "approve_once", "decision_actor": "authenticated_human", "decided_at": ago(5),
                             "reserved_behavior": "allow", "delivery_reserved_at": ago(5)] as [String: J] { sent[key] = value }
        var reusable = Self.permission("preview-tests", session: writer, task: running, command: "./gradlew test --tests ServiceDayTest",
                                       reason: "Run the focused tests for this change.", asked: ago(4), deadline: ago(-480))
        reusable["family_preview"] = Self.permissionRules(writer, project: quay, command: "./gradlew test")
        let sensitive = Self.permission("preview-sensitive", session: writer, task: running,
                                        command: "./publish-sample --token not-a-real-value",
                                        reason: "Publish the sample report.", asked: ago(3), deadline: ago(-480))
        let expiring = Self.permission("preview-expiring", session: manager, task: running, command: "git log --oneline -5",
                                       reason: "Review the latest commits before the next step.", asked: ago(2), deadline: ago(-10))
        let permissions = [sent, reusable, sensitive, expiring]
        running["progress"] = ["reason_code": "workflow.candidate_freeze_available", "responsible": "agentpane",
                               "responsible_role": .null, "waiting_reason": "Preparing the first set of changes for review.",
                               "waiting_since": .null, "next_operation": .null, "next_target": .null,
                               "last_meaningful_event": "report_handoff_ready", "last_meaningful_at": ago(2),
                               "last_agent_activity_at": .null, "activity": .null]
        queued["dependencies"] = [["task_id": running["id"], "integration_ref": .null, "verified_at": .null,
                                   "acceptance_outcome": .null]]
        let dependency = Self.dependency(queued, project: quay, parent: running, message: seed["waiting"]["blocker"])
        let decisions = [Self.decision(result), Self.decision(consent), Self.decision(running), dependency,
                         Self.readiness(draft), Self.readiness(defaultDraft)]
        let tasks = [result, consent, running, queued, cancelled, draft, defaultDraft]
        guard Set(tasks.map(\.id)).count == tasks.count,
              Set([result, consent, running].map { $0["active_attempt"].id }).count == 3 else { throw DesktopError.invalid }
        let plans = [Self.workspacePlan(result, project: harbor, head: second["commit"]),
                     Self.workspacePlan(consent, project: harbor, head: harbor["base_revision"]),
                     Self.workspacePlan(running, project: quay, head: quay["base_revision"]),
                     Self.workspacePlan(queued, project: quay, head: .null),
                     Self.workspacePlan(draft, project: harbor, head: .null),
                     Self.workspacePlan(defaultDraft, project: harbor, head: .null)]
        let idea = try Self.idea(seed["idea"], project: harbor)
        let chat = try Self.chats(seed["chats"], harbor: harbor, quay: quay)
        initialChat = chat.initial
        chatOutput = chat.output
        let state: J = [
            "schema": 8, "revision": seed["revision"], "incarnation": .string(session), "generated_at": ago(0),
            "projects": [harbor, quay], "tasks": .array(tasks), "active_sessions": .array(sessions),
            "workspace_plans": .array(plans), "workspace_cleanup": [], "deliveries": [], "target_notices": [],
            "attention": .array(requests), "task_actions": .array(requests.map(Self.action)),
            "decisions": .array(decisions), "continuation_actions": [], "task_end": [], "start_requests": [],
            "trip_checks": [check, planCheck], "checks": [repaired, failed],
            "trip_task_verification": .array(selections),
            "capacity": Self.capacity(harbor: harbor, quay: quay, parked: result),
            "chat": chat.projection, "chat_plan_origins": [], "ideas": [idea], "permission_rules": [],
            "permission_requests": .array(permissions), "trip_setups": [], "runtime_admissions": [], "trip_explorer": [],
            "trip_lanes": [], "recovery": [], "profile_sets": [], "task_recipes": [], "recipe_schedules": [],
            "production_role_restrictions": [], "capabilities": [], "controls": [], "guidance": [],
            "check_suites": [], "switches": [], "history": [], "restart_candidates": [], "workflow_execution": [],
            "provider_validation": ["batches": [], "proofs": []]
        ]
        let workspacePlan = state.workspacePlan(for: result)
        let rounds: J = ["task_id": result["id"], "version": result["version"], "branch": workspacePlan["task_branch"],
                         "base": workspacePlan["reserved_base"], "head": second["commit"], "rounds": [first, second],
                         "state": "local", "reason": "", "preview": .null, "action": .null, "progress": [], "files": []]
        guard state.chatProject(harbor.id) == harbor, state.chatProject(quay.id) == quay,
              state.validWorkspacePlans, state.validCapacity, state.validCleanupSummaries, state.validDeliveries,
              state.validTargetNotices, state.validPlanOrigins,
              permissions.allSatisfy({ state.permissionOwner($0, inspecting: true) != nil }), requests.allSatisfy({ state.resolves($0["target"]) }),
              rounds.matchesRounds(result.roundsQuery), rounds.matchesRoundPlan(workspacePlan),
              first["snapshot_id"] != second["snapshot_id"], ![first["snapshot_id"], second["snapshot_id"]].contains(copyID),
              DesktopForm.Scope.review(identity: identity, project: harbor, task: result) != nil else { throw DesktopError.invalid }
        self.state = state
        (reportRecords, savedReports) = try Self.reports(result, story: story, prior: prior, date: ago(5))
        savedPlan = try Self.savedPlan(seed["saved_plan"], chat: chat.initial.row(in: state), project: harbor,
                                       reports: savedReports, state: state, date: ago(3))
        chatReviews = [Self.chatReview(harbor, managed: workspacePlan), Self.chatReview(quay, managed: plans[2])]
        self.notes = notes
        self.draft = draft
        self.defaultDraft = defaultDraft
        self.rounds = rounds
        review = result
        plan = consent
        implementation = running
        waiting = queued
        self.cancelled = cancelled
        comparisonKeys = Self.comparisons(result, first: first, second: second)
        let note = seed["service_day_note"]
        harborLedger = [
            Self.finding(consent, review: approvedPlan, sequence: 3, source: "boarding-finding"),
            Self.finding(result, review: prior, sequence: 2, source: "boundary-finding"),
            ["id": "service-day-note", "sequence": 1, "kind": "knowledge", "created_at": ago(75),
             "source_id": PreviewNotes.entryID, "text": note, "knowledge_hash": .string(desktopDigest(note.text)),
             "task_id": .null, "task_title": .null, "attempt_id": .null, "archived": false,
             "base_revision": .null, "candidate_hash": .null, "workspace": .null, "status": .null,
             "supersedes": .null, "superseded_by": .null]
        ]
        workspace = try Self.workspace(state, identity: identity)
        attention = try Self.attention(requests, identity: identity, revision: revision)
    }
}

extension PreviewSnapshot {
    static func encoded(_ value: J) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return String(decoding: try encoder.encode(value), as: UTF8.self)
    }

    static func digest(_ value: J) throws -> J { .string(desktopDigest(try encoded(value))) }

    /// The reference that a Chat plan saves for one saved report.
    static func planReport(_ document: J, task: J) -> J {
        let pin: J = ["task_id": task, "attempt_id": document["attempt_id"], "result_id": document["result_id"],
                      "document_id": document["id"], "revision": document["revision"], "sha256": document["sha256"]]
        return ["pin": pin, "name": document["name"], "format": document["format"], "role": document["role"],
                "provider": document["provider"], "created_at": document["created_at"]]
    }

    static func watchPage(epoch: J, after sequence: Int64) throws -> J {
        guard let sample = [liveWriter, liveManager].first(where: { $0.epoch == epoch.text }), (0...1).contains(sequence)
        else { throw DesktopError.invalid }
        let output = Data(sample.output.utf8).base64EncodedString()
        let frame: J = ["epoch": epoch, "sequence": 1, "encoding": "base64", "data": .string(output),
                        "captured_at": "2026-01-01T00:00:00Z", "gap": false]
        return ["frames": .array(sequence == 0 ? [frame] : []), "next_epoch": epoch, "next_sequence": 1, "has_more": false]
    }

    static func planBytes(_ input: J) throws -> J { .int(Int64(try encoded(input).utf8.count)) }

    // A plan records a 40-character Git commit. Every other sample revision is a SHA-256 digest.
    static func chatCommit(_ revision: J) -> J { .string(String(revision.text.prefix(40))) }
}

private extension PreviewSnapshot {
    struct LiveSample {
        let role, session, generation, epoch, output: String
    }

    static let liveWriter = LiveSample(
        role: "implementer", session: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a61",
        generation: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a62", epoch: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a63",
        output: "Sample implementer output. No agent is running.\r\n\r\nUpdated ServiceDay.kt\r\nUpdated ServiceDayTest.kt\r\n"
            + "\r\nWaiting for permission to run the focused tests.\r\n")
    static let liveManager = LiveSample(
        role: "manager", session: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a71",
        generation: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a72", epoch: "7a1f0c52-3d84-4b0e-9a57-1c2d3e4f5a73",
        output: "Sample manager output. No agent is running.\r\n\r\nChecking the latest commits before review.\r\n")

    static func liveSession(_ sample: LiveSample, task: J, decisions: Int64, deliveries: Int64, started: J) -> J {
        var launch = task.setting(sample.role)["config"]
        let provider = launch["provider"]
        launch["cwd"] = .string("/Preview-Only/Workspaces/" + task.id)
        return ["id": .string(sample.session), "project_id": task["project_id"], "task_id": task["id"],
                "attempt_id": task["active_attempt"]["id"], "role_generation_id": .string(sample.generation),
                "generation": 1, "has_newer_generation": false, "role": .string(sample.role), "provider": provider,
                "launch": launch, "status": "running", "generation_status": "running", "updated_at": started,
                "transcript_epoch": .string(sample.epoch), "native_session_id": .string("preview-native-" + sample.role),
                "setup_operation_id": .null, "capture_state": "capturing", "terminal_input_supported": false,
                "input_control": .null, "native_prompt": .null, "resume_count": 0,
                "process_identity": ["pid": 999999999, "process_group_id": 999999999, "native_start_marker": "preview",
                                     "observed_started_at": started],
                "permission_coverage": ["transcript_epoch": .string(sample.epoch), "actionable_count": .int(decisions),
                                        "pending_delivery_count": .int(deliveries), "unverified_ids": []]]
    }

    static func permission(_ id: String, session: J, task: J, command: String, reason: String, asked: J, deadline: J) -> J {
        ["id": .string(id), "revision": 1, "session_id": session["id"], "task_id": task["id"], "project_id": task["project_id"],
         "attempt_id": session["attempt_id"], "role_generation_id": session["role_generation_id"],
         "native_session_id": session["native_session_id"], "actor": session["role"], "provider": session["provider"],
         "tool_name": "Shell", "input": ["command": .string(command), "cwd": session["launch"]["cwd"]],
         "command_display": .string(command), "requested_access": "Run this command in the task folder",
         "reason": .string(reason), "created_at": asked, "deadline_at": deadline, "state": "pending", "actionable": true,
         "native_resolution": .null, "native_correlation_available": true, "delivery_state": "not_reserved",
         "family_preview": .null, "family_unavailable_reason": .null]
    }

    static func permissionRules(_ session: J, project: J, command: J) -> J {
        func preview(_ lifetime: J) -> J {
            ["lifetime": lifetime, "arguments": "all", "role": session["role"], "provider": session["provider"],
             "command_family": command, "coverage": "Any arguments, flags and targets",
             "configuration_binding": "Same provider settings", "warning": "Sample only. No rule can be saved in Preview.",
             "registered_root": project["repository_path"], "native_session": session["native_session_id"],
             "worktree": session["launch"]["cwd"]]
        }
        return ["session": preview("session"), "project": preview("project")]
    }

    static func inspection(_ roles: J) throws -> ([J], J) {
        var choices: [J] = []
        guard Set(roles.fields.keys) == Set(RunRole.tripOrder) else { throw DesktopError.invalid }
        for role in RunRole.tripOrder {
            let choice = TicketRole(roles[role])
            guard choice.complete, choice.config == roles[role] else { throw DesktopError.invalid }
            if !choices.contains(choice.config) { choices.append(choice.config) }
        }
        let providers = providerIDs.filter { name in choices.contains { $0["provider"].text == name } }
        let tools = providers.map { name -> J in
            ["provider": .string(name), "ready": false, "executable_path": .null, "executable_version": .null]
        }
        let unavailable = RunRole.tripOrder.map { role -> J in
            ["role": .string(role), "executable_version": .null, "profile_version": .null,
             "issue": "Preview cannot inspect installed tools.", "requires_worktree": false,
             "task_access": false, "manager_terminal_supported": false]
        }
        let checks = choices.enumerated().map { index, choice -> J in
            var check = choice
            check["ordinal"] = .int(Int64(index))
            check["plan"] = "unavailable"
            check["trip_roles"] = .array(unavailable)
            return check
        }
        var preview: J = ["model_calls_required": 0, "installations": .array(tools), "checks": .array(checks)]
        preview["preview_hash"] = try digest(preview)
        let inspection = RuntimeInspection(preview: preview)
        guard matchesLocalPreview(preview, choices, trip: true),
              choices.allSatisfy({ inspection.installation($0)["ready"] == false }) else { throw DesktopError.invalid }
        return (choices, preview)
    }

    static func project(_ row: J, roles: J) throws -> J {
        guard row["id"].planUUID, row.has("display_name", "repository_path"),
              row["repository_path"].text.hasPrefix("/Preview-Only/"), (row["version"].number ?? 0) > 0
        else { throw DesktopError.invalid }
        return ["id": row["id"], "version": row["version"], "display_name": row["display_name"],
                "repository_path": row["repository_path"], "repository_identity": .string(desktopDigest(row.id)),
                "base_revision": .string(desktopDigest(row.id + "-base")), "queue_paused": false,
                "settings": ["roles": roles], "trip": ["active_config_revision_id": .string("config-" + row.id)]]
    }

    static func task(_ row: J, project: J, lifecycle: J, order: Int64) throws -> J {
        guard row["id"].boundedIdentifier, row.has("title", "description"), (row["version"].number ?? 0) > 0,
              case .array(let criteria) = row["acceptance_criteria"], criteria.allSatisfy(\.present),
              lifecycle == "cancelled" || !criteria.isEmpty else { throw DesktopError.invalid }
        let team = row["roles"].isNull ? project["settings"]["roles"] : row["roles"]
        guard RunRole.tripOrder.allSatisfy({ TicketRole(team[$0]).complete }) else { throw DesktopError.invalid }
        let settings = RunRole.tripOrder.map { role -> J in
            ["id": .string(row.id + "-" + role), "role": .string(role), "revision": 1,
             "config": team[role], "effective_generation_id": .null, "activation": .null]
        }
        let drafted = lifecycle == "backlog"
        var access = J.null
        if drafted {
            let agents = RunRole.tripOrder.map { role -> J in
                let choice = TicketRole(team[role])
                let parts = [role.replacingOccurrences(of: "_", with: " "), choice.provider, choice.model, choice.effort]
                return .string(parts.joined(separator: " · "))
            }
            let supported = RunRole.tripOrder.allSatisfy { team[$0]["provider"] != "agy" }
            access = supported
                ? ["state": "available", "scope_hash": .string(desktopDigest(row.id + "-access")),
                   "folder": .string("/Preview-Only/Workspaces/" + row.id), "agents": .array(agents), "checks": []]
                : ["state": "unavailable", "reason": "Antigravity can ask for folder trust in the new workspace. Choose another agent or use the usual prompts."]
        }
        let content = row["title"].text + "\n" + row["description"].text
        return ["id": row["id"], "project_id": project["id"], "version": row["version"], "title": row["title"],
                "description": row["description"], "acceptance_criteria": row["acceptance_criteria"],
                "priority": 0, "manual_order": .int(order), "lifecycle": lifecycle, "attention": "none",
                "archived": false, "can_archive": .bool(drafted || lifecycle == "cancelled"), "permission_waiting": false,
                "task_access": access, "legacy": .null, "role_settings": .array(settings), "role_overrides": .null,
                "active_attempt": .null, "progress": .null, "dependencies": [], "snapshots": [], "reviews": [],
                "review_budgets": [], "workspace_mode": "isolated_worktree",
                "workflow": ["family": "trip", "workspace_mode": "isolated_worktree",
                             "admission_state": drafted ? "draft" : "admitted",
                             "selection_revision": 1, "check_ids": [], "run": .null],
                "knowledge": ["selection": .null, "preparation": .null, "admission_hold": .null, "manifests": [],
                              "preview_user_text": .string(desktopDigest(content))]]
    }

    static func idea(_ row: J, project: J) throws -> J {
        let idea: J = ["id": row["id"], "version": 1, "project_id": project["id"], "title": row["title"],
                       "description": row["description"], "acceptance_criteria": row["acceptance_criteria"],
                       "priority": 0, "selection": .null]
        guard idea.validIdea(input: false) else { throw DesktopError.invalid }
        return idea
    }

    static func attempt(_ row: J, project: J, phase: J, approved: J) throws -> J {
        guard row["attempt_id"].boundedIdentifier, row["plan"].present else { throw DesktopError.invalid }
        let id = row["attempt_id"]
        return ["id": id, "phase": phase, "status": "running", "parent_attempt_id": .null,
                "base_revision": project["base_revision"], "config_revision_id": project["trip"]["active_config_revision_id"],
                "content_revision": try digest(row), "plan": row["plan"],
                "plan_hash": .string(desktopDigest(row["plan"].text)), "plan_approved_at": approved,
                "structured_plan_id": .string("plan-" + id.text), "selected_checks_revision": row["check"].present ? 1 : 0,
                "candidate_hash": .null, "candidate_publication": .null, "accepted_snapshot_id": .null,
                "manager_conformance_revision": .null, "human_acceptance_at": .null, "legacy_migration_required": 0]
    }

    static func workspacePlan(_ task: J, project: J, head: J) -> J {
        let branch = "agentpane/task-" + String(desktopDigest(task.id).prefix(20))
        return ["task_id": task["id"], "version": task["version"], "branch": "main",
                "reviewed_base": project["base_revision"], "reserved_base": task["active_attempt"]["base_revision"],
                "task_branch": head.isNull ? .null : .string(branch), "task_head": head,
                "files": [], "commands": [], "can_review": false, "needs_review": false, "reason": "",
                "edits": [], "commit_required": false, "edits_status": ""]
    }

    static func capacity(harbor: J, quay: J, parked: J) -> J {
        let providers = providerIDs.map { name -> J in
            ["provider": .string(name), "limit": 4, "manager_limit": 1, "active": 0, "managers": 0]
        }
        let projects = [harbor, quay].map { project -> J in
            ["project_id": project["id"], "limit": 2, "active": 1]
        }
        return ["maximum": 4, "global_limit": 4, "version": 1, "active": 2, "projects": .array(projects),
                "providers": .array(providers), "parked": [["task_id": parked["id"], "attempt_id": parked["active_attempt"]["id"]]]]
    }
}

private extension PreviewSnapshot {
    static func request(_ task: inout J, date: J, title: J, reason: J) -> J {
        let attempt = task["active_attempt"]
        let plan = attempt["phase"] == "awaiting_plan_approval"
        let action: J = plan ? ["kind": "review_plan", "label": "Review plan"] : ["kind": "review_result", "label": "Review result"]
        let target: J = ["kind": "attempt", "project_id": task["project_id"], "task_id": task["id"],
                         "attempt_id": attempt["id"], "phase": attempt["phase"], "plan_hash": attempt["plan_hash"],
                         "candidate_hash": attempt["candidate_hash"]]
        task["progress"] = ["reason_code": plan ? "workflow.awaiting_human_plan_approval" : "workflow.awaiting_human_review",
                            "responsible": "you", "responsible_role": .null, "waiting_reason": reason, "waiting_since": date,
                            "next_operation": action["label"], "next_target": target, "last_meaningful_at": date,
                            "last_meaningful_event": plan ? "review_finished" : "attempt.phase.changed",
                            "last_agent_activity_at": .null, "activity": "no_live_agent"]
        return ["id": .string("attempt:" + attempt.id + ":" + attempt["phase"].text),
                "category": plan ? "decision" : "awaiting_acceptance", "title": title, "task_title": task["title"],
                "role": .null, "reason": reason, "action": action, "target": target, "held_tasks": []]
    }

    static func action(_ item: J) -> J {
        ["task_id": item["target"]["task_id"], "item_id": item["id"], "item_ids": [item["id"]], "action": item["action"]]
    }

    static func decision(_ task: J) -> J {
        let attempt = task["active_attempt"], progress = task["progress"]
        let subject: J = ["project_id": task["project_id"], "task_id": task["id"], "attempt_id": attempt["id"]]
        let code = progress["reason_code"], human = progress["responsible"] == "you"
        let plan = attempt["phase"] == "awaiting_plan_approval"
        var observed: J = ["task_version": task["version"], "attempt_phase": attempt["phase"],
                           "configuration_revision": 1, "plan_hash": attempt["plan_hash"]]
        var binding = subject
        binding["expected_task_version"] = task["version"]
        binding["plan_hash"] = attempt["plan_hash"]
        // The attempt target carries explicit nulls. Optional revision and binding fields are omitted.
        if attempt["candidate_hash"].present {
            for key in ["candidate_hash", "selected_checks_revision"] {
                observed[key] = attempt[key]
                binding[key] = attempt[key]
            }
        }
        let owner: J = human ? "human" : "service"
        var fact: J = ["code": code, "state": human ? "pending" : "satisfied", "owner": owner,
                       "evidence": ["phase": attempt["phase"]]]
        if human {
            fact["message"] = progress["waiting_reason"]
            let key = plan ? "plan_hash" : "candidate_hash"
            fact["evidence"] = [key: attempt[key]]
        }
        let controls: J = plan ? ["approve_plan", "request_plan_changes"] : human ? ["human_review"] : []
        var decision: J = ["decision_schema": 1, "reason_code": code, "disposition": human ? "waiting" : "ready",
                           "subject": subject, "observed_revision": observed, "prerequisites": [fact],
                           "ownership": ["owner": owner, "state": attempt["status"], "binding": binding],
                           "control_policy": ["allowed_controls": controls]]
        if human { decision["primary_blocker"] = fact }
        if plan {
            decision["next_action"] = ["operation": "approve_plan", "enabled": true, "owner": owner, "binding": binding]
        }
        return decision
    }

    // Neither project has TRIP setup, so a draft can be edited and reviewed but not queued.
    static func readiness(_ task: J) -> J {
        let code: J = "task.project_ready"
        let blocker: J = ["code": code, "state": "missing", "owner": "human", "evidence": [:],
                          "message": "Finish TRIP in Project setup before queueing this task."]
        let subject: J = ["project_id": task["project_id"], "task_id": task["id"]]
        var binding = subject
        binding["expected_task_version"] = task["version"]
        return ["decision_schema": 1, "reason_code": "task.backlog_readiness", "disposition": "waiting", "subject": subject,
                "observed_revision": ["task_version": task["version"]], "primary_blocker": blocker, "prerequisites": [blocker],
                "ownership": ["owner": "human", "state": "recorded_task_status", "binding": binding],
                "next_action": ["operation": "inspect_project", "enabled": true, "owner": "human", "binding": binding],
                "control_policy": ["allowed_controls": ["inspect_project"], "disabled_reason_code": code]]
    }

    static func dependency(_ task: J, project: J, parent: J, message: J) -> J {
        let code: J = "scheduler.dependency_incomplete"
        let blocker: J = ["code": code, "state": "pending", "owner": "external", "message": message,
                          "evidence": ["project_id": project["id"], "task_id": parent["id"], "lifecycle": parent["lifecycle"]]]
        let binding: J = ["project_id": project["id"], "task_id": parent["id"], "expected_task_version": parent["version"]]
        return ["decision_schema": 1, "reason_code": code, "disposition": "waiting",
                "subject": ["project_id": project["id"], "task_id": task["id"]],
                "observed_revision": ["task_version": task["version"], "project_version": project["version"]],
                "primary_blocker": blocker, "prerequisites": [blocker],
                "ownership": ["owner": "external", "state": task["lifecycle"], "binding": binding],
                "control_policy": ["allowed_controls": [], "disabled_reason_code": code]]
    }
}

private extension PreviewSnapshot {
    static func round(_ row: J, attempt: J, project: J, parent: J, date: J) throws -> (J, J) {
        guard row.has("id", "subject", "finding") else { throw DesktopError.invalid }
        let commit = J.string(desktopDigest("commit-" + row.id))
        let manifest: J = ["original_base": project["base_revision"], "candidate_head": commit,
                           "repository_identity": project["repository_identity"],
                           "task_changed_paths": ["ServiceDay.kt", "ServiceDayTest.kt"]]
        let hash = try digest(manifest)
        let round: J = ["attempt_id": attempt, "snapshot_id": row["id"], "subject": row["subject"], "parent": parent,
                        "candidate_hash": hash, "commit": commit, "tree": .string(desktopDigest("tree-" + row.id))]
        let snapshot: J = ["id": row["id"], "attempt_id": attempt, "kind": "candidate", "complete": 1, "manifest": manifest,
                           "manifest_hash": hash, "created_at": date, "original_base": project["base_revision"], "candidate_head": commit]
        return (round, snapshot)
    }

    static func comparisons(_ task: J, first: J, second: J) -> [J] {
        func key(_ round: J) -> J {
            ["task_id": task["id"], "attempt_id": round["attempt_id"], "snapshot_id": round["snapshot_id"],
             "candidate_hash": round["candidate_hash"]]
        }
        func sinceFirst(_ key: J) -> J {
            var delta = key
            delta["review_snapshot_id"] = first["snapshot_id"]
            return delta
        }
        let local = key(second)
        var review = local
        review["snapshot_id"] = task["active_attempt"]["accepted_snapshot_id"]
        return [key(first), local, sinceFirst(local), review, sinceFirst(review)]
    }

    static func check(_ row: J, project: J) -> J {
        let executable = "/Preview-Only/bin/check-sailings"
        return ["id": .string("check-" + row.id), "project_id": project["id"], "check_key": row["check"],
                "config_revision_id": project["trip"]["active_config_revision_id"], "enabled": true,
                "category": "focused", "command_kind": "structured_argv", "executable": .string(executable),
                "arguments": ["--task", row["id"]], "shell_command": .null, "cwd": "checks", "timeout_seconds": 120,
                "original_text": .string(executable + " --task " + row.id),
                "acceptance_rows": row["acceptance_criteria"]]
    }

    static func run(_ check: J, attempt: J, round: J, date: J, passed: Bool) -> J {
        ["id": .string("check-" + round["snapshot_id"].text), "attempt_id": attempt["id"], "check_id": check["id"],
         "suite_name": check["check_key"],
         "candidate_hash": round["candidate_hash"], "selected_check_revision": attempt["selected_checks_revision"],
         "inputs_hash": .string(desktopDigest(check.id + round["candidate_hash"].text)), "status": "finished",
         "created_at": date, "finished_at": date, "settled": true, "passed": .bool(passed),
         "exit_code": passed ? 0 : 1, "freshness_state": passed ? "current" : "failed",
         "acceptance_coverage": check["acceptance_rows"]]
    }

    static func selection(_ task: J, check: J, latest: J) throws -> J {
        let attempt = task["active_attempt"], candidate = attempt["candidate_hash"]
        let command: J = ["kind": check["command_kind"], "executable": check["executable"],
                          "arguments": check["arguments"], "shell": check["shell_command"], "cwd": check["cwd"]]
        let scope: J = ["attempt_id": attempt["id"], "candidate_hash": candidate, "check_id": check["id"],
                        "selected_revision": attempt["selected_checks_revision"], "cwd": check["cwd"]]
        // Neither task is in the checks phase, so the host would offer no permission or run controls.
        let authorization: J = [
            "source": "service_check", "state": "pending", "action_state": "inactive", "authorized": false,
            "once_available": false, "reusable": false, "family": false, "family_preview": .null,
            "family_unavailable_reason": .null, "matching_rule": .null, "checks_waived": false,
            "coverage_explanation": "This selection is inactive or its candidate is unavailable. Family compatibility grants no authorization.",
            "inactive_reason": "Decisions are available only for a required, enabled current selection with a candidate during the active checks phase."
        ]
        return ["task_id": task["id"], "attempt_id": attempt["id"], "check_id": check["id"], "required": true,
                "selected_revision": attempt["selected_checks_revision"], "candidate_hash": candidate,
                "command": command, "exact_command_hash": try digest(command),
                "scope_hash": try candidate.isNull ? .null : digest(scope),
                "authorization": authorization, "latest_run": latest]
    }

    static func bindReviews(_ task: inout J, sessions: [J], check: J, runs: [J], candidate: J) {
        let attempt = task["active_attempt"], reviews = task["reviews"].items
        let settings = task["role_settings"].items.map { setting -> J in
            var bound = setting
            if let session = sessions.last(where: { $0["attempt_id"] == attempt["id"] && $0["role"] == setting["role"] }) {
                bound["effective_generation_id"] = session["role_generation_id"]
            }
            return bound
        }
        task["role_settings"] = .array(settings)
        let kind: J = candidate.isNull ? "plan" : "code"
        let spent = Int64(reviews.filter { $0["kind"] == kind }.count)
        task["review_budgets"] = [["id": .string("budget-" + task.id), "attempt_id": attempt["id"], "kind": kind,
                                   "initial_allowance": 5, "extension_allowance": 0, "spent": .int(spent),
                                   "remaining": .int(5 - spent), "version": 1]]
        let checks = runs.map { run -> J in
            ["id": run["id"], "check_id": run["check_id"], "candidate_hash": run["candidate_hash"],
             "status": run["status"], "exit_code": run["exit_code"], "finished_at": run["finished_at"],
             "inputs_hash": run["inputs_hash"], "revision": run["selected_check_revision"], "freshness": run["freshness_state"]]
        }
        let binding: J = ["snapshot_id": candidate["id"], "manifest_hash": candidate["manifest_hash"]]
        task["active_attempt"]["progression"] = [
            "task_id": task["id"], "attempt_id": attempt["id"], "expected_version": task["version"],
            "revision": .string(desktopDigest(attempt.id + "-" + attempt["content_revision"].text)),
            "live": true, "current_policy": true, "phase": attempt["phase"], "status": attempt["status"],
            "attention": task["attention"], "workspace_mode": task["workspace_mode"], "base_revision": attempt["base_revision"],
            "plan": ["id": attempt["structured_plan_id"], "hash": attempt["plan_hash"], "approved_at": attempt["plan_approved_at"]],
            "plan_hash": attempt["plan_hash"], "candidate_hash": attempt["candidate_hash"],
            "candidate": candidate.isNull ? .null : binding, "accepted_snapshot_id": attempt["accepted_snapshot_id"],
            "checks_revision": attempt["selected_checks_revision"], "conformance_revision": attempt["manager_conformance_revision"],
            "selected_checks": [[check["id"], attempt["selected_checks_revision"], 1]], "checks": .array(checks),
            "latest_review": reviews.last ?? .null, "review_history": .array(reviews), "decisions": [], "actions": [],
            "budgets": [["kind": kind, "initial": 5, "extension": 0, "spent": .int(spent), "remaining": .int(5 - spent)]],
            "spent": .int(Int64(reviews.count)), "reserved": 0, "delivery_cap": .null, "delivery_remaining": .null,
            "repair_allowance": 1, "repair_remaining": 1
        ]
    }

    static func finding(_ task: J, review: J, sequence: Int64, source: J) -> J {
        let plan = review["kind"] == "plan"
        let role = plan ? "plan_reviewer" : "code_reviewer"
        return ["id": .string("finding-" + review.id), "sequence": .int(sequence), "kind": "assessment",
                "created_at": review["updated_at"], "source_id": source, "text": review["feedback"],
                "task_id": task["id"], "task_title": task["title"], "attempt_id": review["attempt_id"],
                "role": .string(role), "provider": task.setting(role)["config"]["provider"],
                "files": plan ? [] : ["ServiceDay.kt"], "archived": task["archived"], "workspace": task["workspace_mode"],
                "base_revision": task["active_attempt"]["base_revision"], "candidate_hash": plan ? .null : review["candidate_hash"],
                "status": review["verdict"], "knowledge_hash": .null, "supersedes": .null, "superseded_by": .null]
    }

    static func reports(_ task: J, story: J, prior: J, date: J) throws -> ([J], J) {
        let attempt = task["active_attempt"]
        let documents = [story["second"]["document_id"], story["first"]["document_id"]]
        guard documents.allSatisfy(\.planUUID), Set(documents.map(\.text)).count == 2 else { throw DesktopError.invalid }
        let old: J = ["kind": "report", "id": "boundary-finding", "role": "code_reviewer", "outcome": prior["verdict"],
                      "summary": prior["feedback"], "review_kind": prior["kind"], "created_at": prior["updated_at"],
                      "plan": .null, "superseded_by_native_turn": .null]
        let new: J = ["kind": "report", "id": "boundary-handoff", "role": "manager", "outcome": "handoff_ready",
                      "summary": story["handoff"], "review_kind": .null, "created_at": date,
                      "plan": .null, "superseded_by_native_turn": .null]
        func metadata(_ report: J, document: J, revision: J, older: Bool) -> J {
            ["id": document, "attempt_id": attempt["id"], "result_id": report["id"],
             "role": report["role"], "provider": task.setting(report["role"].text)["config"]["provider"],
             "created_at": report["created_at"],
             "name": "Service day review", "path": "reviews/service-day.md", "format": "markdown",
             "revision": revision, "sha256": .string(desktopDigest(report["summary"].text)), "superseded": .bool(older), "saved": true]
        }
        let list: J = ["kind": "list", "project_id": task["project_id"], "task_id": task["id"], "next_cursor": .null,
                       "documents": [metadata(new, document: documents[0], revision: attempt["candidate_hash"], older: false),
                                     metadata(old, document: documents[1], revision: prior["candidate_hash"], older: true)]]
        return ([old, new], list)
    }
}

private extension PreviewSnapshot {
    static func chats(_ source: J, harbor: J, quay: J) throws -> (projection: J, initial: ChatTarget, output: [ChatTarget: Data]) {
        let primary = J.originalChatProfile
        let medium: J = ["model": primary["model"], "effort": "medium"]
        let earlier: J = ["model": "claude-opus-5-5", "effort": "high"]
        var output: [ChatTarget: Data] = [:]
        func thread(_ row: J, project: J, profile: J, open: Bool) throws -> J {
            let bytes = Data(row["output"].text.utf8)
            guard row["title"].validChatTitle, !bytes.isEmpty, bytes.count <= 65_536 else { throw DesktopError.invalid }
            let thread: J = [
                "id": row["id"], "epoch": row["epoch"], "title": row["title"], "profile": profile,
                "project_id": project["id"], "folder": project["repository_path"], "folder_unverified": false,
                "state": open ? "open" : "closed", "version": open ? 1 : 2, "reason": "",
                "keyboard_available": .bool(open), "keyboard_reason": open ? "" : "This recording is closed.",
                "limited": false, "paused": false, "attachment_revision": 0,
                "used_bytes": .int(Int64(bytes.count)), "dropped_bytes": 0, "gaps": 0
            ]
            guard thread.planThread.validPlanThread else { throw DesktopError.invalid }
            output[ChatTarget(thread)] = bytes
            return thread
        }
        let sailing = try thread(source["sailing"], project: harbor, profile: primary, open: true)
        let signs = try thread(source["signs"], project: quay, profile: medium, open: true)
        let recording = try thread(source["recording"], project: harbor, profile: earlier, open: false)
        let used = output.values.reduce(Int64(0)) { $0 + Int64($1.count) }
        func terminal(_ name: String, title: J, folder: J, project: J = .null, mode: J, place: J, open: Bool, text: String) -> J {
            let claude = mode == "claude"
            let reason: J = open ? (claude ? "Close this terminal before continuing its conversation." :
                "A workspace terminal cannot be continued. Open a new one.") : ""
            let native: J = ["verified": true, "mode": mode, "location": ["kind": place, "linked": false],
                             "continued_from": .null, "can_continue": .bool(!open), "continue_reason": reason]
            let row: J = [
                "id": .string("preview-" + name), "epoch": .string("preview-epoch-" + name), "title": title,
                "profile": claude ? medium : .null, "project_id": project, "folder": folder, "folder_unverified": false,
                "state": open ? "open" : "closed", "version": open ? 2 : 4, "reason": "", "keyboard_available": .bool(open),
                "keyboard_reason": open ? "Take the keyboard to type in this terminal." : "Typing is unavailable in this terminal.",
                "limited": false, "paused": true, "attachment_revision": 0, "used_bytes": 0, "dropped_bytes": 0, "gaps": 0,
                "native": native
            ]
            output[ChatTarget(row)] = Data(text.utf8)
            return row
        }
        // Chat selects its first other open row, so these stay after the recorded samples.
        let terminals = [
            terminal("claude-session", title: "Draft the winter notice", folder: "/Preview-Only/Notices", mode: "claude",
                     place: "folder", open: true, text: "Sample Claude session. Nothing here contacts Claude.\r\n\r\n❯ "),
            terminal("workspace-shell", title: "Check the tide tables", folder: "/Preview-Only/Scratch/tides", mode: "shell",
                     place: "scratch", open: true, text: "Sample terminal. No command runs on this Mac.\r\ntides % "),
            terminal("closed-claude", title: "Plan the ferry labels", folder: harbor["repository_path"], project: harbor["id"],
                     mode: "claude", place: "checkout", open: false, text: "")
        ]
        let chat: J = ["available": true, "reason": "", "full": false, "provider": "claude",
                       "model": primary["model"], "effort": primary["effort"], "profiles": [primary, medium, earlier],
                       "version": 4, "open_limit": 6, "per_chat_bytes": .int(8 * J.chatMiB),
                       "total_bytes": .int(32 * J.chatMiB), "used_bytes": .int(used),
                       "rows": .array([sailing, signs, recording] + terminals)]
        guard chat.validChatProjection, Set(chat["rows"].items.map { $0["epoch"].text }).count == 6
        else { throw DesktopError.invalid }
        return (chat, ChatTarget(sailing), output)
    }

    static func planChange(_ row: J) throws -> J {
        func content(_ text: J) -> J {
            ["mode": "100644", "bytes": .int(Int64(text.text.utf8.count)), "sha256": .string(desktopDigest(text.text))]
        }
        guard row.has("path", "before", "after", "diff") else { throw DesktopError.invalid }
        return ["path": row["path"], "source": "working", "status": "modified", "before": content(row["before"]),
                "after": content(row["after"]), "diff": row["diff"]]
    }

    static func chatReview(_ project: J, managed workspace: J) -> J {
        func checkout(_ path: String, branch: J, head: J, current: Bool) -> J {
            ["id": .string(desktopDigest(path)), "path": .string(path), "current": .bool(current), "branch": branch,
             "head": chatCommit(head), "managed": .bool(!current)]
        }
        let folder = "/Preview-Only/Workspaces/" + workspace["task_id"].text
        let checkouts = [checkout(project["repository_path"].text, branch: "main", head: project["base_revision"], current: true),
                         checkout(folder, branch: workspace["task_branch"], head: workspace["task_head"], current: false)]
        return ["version": 1, "project_id": project["id"], "project_version": project["version"], "checkout_id": .null,
                "checkouts": .array(checkouts), "branches": .array(checkouts.map { ["name": $0["branch"], "head": $0["head"]] }),
                "default_branch": "main", "checkout_issue": .null, "branch_issue": .null, "chat_hold": true, "task_hold": true]
    }

    static func savedPlan(_ saved: J, chat: J, project: J, reports: J, state: J, date: J) throws -> J {
        let thread = chat.planThread, inputs = saved["inputs"]
        var plan = saved["plan"]
        guard let selected = plan.selectedPlanItems.first, let document = reports["documents"].items.first
        else { throw DesktopError.invalid }
        let report = planReport(document, task: reports["task_id"])
        let source: J = ["branch": "main", "commit": chatCommit(project["base_revision"]),
                         "chat_version": chat["version"], "output_end": chat["used_bytes"]]
        plan["handoff"] = ["format": "chat_inputs_v1", "source": source, "briefs": [[
            "item_id": selected["id"], "constraints": inputs["constraints"], "decisions": inputs["decisions"],
            "open_questions": inputs["open_questions"], "changes": [try planChange(inputs["change"])], "reports": [report]
        ]]]
        let context: J = ["recording": "no_newer_output", "output_end": chat["used_bytes"], "reports": [[
            "item_id": selected["id"], "pin": report["pin"], "state": "current", "plan_bytes": try planBytes(report), "report": report
        ]]]
        let head: J = ["version": 1, "digest": try digest([thread, 1, plan])]
        // The service hashes the repository identity as a JSON string, including its quotes.
        let repository = desktopDigest("\"" + project["repository_identity"].text + "\"")
        let current: J = ["project_version": project["version"], "repository_digest": .string(repository),
                          "recording_available": true, "eligible": true]
        let items = plan["items"].items.map { item -> J in
            ["item_id": item["id"], "state": "unlinked", "link": .null, "blocked": false, "prerequisite": .null]
        }
        let review: J = ["head": head, "plan": plan, "actor_key": "human_control", "save_id": saved["save_id"],
                         "saved_at": date, "approval_id": .null, "approved_at": .null,
                         "creation_id": .null, "created_at": .null]
        let status: J = ["thread": thread, "project": current, "head": head, "review": review,
                         "items": .array(items), "receipt": .null, "context": context]
        guard thread["project_id"] == project["id"], plan.matches(current, "project_version", "repository_digest"),
              status.matchesPlanRead(["thread": thread, "lookup": ["kind": "review"]]),
              status.planLinksMatch(state), status.selectionIssue(plan) == nil else { throw DesktopError.invalid }
        return status
    }

    static func workspace(_ state: J, identity: DesktopIdentity) throws -> WorkspaceSnapshot {
        let projects = state["projects"].items.map { project -> J in
            ["id": project["id"], "name": project["display_name"], "path": project["repository_path"], "paused": project["queue_paused"]]
        }
        let tasks = state["tasks"].items.map { task -> J in
            let progress = task["progress"]
            let decision = state["decisions"].items.first { $0["subject"]["task_id"] == task["id"] }
            let waiting = progress.fields["waiting_reason"] ?? decision?["primary_blocker"]["message"] ?? .null
            return ["id": task["id"], "project_id": task["project_id"], "title": task["title"], "description": task["description"],
                    "truncated": false, "lifecycle": task["lifecycle"], "phase": task["active_attempt"]["phase"],
                    "waiting": waiting, "next": progress["next_operation"]]
        }
        // The workspace summary obscures attention IDs. The menu and Queue retain the original IDs.
        let items = state["attention"].items.map { item -> J in
            ["id": .string(desktopDigest(item.id)), "title": item["title"], "reason": item["reason"],
             "task_id": item["target"]["task_id"], "action": item["action"]["label"]]
        }
        let summary: J = ["instance_key": .string(identity.instanceKey), "incarnation": state["incarnation"],
                          "revision": state["revision"], "projects": .array(projects), "tasks": .array(tasks),
                          "attention": .array(items), "sessions": [], "stop_task_ids": [], "notification_waits": []]
        return try WorkspaceSnapshot.decode(JSONEncoder().encode(summary), instanceKey: identity.instanceKey,
                                            incarnation: identity.incarnation)
    }

    static func attention(_ requests: [J], identity: DesktopIdentity, revision: String) throws -> BackgroundControl.Attention {
        let entries = try requests.map { item -> BackgroundControl.Attention.Entry in
            let target = item["target"]
            let hash = item["action"]["kind"] == "review_plan" ? target["plan_hash"] : target["candidate_hash"]
            let source: J = ["attempt", target["attempt_id"], target["phase"], hash]
            let episode: J = ["desktop_episode_v1", .string(identity.instanceKey), source]
            return .init(attention_id: item.id, category: item["category"].text,
                         episode_key: "v1:" + (try digest(episode)).text, target: target)
        }
        return .init(instance_key: identity.instanceKey, incarnation: identity.incarnation, revision: revision,
                     count: entries.count, state: "complete", entries: entries)
    }
}
