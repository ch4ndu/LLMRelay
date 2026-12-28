import Foundation

let setupMacNotice = "Stay near this Mac during setup. Only the Mac can approve setup requests, including role context, reports and commands. A paired phone can show progress."

@MainActor
func nextTeamPreparation(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
    let step = teamPreparationStep(scope)
    guard case .send(var command) = step else { return step }
    let request = command.body
    let localTeam = request["action"] == "check_setup_locally"
    let checkingTeam = localTeam || request["action"].oneOf("begin_setup", "change_setup_manager", "revise_setup_draft", "authorize_setup_probes")
    let resuming = request["kind"] == "role_resume"
    guard checkingTeam || resuming || request["kind"] == "trip_setup_dispatch" else { return step }

    if resuming {
        // The service revalidates the exact session's saved executable and
        // policy. PATH may now point to an entirely different installation.
        let session = scope.state.row("active_sessions", request["session_id"].text)
        let profile = session["launch"], version = profile["executable_version"].text
        guard !version.isEmpty, let grant = command.grant, session["transcript_epoch"] == request["expected_epoch"],
              let agent = scope.roles[session["role"].text], TicketRole(profile) == agent else {
            return .blocked("The checked session changed. Review the team before continuing.")
        }
        if let previous = scope.grants[grant.key] {
            guard previous.setupVersions[agent.provider] == version, previous.detail == grant.detail,
                  previous.title == grant.title, previous.presentation == grant.presentation else {
                return .blocked("This session no longer matches the approved team. Review your choices and check again.")
            }
            command.grant = previous
        } else {
            command.grant = PreparationGrant(command.id, "Collect the \(session["role"].text.roleTitle) report",
                "\(agent.summary) · \(version)\n\nResume this check once with the original installation to collect the report. This can make paid requests. " + setupMacNotice,
                presentation: .init(heading: "Resume the \(session["role"].text.roleTitle) check?", button: "Collect report",
                                    usage: "Uses your AI accounts’ allowance"))
        }
        return .send(command)
    }
    let roles = checkingTeam ? setupRoles : [request["role"].text]
    let profiles = roles.compactMap { scope.roles[$0]?.config }
    guard let manager = scope.roles["manager"], profiles.count == roles.count else {
        return .blocked("The session changed. Refresh and check the team before continuing.")
    }
    let batch = command.grant?.key.hasPrefix("team-checks-") == true
    let inspected = batch ? setupRoles.compactMap { scope.roles[$0]?.config } : profiles + [manager.config]
    let preview = try await RuntimeInspection.inspect(inspected, model: model)
    try Task.checkCancellation()
    let local = RuntimeInspection(preview: preview, fullAccess: scope.fullAccess)
    if let issue = managerTerminalIssue(local.installation(manager.config)) { return .blocked(issue) }
    if !profiles.contains(manager.config), let issue = local.issue(manager.config) {
        return .blocked("Manager · " + issue)
    }
    for (role, profile) in zip(roles, profiles) {
        if let issue = local.issue(profile) {
            return .blocked(role.roleTitle + " · " + issue)
        }
        if localTeam && !local.installation(profile).mapsFirstUse("trip:" + role) {
            return .blocked("\(role.roleTitle) · No first-use mapping for \(providerName(profile["provider"].text)) on this Mac. Check AI tools or choose a different tool. For a supported version you can review paid tests in Project setup.")
        }
        if scope.main, let check = preview["checks"].items.first(where: { TicketRole($0).config == profile }),
           let issue = try mainCheckoutIssue(local.installation(profile), check: check, single: false) {
            return .blocked(role.roleTitle + " · " + issue)
        }
    }
    if let agy = profiles.first(where: { $0["provider"] == "agy" }) {
        let status = try await model.read("/api/providers/agy/installation")
        try Task.checkCancellation()
        if let issue = agyProbeIssue(local.installation(agy), status: status) { return .blocked(issue) }
    }
    if var grant = command.grant, localTeam || batch || request["kind"] == "trip_setup_dispatch" {
        guard preview["preview_hash"].present else { return .blocked("Return to Tools in setup and choose Check again.") }
        grant.setupPreview = preview["preview_hash"].text
        for profile in inspected {
            let version = local.installation(profile)["executable_version"]
            guard version.present else { return .blocked("Return to Tools and choose Check again to confirm the installed versions.") }
            grant.setupVersions[profile["provider"].text] = version.text
        }
        command.grant = grant
    }
    return .send(command)
}

private extension PreparationScope {
    // The same proposal can be approved against different committed files.
    var guideRevisionSuffix: String {
        let selected = guides ?? reviewedSetup["proposal"]["guidance"].items.map(\.text)
        return selected.isEmpty ? "" : "-" + project["base_revision"].text
    }

    var reviseID: String { "team-revise" + guideRevisionSuffix }
}

