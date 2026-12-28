import Foundation

/// The service derives these identities from the actual task settings and installed CLIs.
/// A matching model name, a successful setup test or a general provider check is insufficient.
@MainActor
func nextRuntimePreparation(_ scope: PreparationScope, model: DesktopModel) async throws -> PreparationStep {
    if let batch = scope.runtimeBatch, let step = batch.next(scope) { return step }
    let owner = scope.projectSetup ? "projects/" + desktopSegment(scope.project.id) : "tasks/" + desktopSegment(scope.task.id)
    let rows = try await model.read("/api/" + owner + "/role-preparations")
    try Task.checkCancellation()
    guard rows.items.count == RunRole.tripOrder.count,
          Set(rows.items.map { $0["role"].text }) == Set(RunRole.tripOrder) else { throw DesktopError.stale }
    if let batch = scope.runtimeBatch, !batch.matchesCurrent(rows.items) {
        return .blocked("The checked installation or team changed. Review the installed tools and check the team again.")
    }
    var localRoles = Set<String>()
    let pending = rows.items.filter {
        $0["status"] == "unverified" && (scope.replacement == nil || $0["role"] == "implementer")
    }
    if !scope.main && !scope.paidTests && !pending.isEmpty && scope.runtimeBatch == nil {
        let profiles = pending.compactMap { row -> J? in
            guard let chosen = scope.roles[row["role"].text], chosen.complete, chosen == TicketRole(row["config"]) else { return nil }
            return chosen.config
        }
        guard profiles.count == pending.count else { throw DesktopError.stale }
        let preview = try await RuntimeInspection.inspect(profiles, model: model)
        let local = RuntimeInspection(preview: preview, fullAccess: scope.fullAccess)
        for (row, profile) in zip(pending, profiles) {
            let role = TaskRuntimeRole(row: row)
            if let reason = local.issue(profile, expectedVersion: role.version.text) {
                return .blocked(role.name + " · " + reason)
            }
            if local.installation(profile).mapsFirstUse("trip:" + role.role) {
                localRoles.insert(role.role)
            }
        }
        if let agy = profiles.first(where: { $0["provider"] == "agy" }) {
            let status = try await model.read("/api/providers/agy/installation")
            try Task.checkCancellation()
            if let issue = agyProbeIssue(local.installation(agy), status: status) { return .blocked(issue) }
        }
    }
    let evidence = try await runtimeEvidence(for: rows.items, snapshot: scope.state) {
        try await model.read("/api/state")
    }
    let step = try taskRuntimeStep(scope, rows: rows.items, evidence: evidence, localRoles: localRoles)
    guard case .send(let command) = step, !command.body["admission_id"].isNull else { return step }
    let setup = activatedSetup(scope)
    let admission = setup.row("runtime_admissions", command.body["admission_id"].text)
    let issue: String?
    if command.body["action"] == "authorize_runtime_admission" {
        issue = try await RuntimeInspection.authorizationIssue(admission, model: model, fullAccess: scope.fullAccess)
    } else if command.body["kind"] == "runtime_probe_launch" {
        guard let probe = admission["probes"].items.first(where: { $0["role"] == command.body["role"] })
        else { throw DesktopError.stale }
        let profile = probe["profile"]
        let preview = try await RuntimeInspection.inspect([profile], model: model)
        let local = RuntimeInspection(preview: preview, fullAccess: scope.fullAccess)
        if let reason = local.issue(profile, expectedVersion: probe["executable_version"].text) {
            issue = reason
        } else if profile["provider"] == "agy" {
            let status = try await model.read("/api/providers/agy/installation")
            issue = agyProbeIssue(local.installation(profile), status: status)
        } else {
            issue = nil
        }
    } else {
        issue = nil
    }
    try Task.checkCancellation()
    return issue.map(PreparationStep.blocked) ?? step
}

// The general role preview follows PATH. While the service is working on an
// approved admission, use that admission's exact identities instead. The host
// verifies the original executable and policy again at each launch or resume.
struct RuntimeCheckBatch {
    fileprivate let setupID: J
    fileprivate let grant: PreparationGrant
    fileprivate let roles: [TaskRuntimeRole]

    fileprivate func matchesCurrent(_ rows: [J]) -> Bool {
        roles.allSatisfy { role in
            rows.contains { $0["role"] == role.row["role"] && $0["capability_key"] == role.row["capability_key"] }
        }
    }

    fileprivate func next(_ scope: PreparationScope) -> PreparationStep? {
        let stop = PreparationStep.blocked("The approved checks changed. Review the team and its sessions before continuing.")
        let setup = activatedSetup(scope)
        guard scope.grants[grant.key] == grant, setup["setup_operation_id"] == setupID,
              let id = roles.first?.link.id, !id.isEmpty else { return stop }
        let group = setup.row("runtime_admissions", id)
        let probes = group["probes"].items
        if group["summary"]["superseded"].flag { return stop }
        if let failed = probes.first(where: { $0["state"].oneOf("failed", "stale") }) {
            let role = failed["role"].text.roleTitle
            guard settledRuntimeChecks(probes, setup: setup) else {
                return .blocked("\(role) couldn’t finish its access check. Review the session in History and wait for it to stop before retrying.")
            }
            return .blocked("\(role) couldn’t finish. Dismiss this message and check again. Completed results are kept.")
        }
        guard group["authorized_at"].present, group["state"].oneOf("authorized", "running", "awaiting_publication", "ready"),
              !setup["recoveries"].items.contains(where: { $0["runtime_admission_id"] == group["id"] }),
              Set(probes.map { $0["role"].text }).count == probes.count,
              probes.allSatisfy({ probe in
                  probe["state"].oneOf("current", "published") || roles.contains { $0.row["role"] == probe["role"] }
              }) else { return stop }
        var remaining: [TaskRuntimeRole] = []
        for approved in roles {
            guard let probe = probes.first(where: { $0["role"] == approved.row["role"] }),
                  !probe["state"].oneOf("failed", "stale", "pending_approval"),
                  scope.task.setting(approved.role)["revision"] == approved.row["requested_revision"],
                  approved.link["session_id"].isNull || approved.link["session_id"] == probe["session_id"] else { return stop }
            // Only progress fields may change under the approved scope hash.
            var row = approved.row
            row["runtime_admission"]["state"] = group["state"]
            row["runtime_admission"]["probe_state"] = probe["state"]
            row["runtime_admission"]["session_id"] = probe["session_id"]
            let role = TaskRuntimeRole(row: row)
            guard role.matches(group, probe: probe, scope: scope) else { return stop }
            if probe["state"] == "published" {
                guard let result = scope.replies[role.prefix + "publish"]?["result"],
                      result["entity_id"] == group["id"], result["detail"]["proof"]["config_hash"] == row["capability_key"]
                else { return stop }
                continue
            }
            guard role.matchesReceipts(scope.replies),
                  probe["session_id"].isNull || approved.link["session_id"].present || scope.replies[role.prefix + "launch"] != nil
            else { return stop }
            remaining.append(role)
        }
        guard let role = remaining.first(where: { $0.link["session_id"].present }) ?? remaining.first else { return nil }
        return runtimeAction(role, setup: setup, scope: scope, grant: grant)
    }
}

private func activatedSetup(_ scope: PreparationScope) -> J {
    scope.state.activeTripSetup(for: scope.project)
}

private struct TaskRuntimeRole {
    let row: J
    var role: String { row["role"].text }
    var name: String { role.roleTitle }
    var custom: Bool { row["task_profile_source"] == "task_override" }
    var firstUse: Bool { row["status"] == "first_use" && row["exact_runtime_authority"].flag }
    var supported: Bool { row["status"] == "supported" && row["exact_runtime_authority"].flag }
    var needsActivation: Bool { custom && !row["task_profile_activated"].flag }
    var link: J { row["runtime_admission"] }
    var version: J { row["compatibility"]["observed_version"] }
    var activationID: String { "runtime:activate:" + role }
    var prefix: String { "runtime:" + role + ":" }