func teamPreparationStep(_ scope: PreparationScope) -> PreparationStep {
    let project = scope.project, trip = project["trip"]
    let draft = scope.task["project_id"] == project["id"] && scope.task["lifecycle"] == "backlog" &&
        scope.task["workflow"]["family"] != "single_agent"
    guard !project.id.isEmpty, project["version"].number != nil, scope.projectSetup ? scope.task.isNull : draft,
          setupRoles.allSatisfy({ scope.roles[$0]?.complete == true }), let manager = scope.roles["manager"] else {
        return .blocked("Choose a complete team in Project setup.")
    }
    let current = scope.projectSetup ? trip["setup_operation_id"]
        : scope.state.activeTripSetup(for: project)["setup_operation_id"]
    let setups = scope.teamSetups(matching: current)
    let activated = scope.replies.first { $0.key.hasPrefix("team-activate-") }
    if let activated {
        let result = activated.value["result"]
        guard let selected = setups.first, setups.count == 1, selected["state"] == "activated",
              activated.key == "team-activate-" + current.text + "-" + selected["proposal_hash"].text + scope.guideRevisionSuffix,
              result["entity_id"] == project["id"], result["version"] == project["version"],
              result["detail"]["config_revision_id"] == trip["active_config_revision_id"] else {
            return .blocked("The project settings changed after saving the team. Refresh and review Project setup.")
        }
    }
    if let result = [scope.reviseID, "team-restart", "team-retire", "team-begin"].compactMap({ scope.replies[$0]?["result"] }).first {
        let detail = result["detail"]
        guard let setup = setups.first, setups.count == 1, current.present, current == result["entity_id"],
              activated != nil || result["version"] == project["version"],
              ["discovery_attempt_id", "validation_task_id", "supersedes_setup_operation_id", "proposal_hash"]
                .allSatisfy({ detail[$0].isNull || setup[$0] == detail[$0] }),
              detail["source_setup_operation_id"].isNull || setup["supersedes_setup_operation_id"] == detail["source_setup_operation_id"]
        else { return .blocked("The project changed while preparing the team. Refresh and review Project setup.") }
    }
    let staleGuides = setups.count == 1 && setups.first?.hasStaleTeamGuides(in: project) == true
    if staleGuides && (!scope.projectSetup || !scope.replies.isEmpty) {
        return .blocked("The project instructions changed. Review them in Project setup.")
    }
    if setups.count == 1, let setup = setups.first, setup["state"] == "activated",
       setup["setup_operation_id"] == current, !current.text.isEmpty, trip["readiness"] == "ready" {
        if staleGuides { return TeamPreparation(scope: scope, setup: setup).next() }
        if case .array(let checks) = scope.state["trip_checks"], !checks.contains(where: {
            $0["project_id"] == project["id"] && $0["config_revision_id"] == trip["active_config_revision_id"] &&
                ($0["enabled"] == true || $0["enabled"] == 1)
        }) {
            return .blocked("TRIP needs a command to verify your result. Add one in Project setup → Tests.")
        }
        if scope.projectSetup, activated == nil, scope.checks == nil, setup["proposal"]["workflow_storage"] == "application" {
            return .chooseChecks([])
        }
        let changedTeam = setupRoles.contains { TicketRole(project["settings"]["roles"][$0]) != scope.roles[$0] }
        let changedGuides = scope.guides.map { J.array($0.map(J.string)) != setup["proposal"]["guidance"] } ?? false
        if scope.projectSetup && (changedTeam || changedGuides) {
            guard activated == nil else { return .blocked("The selected team changed. Refresh Project setup.") }
            return TeamPreparation(scope: scope, setup: setup).next()
        }
        return .ready
    }
    guard scope.projectSetup else {
        return .blocked("Finish TRIP in Project setup before queueing this task.")
    }
    guard trip["setup_storage"] == "application", !trip["bundled_version"].text.isEmpty else {
        return .blocked("Update the Argus Prime service to use the built-in workflow.")
    }
    if setups.isEmpty && current.isNull {
        guard trip["active_config_revision_id"].isNull,
              trip["readiness"].oneOf("not_initialized", "needs_upgrade_review", "invalid") else {
            return .blocked("Argus Prime couldn’t match the saved project settings. Refresh the project and check Diagnostics.")
        }
        if !trip.inspectedForTeam {
            return .send(PreparationCommand("team-inspect", "Checking the project folder", [
                "kind": "trip", "action": "inspect_project", "project_id": project["id"]
            ]))
        }
        return .send(PreparationCommand("team-begin", "Preparing a separate folder for the team check", [
            "kind": "trip", "action": "begin_setup", "project_id": project["id"],
            "expected_project_version": project["version"], "host_manager": manager.config
        ]) { response in
            let result = response["result"], detail = result["detail"]
            return detail.has("setup_operation_id", "discovery_attempt_id", "validation_task_id") &&
                detail["setup_operation_id"] == result["entity_id"] && detail["project_id"] == project["id"] &&
                result["version"] == project["version"]
        })
    }
    guard setups.count == 1, let setup = setups.first, setup.has("setup_operation_id", "validation_task_id") else {
        return .blocked("Argus Prime couldn’t identify the pending team. Refresh the project and check Diagnostics.")
    }
    return TeamPreparation(scope: scope, setup: setup).next()
}