    func canRefreshPreview(_ replies: [String: J]) -> Bool {
        replies["runtime:prepare:team"] == nil && replies["runtime:prepare:" + role] == nil &&
            !replies.keys.contains { $0.hasPrefix("runtime:") && !$0.hasPrefix("runtime:prepare:") && !$0.hasSuffix(":local") }
    }

    func matchesReceipts(_ replies: [String: J]) -> Bool {
        if let checked = replies[prefix + "local"]?["result"] {
            guard firstUse, checked["detail"].matches(row, "role", "capability_key") else { return false }
        }
        if let preview = replies["runtime:prepare:team"] ?? replies["runtime:prepare:" + role] {
            let detail = preview["result"]["detail"]
            guard detail["admission_id"] == link["id"], detail["scope_hash"] == link["scope_hash"] else { return false }
        }
        for action in ["launch", "resume"] {
            guard let previous = replies[prefix + action]?["result"] else { continue }
            guard previous["admission_id"] == link["id"], previous["session_id"] == link["session_id"] else { return false }
        }
        if let result = replies[prefix + "publish"]?["result"] {
            guard supported, result["entity_id"] == link["id"], result["detail"]["proof"]["config_hash"] == row["capability_key"]
            else { return false }
        }
        return replies[activationID] == nil || ((supported || firstUse) && !needsActivation)
    }

    func hasProof(in state: J) -> Bool {
        state["capabilities"].items.contains {
            $0["provider"] == row["config"]["provider"] && $0["role"] == row["role"] &&
                $0["mode"] == "interactive_pty" && $0["status"] == "supported" &&
                $0["proof"]["qualification_contract"] == "functional-v2" && $0["config_hash"] == row["capability_key"]
        }
    }

    func matches(_ group: J, probe: J, scope: PreparationScope) -> Bool {
        let configuration = scope.project["trip"]["configuration"]
        let profile = probe["profile"]
        return !link.id.isEmpty && group["project_id"] == scope.project["id"] &&
            group.fields["task_id"] == (custom ? scope.task["id"] : J.null) &&
            !link["scope_hash"].text.isEmpty && group["scope_hash"] == link["scope_hash"] &&
            group["state"] == link["state"] && group["fresh_call_count"] == link["fresh_call_count"] &&
            probe["state"] == link["probe_state"] && probe["session_id"] == link["session_id"] &&
            probe["settings_revision"] == (custom ? row["requested_revision"] : J.null) &&
            probe["project_config_revision_id"] == configuration["id"] &&
            probe["project_configuration_hash"] == configuration["configuration_hash"] &&
            probe["capability_key"] == row["capability_key"] && probe["executable_version"] == version &&
            probe["qualification_contract"] == "functional-v2" && probe["adapter"] == row["adapter"] &&
            profile["adapter"] == row["adapter"] && TicketRole(profile) == TicketRole(row["config"]) &&
            profile["authority"].text == (role == "implementer" ? "workspace-write" : "read-only") &&
            profile["session"].text == (role == "final_verifier" ? "fresh" : "retained")
    }

    func prepare(_ scope: PreparationScope, allDefaults: Bool, local: Bool = false) -> PreparationStep {
        var body: J = ["kind": "trip", "action": local ? "check_runtime_locally" : "prepare_runtime_admission", "project_id": scope.project["id"],
                       "expected_version": custom ? scope.task["version"] : scope.project["version"]]
        if !allDefaults { body["role"] = row["role"] }
        if custom {
            body["task_id"] = scope.task["id"]
            body["settings_revision"] = row["requested_revision"]
        }
        if local {
            return .send(PreparationCommand(prefix + "local", "Checking \(name) locally", body) { reply in
                reply["result"]["detail"].matches(row, "role", "capability_key")
            })
        }
        let key = allDefaults ? "team" : role
        return .send(PreparationCommand("runtime:prepare:" + key, "Checking work access", body, validate: { reply in
            let profiles = reply["result"]["detail"]["profiles"].items
            let expected = allDefaults ? RunRole.tripOrder : [role]
            return profiles.count == expected.count && Set(profiles.map { $0["role"].text }) == Set(expected) &&
                profiles.allSatisfy {
                    $0["source"] == row["task_profile_source"] &&
                        $0["settings_revision"] == (custom ? row["requested_revision"] : J.null)
                }
        }))
    }