extension J {
    // A compatibility check can stop the bridge before the provider starts.
    // In that case no native conversation exists to resume. Offer a reviewed
    // replacement only after the host has confirmed that the old process exited.
    var needsFreshSetupCheck: Bool {
        self["status"] == "launch_failed" || self["resume_count"] == 1 ||
            !self["launch_error"].text.isEmpty ||
            (self["status"] == "exited" && self["has_native_session"] == false)
    }

    func hasSavedVerifier(_ row: J) -> Bool {
        guard self["state"] == "probing", row["role"] == "final_verifier", row["provider"] == "agy",
              row["validation_cell"] == "trip_setup_probe", row["resume_count"] == 0,
              row.has("id", "attempt_id", "role_generation_id", "transcript_epoch", "native_session_id", "setup_permit_id"),
              row["setup_operation_id"] == self["setup_operation_id"], row["task_id"] == self["validation_task_id"],
              row["attempt_id"] == self["probe_attempt_id"], row["has_newer_generation"] == 0 || row["has_newer_generation"] == false,
              row["latest_invocation_report"]["outcome"] == "capability_observed",
              row["native_turn"]["accepted_hook_event_id"].isNull, row["native_turn"]["failure"].isNull else { return false }
        let sessions = self["sessions"].items.filter { $0.id == row.id }
        let proof = receipt("final_verifier")
        return sessions.count == 1 && sessions[0].matches(row, "attempt_id", "status", "provider", "role", "generation", "resume_count")
            && proof["provider"] == "agy" && proof["reused_from_receipt_id"].isNull
            && proof["generation_id"] == row["role_generation_id"] && proof["capability_key"] == row["capability_key"]
    }
}

private struct TeamPreparation {
    let scope: PreparationScope
    let setup: J

    private var project: J { scope.project }
    private var setupID: String { setup["setup_operation_id"].text }
    private var sessions: [J] { setup["sessions"].items }
    private var draftID: String { "team-draft-" + setupID + scope.guideRevisionSuffix }
    private var authorizeID: String { "team-authorize-" + setupID + "-" + setup["proposal_hash"].text }
    private var roster: String {
        setupRoles.compactMap { role in
            scope.roles[role].map { profile in
                let phone = role == "manager" && (!scope.main || profile.provider != "codex")
                let guidance = phone ? "Phone replies depend on the live session" : "Guidance on Mac only"
                return role.roleTitle + " · " + profile.summary + " · " + guidance
            }
        }.joined(separator: "\n")
    }

    private var checkGrant: PreparationGrant {
        let key = "team-checks-" + setupID
        // A completed check changes the receipts, but cannot enlarge the approved set.
        let paid = scope.grants[key]?.paidSetupRoles ?? setupRoles.filter { setup.receipt($0).isNull }
        let saved = setupRoles.filter { !paid.contains($0) }
        var lines: [String] = []
        if !paid.isEmpty {
            lines.append("May use credits · " + paid.map(\.roleTitle).joined(separator: ", "))
            lines.append("Each role can make several requests. The final cost depends on your provider.")
            lines.append(setupMacNotice)
        }
        if !saved.isEmpty {
            lines.append("Saved results to verify · " + saved.map(\.roleTitle).joined(separator: ", "))
            for role in saved {
                let tested = setup.receipt(role)["tested_effort"].text
                if let requested = scope.roles[role]?.effort, !tested.isEmpty, tested != requested {
                    lines.append(role.roleTitle + " · Tested at " + tested.capitalized + " · Will run at " + requested.capitalized)
                }
            }
            lines.append("If a saved result is out of date, you’ll review that role before it uses credits.")
        }
        lines.append("You’ll review project tests, task access and saving the team separately." + scope.checkNotice)
        let hint = PreparationPresentation(
            heading: "Check this team?", button: "Check team",
            usage: paid.isEmpty ? "Verify saved results" : "Up to \(paid.count) paid role \(paid.count == 1 ? "check" : "checks")",
            points: [
                .init(symbol: "folder", title: "The Manager can read selected files",
                      detail: "Only project tests you choose are saved."),
                .init(symbol: "checkmark.shield", title: "Only the Implementer can edit the separate copy",
                      detail: "Your project folder stays unchanged.")
            ],
            roster: roster, explainTrip: true
        )
        var grant = PreparationGrant(key, "Check this team", lines.joined(separator: "\n\n"), presentation: hint)
        grant.paidSetupRoles = paid
        return grant
    }

    private func recovery(_ reason: String) -> PreparationStep {
        .blocked(reason + " Review the interruption in Project setup.")
    }

    private func restoreWorkspace(_ manager: TicketRole, probe: Bool) -> PreparationStep {
        let attempt = probe ? "probe_attempt_id" : "discovery_attempt_id"
        let status = setup[probe ? "probe_status" : "discovery_status"]
        let key = "team-folder-" + setup[attempt].text
        guard setup[attempt].present, status["attempt_id"] == setup[attempt],
              status["workspace_state"].oneOf("reserved", "recovery_required"),
              !sessions.contains(where: { $0["attempt_id"] == setup[attempt] }), scope.replies[key] == nil,
              !probe || (setup.canCheckTeam && setupRoles.allSatisfy({ TicketRole(setup.selection($0)["profile"]) == scope.roles[$0] }))
        else { return recovery("Argus Prime couldn’t match the folder from the interrupted check to this project.") }
        let request: J = probe
            ? ["kind": "trip", "action": "authorize_setup_probes", "setup_operation_id": setup["setup_operation_id"],
               "proposal_hash": setup["proposal_hash"]]
            : ["kind": "trip", "action": "begin_setup", "project_id": project["id"],
               "expected_project_version": project["version"], "host_manager": manager.config]
        let grant = PreparationGrant(key, "Restore the separate folder",
            "Repair the folder used for the team check. This won’t change project files or start an agent.\n\n" +
            project["repository_path"].text,
            presentation: .init(heading: "Repair the folder for this check?", button: "Restore folder", roster: roster))
        return .send(PreparationCommand(key, "Restoring the separate folder", request, grant: grant) { response in
            let result = response["result"], detail = result["detail"]
            return result["entity_id"] == setup["setup_operation_id"] && detail[attempt] == setup[attempt] &&
                detail["validation_task_id"] == setup["validation_task_id"] && detail["workspace_reused"].flag
        })
    }

    private func restart(_ manager: TicketRole, hold: Bool) -> PreparationStep {
        let control = setup["manager_control"], selection = setup.selection("manager")
        guard setup["discovery_attempt_id"].present, setup["proposal"].isNull,
              control["quiescent"].flag, control["next_action"]["action"] == "change",
              selection.matchesSetupProfile(selection["profile"]), scope.replies["team-restart"] == nil
        else { return recovery("Argus Prime couldn’t confirm that the previous Manager stopped.") }
        let grant = PreparationGrant("restart-" + setupID, "Restart the project check",
            "End the previous check and prepare a new folder for this check. The old session can’t be resumed. Starting an agent needs separate approval.\n\n" +
            project["repository_path"].text + "\n\nManager · " + manager.summary,
            presentation: .init(heading: "End the previous check and start over?", button: "Restart project check"))
        if hold {
            guard control["hold"].isNull, scope.replies["team-retire"] == nil else {
                return recovery("Argus Prime couldn’t confirm the previous check ended.")
            }
            return .send(PreparationCommand("team-retire", "Ending the interrupted check", [
                "kind": "trip", "action": "stop_setup_manager", "setup_operation_id": setup["setup_operation_id"],
                "expected_project_version": project["version"]
            ], grant: grant) { response in
                let result = response["result"]
                return result["entity_id"] == setup["setup_operation_id"] && result["version"].follows(project["version"]) &&
                    result["state"].oneOf("manager_quiescent", "manager_stop_held") && result["detail"]["control_id"].present
            })
        }
        if let retired = scope.replies["team-retire"]?["result"]["detail"]["control_id"], retired != control["hold"]["id"] {
            return recovery("The previous check changed while stopping.")
        }
        return .send(PreparationCommand("team-restart", "Preparing a new folder for the check", [
            "kind": "trip", "action": "change_setup_manager", "setup_operation_id": setup["setup_operation_id"],
            "expected_project_version": project["version"], "host_manager": manager.config
        ], grant: grant) { response in
            let result = response["result"], detail = result["detail"]
            return result["entity_id"].present && result["entity_id"] != setup["setup_operation_id"] &&
                result["version"].follows(project["version"]) && detail["project_id"] == project["id"] &&
                detail["source_setup_operation_id"] == setup["setup_operation_id"] &&
                detail["validation_task_id"] == setup["validation_task_id"] &&
                detail["prior_discovery_attempt_id"] == setup["discovery_attempt_id"] &&
                detail["discovery_attempt_id"].present && detail["discovery_attempt_id"] != setup["discovery_attempt_id"] &&
                detail["requested_manager_profile"] == manager.config && detail["fresh_launch_required"].flag &&
                detail["resume_allowed"] == false
        })
    }