    func activate(_ scope: PreparationScope, grant: PreparationGrant) -> PreparationStep {
        let body = scope.task.taskCommand("activate_task_profile", [
            "role": row["role"], "settings_revision": row["requested_revision"]
        ])
        return .send(PreparationCommand(activationID, "Applying \(name) to this task", body, grant: grant, validate: {
            let result = $0["result"]
            let expected = scope.replacement == nil ? "task_profile_activated" : "replacement_eligible_at_safe_boundary"
            return result["entity_id"] == scope.task["id"] && result["state"].text == expected &&
                result["detail"]["capability_key"] == row["capability_key"] &&
                result["detail"]["role"] == row["role"] && result["detail"]["settings_revision"] == row["requested_revision"]
        }))
    }
}

private func runtimeGrant(_ scope: PreparationScope, team: [TaskRuntimeRole]) throws -> PreparationGrant {
    // Keep completed steps in this batch until every paid check and task-only activation is done.
    // The service scope hash includes the project binding, roles, adapters and exact probe identities.
    let checks = team.filter { (!$0.supported && (!$0.firstUse || scope.paidTests)) || scope.replies[$0.prefix + "publish"] != nil }
    // A check that already returned evidence before this review only needs
    // publication. Keep this distinction in the grant binding as well as the text.
    let received = checks.filter { role in
        role.link["probe_state"].oneOf("evidence_recorded", "published") &&
            scope.replies[role.prefix + "launch"] == nil && scope.replies[role.prefix + "resume"] == nil
    }
    let saving = Set(received.map(\.role))
    let paid = checks.filter { !saving.contains($0.role) }
    let activations = team.filter { $0.needsActivation || scope.replies[$0.activationID] != nil }
    let identities: [J] = team.map { role in
        [role.row["role"], role.row["requested_revision"], role.row["task_profile_source"],
         role.row["config"], role.row["capability_key"], role.version, role.link["id"], role.link["scope_hash"]]
    }
    let binding: J = [scope.project["id"], scope.task["id"], scope.project["trip"]["active_config_revision_id"],
                      .array(identities), .array(paid.map { $0.row["role"] }), .array(received.map { $0.row["role"] }),
                      .array(activations.map { $0.row["role"] })]
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    let key = desktopDigest(String(decoding: try encoder.encode(binding), as: UTF8.self))
    var lines = [scope.projectSetup ? "Check access for future tasks in a separate copy." :
        scope.project["display_name"].text + " · " + scope.task["title"].text]
    if let manager = team.first(where: { $0.role == "manager" }) {
        let eligible = manager.row["phone_manager_reply"] == true &&
            (!scope.main || manager.row["config"]["provider"] != "codex")
        lines.append(eligible
            ? "With guidance enabled, the phone can answer supported Manager questions after the Mac checks the live session. Other roles need the Mac."
            : "Use the Mac for guidance with this team.")
    }
    if scope.replacement != nil {
        lines.append("Check only this replacement Implementer. The handoff requires a separate confirmation.")
    }
    if !received.isEmpty {
        lines.append("Save results already received · " + received.map(\.name).joined(separator: ", "))
    }
    if !paid.isEmpty {
        let included = Set(checks.map(\.role))
        let covered = team.filter { $0.supported && !included.contains($0.role) }
        let local = team.filter { $0.firstUse && !included.contains($0.role) }
        lines.append("Paid access tests · " + paid.map(\.name).joined(separator: ", "))
        lines.append(setupMacNotice)
        if !covered.isEmpty {
            lines.append("Already verified · " + covered.map(\.name).joined(separator: ", "))
        }
        if !local.isEmpty {
            lines.append("Local checks only · " + local.map(\.name).joined(separator: ", "))
        }
        lines.append("Each tested role can make several requests. Your provider determines the cost. We’ll save each successful result.")
        lines.append(paid.contains { $0.role == "implementer" }
                     ? "Only the Implementer can edit the separate copy." : "These roles can only read the separate copy.")
        if scope.fullAccess { lines.append(taskAccessNotice(usesClaude: scope.usesClaude)) }
    }
    if !activations.isEmpty {
        lines.append("Apply these exact choices to this task only. This does not start the task.")
        if activations.contains(where: { $0.firstUse }) {
            lines.append("Locally checked roles still need evidence on real work. Their first task can use credits.")
        }
    }
    let listed = Set((checks + activations).map(\.role))
    let members = team.filter { listed.contains($0.role) }
    let roster = members.map { role in
        let phone = role.role == "manager" && role.row["phone_manager_reply"].flag &&
            (!scope.main || role.row["config"]["provider"] != "codex")
        let guidance = phone ? "Phone replies for supported questions" : "Guidance on Mac only"
        return "\(role.name) · \(TicketRole(role.row["config"]).summary) · \(role.version.text)" +
            (role.custom ? " · Task only" : "") + " · " + guidance
    }.joined(separator: "\n")
    let title: String, heading: String
    if !paid.isEmpty {
        title = "Check work access"
        heading = "Check access for task work?"
    } else if !received.isEmpty {
        title = "Save results"
        heading = "Save the completed access checks?"
    } else {
        title = "Apply task choices"
        heading = "Apply these choices to this task?"
    }
    let hint = PreparationPresentation(
        heading: heading, button: title,
        usage: paid.isEmpty ? nil : "Up to \(paid.count) paid role \(paid.count == 1 ? "check" : "checks")",
        roster: roster, explainTrip: true
    )
    return PreparationGrant("runtime:" + key, title, lines.joined(separator: "\n"), presentation: hint)
}