    private func revise(_ proposal: J, retry: Bool = false) -> PreparationStep {
        let draft = setup["state"].oneOf("discovery", "draft")
        let commands = teamCommands(proposal["verification"]).joined(separator: "\n")
        let effect = retry ? "The saved results no longer cover all six roles. Prepare another check with the same settings." :
            "Save these assignments, instructions and project tests as a draft. Existing tasks keep their settings."
        let instructions = proposal.teamInstructions(in: project, rootChange: setup.rootGuideChange)
        let detail = [effect, "No agents or project tests will run now. You’ll review access before enabling the team.",
                      instructions, "Project test commands\n" + commands].joined(separator: "\n\n")
        var key = draft ? draftID : "revise-" + setupID + scope.guideRevisionSuffix
        if let version = project["version"].number,
           !proposal["guidance"].items.isEmpty || !setup["proposal"]["guidance"].items.isEmpty {
            key += "-\(project.id)-\(version)"
            if proposal["guidance"].items.contains("AGENTS.md") {
                key += "-" + desktopDigest(proposal["agents_file"]["approved_content"].text)
            } else if setup["proposal"]["guidance"].items.contains("AGENTS.md") {
                key += "-removed-" + project["base_revision"].text
            }
        }
        let grant = PreparationGrant(key, retry ? "Prepare another check" : "Prepare this team", detail,
            presentation: .init(heading: retry ? "Prepare another team check?" : "Save this team draft?",
                                button: retry ? "Prepare another check" : "Save draft", roster: roster, explainTrip: true))
        return .send(PreparationCommand(draft ? draftID : scope.reviseID, "Updating the team for review", [
            "kind": "trip", "action": draft ? "save_setup_draft" : "revise_setup_draft",
            "setup_operation_id": setup["setup_operation_id"], "expected_project_version": project["version"],
            "proposal": proposal
        ], grant: grant) { response in
            let result = response["result"], detail = result["detail"]
            guard detail["proposal_hash"].present, result["version"] == project["version"] else { return false }
            if draft { return result["entity_id"] == setup["setup_operation_id"] }
            return result.matchesSetupRevision(setup["setup_operation_id"], projectID: project.id, in: scope.state)
        })
    }

    func next() -> PreparationStep {
        if sessions.contains(where: { session in
            session["role"] == "final_verifier" && session["provider"] == "agy" &&
                (session["status"] == "recovery_required" ||
                    (session["status"] == "exited" && !session["process_group_quiescent"].flag)) &&
                setup.hasSavedVerifier(scope.state.row("active_sessions", session.id))
        }) {
            return recovery("Final Verifier result saved. Argus Prime couldn’t confirm that Antigravity stopped.")
        }
        guard setup["recoveries"].items.isEmpty else { return recovery("An earlier check needs attention.") }
        if let active = sessions.first(where: { !["exited", "launch_failed"].contains($0["status"].text) }) {
            guard ["launch_reserved", "running", "interrupt_requested"].contains(active["status"].text) else {
                return recovery("Argus Prime couldn’t confirm that the previous check stopped.")
            }
            let status = "Checking \(active["role"].text.roleTitle)…"
            let live = scope.state.row("active_sessions", active.id)
            guard !active.id.isEmpty, live["setup_operation_id"] == setup["setup_operation_id"],
                  live["task_id"] == setup["validation_task_id"], live["attempt_id"] == active["attempt_id"],
                  live["role"] == active["role"], live["status"] == active["status"],
                  live["status"] == "running" || (live["status"] == "interrupt_requested" && setup.hasSavedVerifier(live)) else {
                return .wait(status, role: active["role"].text)
            }
            return .session(active.id, status)
        }
        guard let manager = scope.roles["manager"] else { return .blocked("Choose a team for this project.") }
        let sameManager = setup.selection("manager").matchesSetupProfile(manager.config)
        let discovering = setup["state"] == "discovery"
        let control = setup["manager_control"]
        let probe = setup["probe_attempt_id"].present
        let staleGuides = setup.hasStaleTeamGuides(in: project)
        let workspace = setup[probe ? "probe_status" : "discovery_status"]["workspace_state"]
        if setup["state"] == "workspace_recovery_required" ||
            (setup["state"].oneOf("discovery", "probing") && workspace.oneOf("reserved", "recovery_required")) {
            guard !staleGuides else { return recovery("The project instructions changed during the interrupted check.") }
            guard sameManager, control["hold"].isNull else { return recovery("Select the team that started this check.") }
            return restoreWorkspace(manager, probe: probe)
        }
        guard setup["error"].text.isEmpty else { return recovery("An earlier check needs attention.") }
        if discovering && (!control["hold"].isNull || !sameManager) {
            guard control["next_action"]["action"] == "change" else {
                return recovery("This folder is reserved for the original team. Continue with that team or cancel unused preparation.")
            }
            return restart(manager, hold: false)
        }
        guard control["hold"].isNull else { return recovery("The previous check hasn’t stopped yet.") }
        if discovering {
            guard setup["proposal"].isNull else { return recovery("Another team proposal is already in progress.") }
            if scope.paidTests && setup.receipt("manager").isNull {
                if let prior = sessions.last(where: { $0["attempt_id"] == setup["discovery_attempt_id"] && $0["role"] == "manager" }),
                   prior.needsFreshSetupCheck {
                    return restart(manager, hold: true)
                }
                return check("manager", discovery: true)
            }
            guard setup["manager_control"]["quiescent"].flag else { return .wait("Waiting for the Manager to finish…", role: "manager") }
            if scope.checks == nil {
                let suggestions = setup.receipt("manager")["evidence"]["setup_proposal_summary"]["verification"]
                var seen = Set<String>()
                return .chooseChecks(teamCommands(suggestions).filter { seen.insert($0).inserted })
            }
        } else if !setup["state"].oneOf("draft", "probing", "preflight_complete", "activated") {
            return recovery("The previous project setup needs review.")
        }
        let saved = setup["proposal"]
        if !discovering && (saved["workflow_storage"] != "application" || !saved["canonical_migration"].isNull || !setup.canCheckTeam) {
            return .blocked("The saved team couldn’t be verified. Refresh the project and check Diagnostics.")
        }
        if setup["state"] == "draft" && !sameManager {
            return .blocked("Finish checking the saved team first. Select Current team in Project setup.")
        }
        let checks = scope.checks ?? teamCommands(saved["verification"])
        if staleGuides && scope.guides == nil { return .chooseChecks([]) }
        if scope.checks == nil && (checks.isEmpty || setup["state"].oneOf("draft", "preflight_complete")) {
            return .chooseChecks([])
        }
        if let issue = teamCheckIssue(checks) { return .blocked(issue) }
        guard let proposal = taskTeamProposal(project: project, setup: setup, roles: scope.roles,
                                              checks: checks, guides: scope.guides) else {
            return recovery("Argus Prime couldn’t confirm the team settings or read the project instructions.")
        }
        if discovering {
            if !proposal["guidance"].items.isEmpty { return revise(proposal) }
            return .send(PreparationCommand(draftID, "Preparing team settings", [
                "kind": "trip", "action": "save_setup_draft", "setup_operation_id": setup["setup_operation_id"],
                "expected_project_version": project["version"], "proposal": proposal
            ]))
        }
        if let hash = scope.replies[draftID]?["result"]["detail"]["proposal_hash"], hash != setup["proposal_hash"] {
            return .blocked("The saved settings changed during these checks. Refresh and review Project setup.")
        }
        let savedSettings = J.object(saved.fields.filter { $0.key != "canonical_migration" })
        if staleGuides || savedSettings != proposal || setup["state"] == "activated" {
            guard scope.replies[draftID] == nil, scope.replies[scope.reviseID] == nil,
                  scope.checks == nil || saved["verification"] == proposal["verification"] || teamCommands(saved["verification"]).isEmpty
            else { return .blocked("The saved checks changed. Refresh and review Project setup.") }
            return revise(proposal)
        }
        // A complete set of saved results can be revalidated without new
        // provider calls. A stale result still requires separate approval.
        if setup["state"] == "draft" && !scope.paidTests &&
            setupRoles.contains(where: { setup.receipt($0).isNull }) {
            return localCheck()
        }
        if setup["state"] == "preflight_complete", setup.fields["probe_attempt_id"] == .null,
           scope.replies[localID] == nil, scope.replies[authorizeID] == nil, scope.replies[scope.reviseID] == nil,
           !setupRoles.allSatisfy({ setup.locallyCheckedRole($0) }),
           setupRoles.contains(where: { setup.receipt($0).isNull }) {
            return revise(proposal, retry: true)
        }
        if setup["state"] == "preflight_complete", !probe,
           scope.replies[localID] != nil || setupRoles.contains(where: { setup.selection($0)["authority"] == "first_use" }) {
            let checked = scope.replies[localID]?["result"]["detail"]["roles"].items
            for role in setupRoles {
                let selected = setup.selection(role)
                guard setup.locallyCheckedRole(role), TicketRole(selected["profile"]) == scope.roles[role] else {
                    return recovery("The local check for \(role.roleTitle) changed. Review the selected tool and team.")
                }
                if let checked, checked.first(where: { $0["role"].text == role })?["first_use_id"] != selected["first_use_id"] {
                    return recovery("The saved check for \(role.roleTitle) was replaced. Review the current team.")
                }
            }
            return activate(local: true)
        }
        if !scope.paidTests && setup["state"] == "probing" {
            return .blocked("A paid team test is unfinished. Review History, then select paid tests in Project setup to continue that check.")
        }
        return probes()
    }

    private var localID: String { "team-local-" + setupID + "-" + setup["proposal_hash"].text }

    private func localCheck() -> PreparationStep {
        guard setup["proposal_hash"].present, setup.fields["probe_attempt_id"] == .null,
              setupRoles.allSatisfy({ role in
                  let selected = setup.selection(role)
                  return selected["selection_state"] == "selected" && TicketRole(selected["profile"]) == scope.roles[role]
              }) else {
            return recovery("The saved team changed. Choose the current team and review the assignments.")
        }
        let grant = PreparationGrant(localID, "Check six roles locally",
            "Check the selected tools, models, effort and permissions for a separate workspace. No agent or project test will run. Each role still needs evidence from real work, which can use provider credits.",
            presentation: .init(heading: "Check this team on your Mac?", button: "Check locally",
                                usage: "Free · No model requests", roster: roster))
        return .send(PreparationCommand(localID, "Checking six roles locally", [
            "kind": "trip", "action": "check_setup_locally", "setup_operation_id": setup["setup_operation_id"],
            "proposal_hash": setup["proposal_hash"]
        ], grant: grant))
    }