// An installation preview can establish compatibility after the window's
// first snapshot without changing the database revision. Refresh evidence
// once on disagreement, without repeating any preparation or provider call.
@MainActor
func runtimeEvidence(for rows: [J], snapshot: J, refresh: () async throws -> J) async throws -> J {
    let needsProof = rows.contains {
        let role = TaskRuntimeRole(row: $0)
        return role.supported && !role.hasProof(in: snapshot)
    }
    guard needsProof else { return snapshot }
    let current = try await refresh()
    try Task.checkCancellation()
    guard current.matches(snapshot, "incarnation", "revision") else { throw DesktopError.stale }
    return current
}

func taskRuntimeStep(_ scope: PreparationScope, rows: [J], evidence: J, localRoles: Set<String> = []) throws -> PreparationStep {
    let task = scope.task, project = scope.project, trip = project["trip"]
    let setup = activatedSetup(scope), configuration = trip["configuration"]
    let validDraft = !task.id.isEmpty && task["project_id"] == project["id"] && task["lifecycle"] == "backlog" &&
        !task["archived"].flag && task["active_attempt"].isNull &&
        (task["workflow"]["family"] == "trip" || (task["workflow"].isNull && !scope.main))
    let validTask = scope.replacement?.matches(task, state: scope.state) ?? validDraft
    guard !project.id.isEmpty, scope.projectSetup ? task.isNull && !scope.main : validTask,
          trip["readiness"] == "ready", !setup.isNull,
          !configuration.id.isEmpty, configuration["id"] == trip["active_config_revision_id"],
          configuration["id"] == project["settings"]["trip_config_revision_id"],
          rows.count == RunRole.tripOrder.count, scope.roles.count == rows.count else { throw DesktopError.stale }

    var team: [TaskRuntimeRole] = []
    let keys = scope.replacement == nil ? RunRole.tripOrder : ["implementer"]
    for key in keys {
        let setting = task.setting(key)
        guard let row = rows.first(where: { $0["role"].text == key }),
              let chosen = scope.roles[key], chosen.complete, TicketRole(row["config"]) == chosen else { throw DesktopError.stale }
        if scope.projectSetup {
            guard row.fields["task_id"] == J.null, row.fields["requested_revision"] == J.null,
                  TicketRole(project["settings"]["roles"][key]) == chosen else { throw DesktopError.stale }
        } else {
            guard !setting.isNull, row["task_id"] == task["id"], row["requested_revision"].number != nil,
                  row["requested_revision"] == setting["revision"], TicketRole(setting["config"]) == chosen
            else { throw DesktopError.stale }
        }
        let role = TaskRuntimeRole(row: row)
        if key == "manager", role.version.present,
           let issue = managerTerminalIssue(provider: row["config"]["provider"], supported: row["manager_terminal_supported"]) {
            return .blocked(issue)
        }
        guard row["qualification_contract"] == "functional-v2", row["compatibility"]["status"] == "matched",
              !role.version.text.isEmpty, !row["capability_key"].text.isEmpty, !row["adapter"].text.isEmpty,
              (!scope.projectSetup && role.custom) || row["task_profile_source"] == "project_default" else {
            let reason = row["exact_runtime_reason"].present ? row["exact_runtime_reason"] : row["reason"]
            return .blocked("\(role.name) · \(reason.text) Check the tool, version and sign-in in AI tools, or choose another model.")
        }
        if role.firstUse && scope.main {
            return .blocked("\(role.name) · A local check covers separate workspaces only. Choose a separate workspace or review paid tests in Project setup before using Original folder.")
        }
        guard role.custom == (chosen != TicketRole(project["settings"]["roles"][key])),
              role.firstUse || (role.supported && role.hasProof(in: evidence)) ||
                (row["status"] == "unverified" && row["exact_runtime_authority"] == false),
              row["task_profile_activated"] == true || row["task_profile_activated"] == false,
              role.matchesReceipts(scope.replies) else { throw DesktopError.stale }
        team.append(role)
    }
    let outstanding = team.filter { !$0.supported && (!$0.firstUse || scope.paidTests) }
    if outstanding.isEmpty && !team.contains(where: { $0.needsActivation }) { return .ready }
    var missing = outstanding.first { $0.link.isNull }
    for role in outstanding where !role.link.isNull {
        // The lookup can return a settled record for a capability that is no longer current.
        // Get a fresh, free preview for just that role, never replay an action from this run.
        if role.link["state"] == "ready" && ["published", "current"].contains(role.link["probe_state"].text) {
            guard role.canRefreshPreview(scope.replies) else { throw DesktopError.stale }
            if missing == nil { missing = role }
            continue
        }
        let group = setup.row("runtime_admissions", role.link.id)
        let probes = group["probes"].items
        guard let probe = probes.first(where: { $0["role"] == role.row["role"] }),
              role.matches(group, probe: probe, scope: scope),
              Set(probes.map { $0["role"].text }).count == probes.count,
              group["fresh_call_count"].number == Int64(probes.filter { $0["state"] != "current" }.count) else { throw DesktopError.stale }
        if setup["recoveries"].items.contains(where: { $0["runtime_admission_id"] == group["id"] }) {
            return .blocked("An interrupted team check needs attention. Review it in Project setup before trying again.")
        }
        // A failed member can leave the rest of a batch authorized but unstarted.
        // Replace only outstanding previews, never pay against that old batch.
        if let failed = probes.first(where: { $0["state"].oneOf("failed", "stale") }) {
            guard settledRuntimeChecks(probes, setup: setup) else {
                return .blocked("Review the team’s sessions. Argus Prime can’t confirm that the previous checks stopped.")
            }
            guard role.canRefreshPreview(scope.replies) else {
                return .blocked("\(failed["role"].text.roleTitle) couldn’t finish. Review the session, then dismiss this message and retry the check.")
            }
            if missing == nil { missing = role }
            continue
        }
        if group["summary"]["superseded"].flag {
            guard role.canRefreshPreview(scope.replies) else { throw DesktopError.stale }
            if missing == nil { missing = role }
            continue
        }
        guard !group["state"].oneOf("failed", "stale"), probes.allSatisfy({ other in
            ["current", "published"].contains(other["state"].text) || outstanding.contains {
                $0.row["role"] == other["role"] && $0.link.id == group.id
            }
        }) else { throw DesktopError.stale }
    }
    let local = outstanding.first { role in
        localRoles.contains(role.role) && (role.link.isNull || role.link["state"] == "pending_approval" ||
            role.link["state"].oneOf("ready", "failed", "stale"))
    }
    if !scope.main, !scope.paidTests, let local,
       !outstanding.contains(where: { $0.link["state"].oneOf("authorized", "running", "awaiting_publication") }) {
        return local.prepare(scope, allDefaults: false, local: true)
    }
    if scope.projectSetup && !scope.paidTests, let role = outstanding.first {
        let reason = role.row["exact_runtime_reason"].text
        return .blocked("\(role.name) · \(reason.isEmpty ? "Local checks are unavailable." : reason) Review AI tools and the saved check in History. To continue a supported paid test, choose paid tests in Project setup.")
    }
    if let missing {
        let allDefaults = scope.replacement == nil && outstanding.count == team.count &&
            outstanding.allSatisfy { !$0.custom && $0.link.isNull }
        return missing.prepare(scope, allDefaults: allDefaults)
    }
    let grant = try runtimeGrant(scope, team: team)
    // Finish any live session first. Never start a second check to get around a paused CLI.
    if let role = outstanding.first(where: { !$0.link["session_id"].isNull }) ?? outstanding.first {
        let action = runtimeAction(role, setup: setup, scope: scope, grant: grant)
        guard case .send(var command) = action else { return action }
        command.runtimeBatch = RuntimeCheckBatch(setupID: setup["setup_operation_id"], grant: grant,
                                                 roles: outstanding.filter { $0.link.id == role.link.id })
        return .send(command)
    }
    guard let role = team.first(where: { $0.needsActivation }) else { return .ready }
    return role.activate(scope, grant: grant)
}