    private func probes() -> PreparationStep {
        if setup["state"] == "draft" {
            return .send(PreparationCommand(authorizeID, "Checking which results can be reused", [
                "kind": "trip", "action": "authorize_setup_probes", "setup_operation_id": setup["setup_operation_id"],
                "proposal_hash": setup["proposal_hash"]
            ], grant: checkGrant) { response in
                let detail = response["result"]["detail"], roles = detail["affected_proof_roles"].items.map(\.text)
                if response["result"]["state"] == "preflight_complete" {
                    return detail["probe_attempt_id"].isNull && roles.isEmpty && detail["reused_exact_proofs"] == 6
                }
                return !detail["probe_attempt_id"].text.isEmpty && !roles.isEmpty && Set(roles).count == roles.count &&
                    roles.allSatisfy(setupRoles.contains) && detail["role_bound_probe_count"].number == Int64(roles.count)
            })
        }
        let attempt = setup["probe_attempt_id"]
        let authorization = scope.replies[authorizeID]?["result"]["detail"]
        if let authorization, authorization["probe_attempt_id"] != attempt {
            return recovery("The team checks changed during preparation.")
        }
        let missing = setupRoles.filter { setup.receipt($0).isNull }
        let issued = setup["probe_status"]["issued_permits"].number
        if setup["state"] == "probing" && attempt.present && !missing.isEmpty {
            let failed = sessions.filter {
                $0["attempt_id"] == attempt && missing.contains($0["role"].text) &&
                    ($0["role"] == "final_verifier" || $0.needsFreshSetupCheck)
            }
            if !failed.isEmpty {
                guard failed.allSatisfy({ session in
                    let live = scope.state.row("active_sessions", session.id)
                    return live["status"] == "exited" && live["setup_operation_id"] == setup["setup_operation_id"] &&
                        live["attempt_id"] == attempt && live["task_id"] == setup["validation_task_id"] &&
                        live["generation"] == session["generation"] && live["role"] == session["role"] &&
                        (live["process_group_quiescent"] == true || live["process_group_quiescent"] == 1)
                }) else { return recovery("Argus Prime couldn’t confirm that the previous check stopped.") }
                guard scope.replies[scope.reviseID] == nil else {
                    return .blocked("A team check failed again. Review Sessions before trying again.")
                }
                return revise(setup["proposal"], retry: true)
            }
        }
        if missing.isEmpty && (issued == 0 || (setup["state"] == "preflight_complete" && attempt.isNull)) {
            return activate()
        }
        guard setup["state"] == "probing", !attempt.text.isEmpty, let issued, issued > 0 else {
            return recovery("The saved results don’t cover this team.")
        }
        // A result with matching settings can still be stale after a CLI update.
        // Only the service's authorization identifies which old proofs need replacing.
        var remaining = missing
        if let authorization {
            let requested = authorization["affected_proof_roles"].items.map(\.text)
            remaining = requested.filter { role in
                let receipt = setup.receipt(role)
                return receipt.isNull || !scope.state["active_sessions"].items.contains {
                    $0["setup_operation_id"] == setup["setup_operation_id"] && $0["attempt_id"] == attempt &&
                        $0["role"].text == role && $0["role_generation_id"] == receipt["generation_id"]
                }
            }
        }
        guard Int64(remaining.count) == issued, Set(missing).isSubset(of: remaining), let role = remaining.first else {
            return recovery("Argus Prime couldn’t match the remaining checks to this team.")
        }
        return check(role, discovery: false)
    }