private func settledRuntimeChecks(_ probes: [J], setup: J) -> Bool {
    // The setup owns the full history of these attempts. Older exited
    // sessions can have aged out of the workspace's recent session list.
    let sessions = setup["sessions"].items
    return probes.allSatisfy { probe in
        guard ["current", "published", "pending_approval", "authorized", "failed", "stale"].contains(probe["state"].text) else {
            return false
        }
        let matching = sessions.filter { !probe["attempt_id"].isNull && $0["attempt_id"] == probe["attempt_id"] }
        guard matching.allSatisfy({ session in
            if session["status"] == "launch_failed" { return true }
            return session["status"] == "exited" && session["process_group_quiescent"] == true
        }) else { return false }
        if probe["session_id"].isNull { return probe["session_status"].isNull }
        return matching.contains { $0["id"] == probe["session_id"] && $0["role"] == probe["role"] && $0["status"] == probe["session_status"] }
    }
}

private func runtimeAction(_ role: TaskRuntimeRole, setup: J, scope: PreparationScope, grant: PreparationGrant) -> PreparationStep {
    let group = setup.row("runtime_admissions", role.link.id)
    guard let probe = group["probes"].items.first(where: { $0["role"] == role.row["role"] }) else {
        return .blocked("Refresh to check the selected team.")
    }
    let status = probe["state"].text, groupState = group["state"].text
    if status == "pending_approval" && groupState == "pending_approval" {
        let body: J = ["kind": "trip", "action": "authorize_runtime_admission",
                       "admission_id": group["id"], "scope_hash": group["scope_hash"]]
        return .send(PreparationCommand("runtime:authorize:" + group.id, "Preparing access checks", body, grant: grant, validate: {
            $0["result"]["entity_id"] == group["id"] && $0["result"]["detail"]["scope_hash"] == group["scope_hash"] &&
                $0["result"]["state"] == "authorized"
        }))
    }
    let stopped = PreparationStep.blocked("Review the \(role.name) session. Argus Prime couldn’t confirm that it’s safe to continue.")
    guard !group["authorized_at"].text.isEmpty, !probe["attempt_id"].text.isEmpty else { return stopped }
    let resume = !probe["session_id"].isNull
    if resume {
        guard let session = setup["sessions"].items.first(where: {
            !$0.id.isEmpty && $0["id"] == probe["session_id"] && $0["role"] == probe["role"] &&
                $0["attempt_id"] == probe["attempt_id"] && $0["status"] == probe["session_status"]
        }) else { return stopped }
        if session["status"] == "interrupt_requested" && probe["state"].oneOf("running", "evidence_recorded") {
            // The service stops a completed interactive turn before it can
            // resume the conversation or publish its evidence.
            return .wait("Waiting for \(role.name) to stop…", role: role.role)
        }
        if ["launch_reserved", "running"].contains(session["status"].text) {
            let status = "Checking \(role.name) access…"
            let live = scope.state.row("active_sessions", session.id)
            guard live["runtime_admission_id"] == group["id"], live["attempt_id"] == probe["attempt_id"],
                  live["role"] == probe["role"], live["status"] == "running" else { return .wait(status, role: probe["role"].text) }
            return .session(session.id, status)
        }
        guard session["status"] == "exited" else { return stopped }
        if status == "evidence_recorded" {
            let body: J = ["kind": "trip", "action": "publish_runtime_proof", "admission_id": group["id"], "role": probe["role"]]
            return .send(PreparationCommand(role.prefix + "publish", "Saving the \(role.name) result", body, grant: grant, validate: {
                let result = $0["result"], proof = result["detail"]["proof"]
                return result["entity_id"] == group["id"] && result["detail"]["role"] == probe["role"] &&
                    proof["qualification_contract"] == "functional-v2" && proof["status"] == "supported" &&
                    proof["session_id"] == probe["session_id"] && proof["config_hash"] == probe["capability_key"]
            }))
        }
        guard ["running", "awaiting_resume"].contains(status), ["running", "awaiting_publication"].contains(groupState),
              role.role != "final_verifier", session["resume_count"] == 0, probe["has_native_session"].flag,
              canResumeRuntimeCheck(scope.state, group: group, session: session, version: role.version) else { return stopped }
    } else {
        guard status == "authorized", ["authorized", "running"].contains(groupState) else { return stopped }
    }
    let body: J = ["kind": resume ? "runtime_probe_resume" : "runtime_probe_launch", "admission_id": group["id"], "role": probe["role"]]
    let title = resume ? "Collecting the \(role.name) result" : "Checking \(role.name) access"
    return .send(PreparationCommand(role.prefix + (resume ? "resume" : "launch"), title, body, operation: true, grant: grant, validate: {
        let result = $0["result"]
        return result["attempt_id"] == probe["attempt_id"] && TicketRole(result["launch"]) == TicketRole(probe["profile"]) &&
            result["launch"]["role"] == probe["role"] && !result["session_id"].text.isEmpty &&
            (!resume || result["session_id"] == probe["session_id"])
    }))
}

private func canResumeRuntimeCheck(_ state: J, group: J, session: J, version: J) -> Bool {
    guard let current = state["active_sessions"].items.first(where: {
        $0["id"] == session["id"] && $0["runtime_admission_id"] == group["id"] && $0["role"] == session["role"] &&
            $0["attempt_id"] == session["attempt_id"] && $0["launch"]["executable_version"] == version
    }) else { return false }
    return state["continuation_actions"].items.contains {
        let binding = $0["binding"]
        return $0["kind"] == "exact_resume" && $0["enabled"].flag && $0["operation"] == "runtime_probe_resume" &&
            binding["runtime_admission_id"] == group["id"] && binding["role"] == session["role"] &&
            binding["session_id"] == current["id"] && binding["role_generation_id"] == current["role_generation_id"] &&
            binding["transcript_epoch"] == current["transcript_epoch"] && binding["attempt_id"] == current["attempt_id"]
    }
}