    private func check(_ role: String, discovery: Bool) -> PreparationStep {
        let attempt = setup[discovery ? "discovery_attempt_id" : "probe_attempt_id"]
        let status = setup[discovery ? "discovery_status" : "probe_status"]
        let selected = setup.selection(role), profile = selected["profile"]
        guard !attempt.text.isEmpty, status["attempt_id"] == attempt, status["workspace_state"] == "ready",
              (status["issued_permits"].number ?? 0) > 0 else { return recovery("The folder for the team check isn’t ready.") }
        let session = sessions.last { $0["attempt_id"] == attempt && $0["role"].text == role } ?? .null
        if discovery && setup["manager_control"]["next_action"]["action"].text != (session.isNull ? "launch" : "change") {
            return recovery("The Manager’s session needs review.")
        }
        let compatible = selected["compatibility"]
        guard session.isNull ? compatible.allowsFreshCheck : compatible.allowsCheckResume else {
            return .blocked("Review \(role.roleTitle) in Tools before continuing. " + compatible["message"].text)
        }
        var grant = checkGrant
        if (!discovery && role == "manager") || !grant.paidSetupRoles.contains(role) {
            let name = role.roleTitle
            let access = role == "implementer" ? "This role can edit the separate copy." : "This role can only read the separate copy."
            grant = PreparationGrant("team-recheck-" + attempt.text + "-" + role, "Check \(name) again",
                "The saved result no longer covers this check. \(access) Collecting a new report can use several paid requests.\n\n" +
                TicketRole(profile).summary + scope.checkNotice + "\n" + setupMacNotice,
                presentation: .init(heading: "Check \(name) again?", button: "Check \(name)",
                                    usage: "Uses your AI accounts’ allowance", explainTrip: true))
        }
        if session.isNull {
            let operation = "team-start-" + attempt.text + "-" + role
            return .send(PreparationCommand(operation, "Checking \(role.roleTitle)", [
                "kind": "trip_setup_dispatch", "attempt_id": attempt, "role": .string(role)
            ], operation: true, grant: grant) { response in
                let result = response["result"]
                return result["task_id"] == setup["validation_task_id"] && TicketRole(result["launch"]) == scope.roles[role]
            })
        }
        return resume(role, attempt: attempt, session: session, discovery: discovery, grant: grant)
    }

    private func resume(_ role: String, attempt: J, session: J, discovery: Bool, grant: PreparationGrant) -> PreparationStep {
        guard role != "final_verifier", session["status"] == "exited", session["launch_error"].text.isEmpty,
              session["has_native_session"].flag, session["resume_count"] == 0,
              !setup["continuation_actions"].items.contains(where: {
                  $0["binding"]["session_id"] == session["id"] && $0["kind"] != "exact_resume"
              }) else { return recovery("\(role.roleTitle) stopped without a matching report.") }
        guard let live = scope.state["active_sessions"].items.first(where: { $0["id"] == session["id"] }),
              live["setup_operation_id"] == setup["setup_operation_id"], live["attempt_id"] == attempt,
              live["task_id"] == setup["validation_task_id"], live["role"].text == role,
              live["validation_cell"].text == (discovery ? "trip_setup_discovery" : "trip_setup_probe"),
              ["generation", "status", "resume_count", "provider"].allSatisfy({ live[$0] == session[$0] }),
              live.has("id", "transcript_epoch", "role_generation_id"), !live["launch"]["executable_version"].text.isEmpty,
              TicketRole(live["launch"]) == scope.roles[role],
              live["has_newer_generation"] == 0 || live["has_newer_generation"] == false,
              live["process_group_quiescent"] == 1 || live["process_group_quiescent"] == true else {
            return recovery("Argus Prime couldn’t verify the stopped \(role.roleTitle) session.")
        }
        let operation = "team-resume-" + session.id + "-" + live["transcript_epoch"].text
        return .send(PreparationCommand(operation, "Collecting the \(role.roleTitle) report", [
            "kind": "role_resume", "session_id": session["id"], "expected_epoch": live["transcript_epoch"], "prompt": ""
        ], operation: true, grant: grant) { response in
            let result = response["result"]
            return result["status"] == "running_resumed_unverified" && result["attempt_id"] == attempt &&
                result["session_id"] == session["id"] && result["launch"]["executable_version"] == live["launch"]["executable_version"] &&
                result["task_id"] == live["task_id"] && result["role_generation_id"] == live["role_generation_id"] &&
                result["launch"]["role"].text == role && TicketRole(result["launch"]) == scope.roles[role]
        })
    }

    private func activate(local: Bool = false) -> PreparationStep {
        let id = "team-activate-" + setupID + "-" + setup["proposal_hash"].text + scope.guideRevisionSuffix
        let guides = setup["proposal"].teamInstructions(in: project)
        let checks = teamCommands(setup["proposal"]["verification"]).joined(separator: "\n")
        let access = local
            ? "Six local checks complete. Each role is checked again on real work in a separate workspace. Work can use credits and will pause if evidence is missing."
            : "We’ll check work access before queueing tasks. Any paid tests need your approval."
        let grant = PreparationGrant(id, "Save this team for the project",
            access + " No project files or Git settings will change.\n\n" +
            "Use moderate test coverage. Explain when documentation needs no update. External terminal automation is off.\n\n" +
            guides + "\n\n" +
            "Save these project tests. Running them needs separate approval.\n" + checks,
            presentation: .init(heading: "Save this TRIP team?", button: "Save team", roster: roster, explainTrip: true))
        return .send(PreparationCommand(id, "Saving the team in Argus Prime", [
            "kind": "trip", "action": "adopt_installation", "project_id": project["id"],
            "expected_project_version": project["version"], "configuration": setup["proposal"]
        ], grant: grant) { response in
            let result = response["result"]
            return result["entity_id"] == project["id"] && result["version"].follows(project["version"]) &&
                result["detail"]["config_revision_id"].present
        })
    }
}
