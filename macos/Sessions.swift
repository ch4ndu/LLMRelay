import Foundation
import SwiftUI

private extension J {
    var recordedTrue: Bool { flag || number == 1 }
    var recordedFalse: Bool { self == false || number == 0 }
    var label: String { desktopWords(text) }
    var valueLabel: String { number.map { String($0) } ?? (text.isEmpty ? "Unknown" : text) }
    var revisionValid: Bool { (number ?? -1) >= 0 && number != Int64.max }
    var epoch: String { self["transcript_epoch"].text }
    var roleKey: String { self["role"].text }
    var stopped: Bool { self["status"] == "exited" && self["process_group_quiescent"].recordedTrue }
    var acceptsTerminalInput: Bool { self["terminal_input_supported"].flag }
    var promptTitle: String? {
        let prompt = self["native_prompt"]
        guard promptMatchesCurrentRun, !prompt.isNull, !prompt["dismissed"].flag else { return nil }
        switch prompt["kind"].text {
        case "permission_prompt": return "Review a terminal permission"
        case "elicitation_url_dialog": return "Review a link"
        default: return "Answer a terminal question"
        }
    }
    var cmuxConnectionIssue: String? {
        switch self["state"].text {
        case "failed" where self["surface"].isNull && self["retry_available"] == false:
            return "This service isn’t paired with cmux. Use Connect from a terminal to pair it or open this session directly."
        case "failed", "lost":
            return "cmux couldn’t show this session. Check that cmux is running and allows access, or use Connect from a terminal."
        default: return nil
        }
    }
    var permissionDeliveryPending: Bool {
        !self["actionable"].flag && self["native_resolution"].isNull &&
            ["not_reserved", "reserved", "unknown", "deny_required"].contains(self["delivery_state"].text)
    }
    var pendingServiceCheck: Bool {
        self["authorization"]["state"] == "pending" && self["authorization"]["action_state"] == "actionable"
    }

    func isNext(after value: J) -> Bool {
        guard let before = value.number, before >= 0, before < Int64.max else { return false }
        return number == before + 1
    }

    func sameProfile(as other: J) -> Bool {
        containsText("provider", "model", "effort") && ["provider", "model", "effort"].allSatisfy { self[$0] == other[$0] }
    }

    func containsText(_ keys: String...) -> Bool {
        keys.allSatisfy { !self[$0].text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }

    func belongsTo(_ session: J) -> Bool {
        self["session_id"] == session["id"] && self["task_id"] == session["task_id"]
            && self["attempt_id"] == session["attempt_id"] && self["role_generation_id"] == session["role_generation_id"]
    }

    func identifiesRun(_ session: J) -> Bool {
        belongsTo(session) && !epoch.isEmpty && epoch == session.epoch
    }


}

extension J {
    var promptMatchesCurrentRun: Bool {
        let binding = self["native_prompt"]["dismissal"]
        return binding.isNull || (binding.identifiesRun(self)
            && binding["accepted_hook_event_id"] == self["native_turn"]["accepted_hook_event_id"])
    }
}

struct AgentSession: Identifiable {
    let session: J
    let task: J
    let setup: J
    let project: J
    let currentSetup: Bool
    var id: String { session.id }
    var isSetup: Bool { !session["setup_operation_id"].isNull }
    var runtimeOwner: J? {
        guard session["validation_cell"] == "trip_runtime_probe", session["runtime_admission_id"].present,
              setup["state"] == "activated", setup["project_id"] == project["id"],
              setup["validation_task_id"] == session["task_id"] else { return nil }
        let groups = setup["runtime_admissions"].items.filter { $0["id"] == session["runtime_admission_id"] }
        guard groups.count == 1, let group = groups.first, group["project_id"] == project["id"],
              group.fields["task_id"] == J.null || group["task_id"].present else { return nil }
        let probes = group["probes"].items.filter { $0["role"] == session["role"] || $0["session_id"] == session["id"] }
        guard probes.count == 1, let probe = probes.first,
              probe["role"] == session["role"], probe["session_id"] == session["id"],
              probe["attempt_id"] == session["attempt_id"], probe["session_status"] == session["status"],
              probe["profile"]["provider"] == session["provider"], TicketRole(probe["profile"]) == TicketRole(session["launch"]),
              probe["project_config_revision_id"].present, probe["project_config_revision_id"] == project["trip"]["active_config_revision_id"],
              probe["capability_key"].present, group["scope_hash"].present, group["authorized_at"].present,
              group["task_id"].isNull ? probe.fields["settings_revision"] == J.null : probe["settings_revision"].number != nil
        else { return nil }
        return group
    }
    var ownerTaskID: String {
        guard isSetup else { return session["task_id"].text }
        return runtimeOwner?["task_id"].text ?? ""
    }
    var currentTask: Bool {
        !task.isNull && task["project_id"] == project["id"] && task["active_attempt"]["id"] == session["attempt_id"]
            && !task["archived"].flag && task["version"].revisionValid
            && !["done", "cancelled"].contains(task["lifecycle"].text)
    }
    var providerName: String {
        session["provider"] == "agy" ? "Antigravity (AGY)" : WorkspaceTicket.providerName(session["provider"].text)
    }
    fileprivate var watchRole: String {
        let lane = session["lane_id"].text
        let role = session.roleKey.roleTitle
        return lane.isEmpty || lane == "default" ? role : role + " · " + lane
    }
    var currentOwner: Bool {
        guard project.containsText("id", "repository_path") else { return false }
        if !isSetup { return currentTask }
        if session["runtime_admission_id"].present || session["validation_cell"] == "trip_runtime_probe" {
            guard runtimeOwner != nil else { return false }
        }
        return setup.containsText("setup_operation_id", "validation_task_id")
            && currentSetup
            && setup["validation_task_id"] == session["task_id"]
            && setup["sessions"].items.contains {
                $0.id == id && $0["attempt_id"] == session["attempt_id"] && $0["role"] == session["role"]
                    && $0["provider"] == session["provider"] && $0["status"] == session["status"]
            }
    }
    var live: Bool {
        currentOwner && session["status"] == "running" && session["generation_status"] == "running"
            && session["has_newer_generation"].recordedFalse
            && session.containsText("id", "task_id", "attempt_id", "role_generation_id", "provider", "role", "transcript_epoch")
            && session["launch"]["provider"] == session["provider"] && session["launch"]["cwd"].text.hasPrefix("/")
            && (session["launch"]["role"].isNull || session["launch"]["role"] == session["role"])
            && (session["launch"]["actor"].isNull || session["launch"]["actor"] == session["role"])
    }

    @MainActor func permitsWatchInput(in state: J, identity: DesktopIdentity?, store: MacSettings) -> Bool {
        session.acceptsTerminalInput && session["capture_state"] == "capturing"
            && terminalFolder(identity, store: store) != nil && state.terminalPermission(for: session) == nil && state.hiddenDeliveries(for: session) == 0
    }

    @MainActor func terminalFolder(_ identity: DesktopIdentity?, store: MacSettings) -> String? {
        let process = session["process_identity"]
        guard live, session.promptMatchesCurrentRun,
              [id, session.epoch, session["role_generation_id"].text].allSatisfy({ UUID(uuidString: $0) != nil }),
              (process["pid"].number ?? 0) > 0, (process["process_group_id"].number ?? 0) > 0,
              process.containsText("native_start_marker", "observed_started_at") else { return nil }
        guard session["provider"] == "agy" else { return session["launch"]["cwd"].text }
        // AGY starts in the service's per-session folder. Its launch cwd is the separate checkout.
        guard let key = identity?.instanceKey, let root = store.string(forKey: "root.\(key)"),
              root.hasPrefix("/"), desktopDigest(root) == key else { return nil }
        return URL(fileURLWithPath: root, isDirectory: true)
            .appendingPathComponent("run/agy", isDirectory: true).appendingPathComponent(id, isDirectory: true).path
    }

    var name: String {
        let owner = isSetup ? "Project setup" : task["title"].text
        let agent = session["role"].label.capitalized + " · " + WorkspaceTicket.providerName(session["provider"].text) + " " + session["launch"]["model"].text
        return [owner, agent, session["status"].label, String(id.prefix(8))].filter { !$0.isEmpty }.joined(separator: " · ")
    }
    var details: String {
        "\(project["display_name"].text) · \(name)\nSession \(id)\nGeneration \(session["role_generation_id"].text)\nAttempt \(session["attempt_id"].text)\nRun \(session.epoch)"
    }
}

// The fixture owns the wire request. Only its current setup can supply a visible destination.
extension J {
    func setupAgent(for request: J) -> AgentSession? {
        let session = row("active_sessions", request["session_id"].text)
        let setups = self["trip_setups"].items.filter { $0["setup_operation_id"] == session["setup_operation_id"] }
        guard request.containsText("id", "session_id", "task_id", "project_id", "attempt_id", "role_generation_id",
                                   "native_session_id", "actor", "provider", "tool_name"),
              request["revision"].revisionValid,
              self["permission_requests"].items.filter({ $0.id == request.id }) == [request],
              self["active_sessions"].items.filter({ $0.id == session.id }).count == 1,
              request.belongsTo(session), request["native_session_id"] == session["native_session_id"],
              request["actor"] == session["role"], request["provider"] == session["provider"],
              request["role"].isNull || request["role"] == session["role"],
              session["setup_operation_id"].present, setups.count == 1, let setup = setups.first,
              setup["fixture_project_id"] == request["project_id"], setup["validation_task_id"] == request["task_id"],
              setup["fixture_project_id"] != setup["project_id"],
              self["projects"].items.filter({ $0["id"] == setup["project_id"] }).count == 1,
              ["cwd", "workdir"].allSatisfy({ request["input"].fields[$0] == nil ||
                  request["input"][$0] == session["launch"]["cwd"] }) else { return nil }
        let members = setup["sessions"].items.filter { $0.id == session.id }
        guard members.count == 1, let member = members.first,
              member["generation"].isNull || member["generation"] == session["generation"],
              member["has_native_session"] != false,
              self["trip_setups"].items.filter({ setup in
                  setup["sessions"].items.contains { $0.id == session.id }
              }).count == 1 else { return nil }
        let project = row("projects", setup["project_id"].text)
        let agent = AgentSession(session: session, task: .null, setup: setup, project: project,
                                 currentSetup: matchesTripSetup(session["setup_operation_id"], for: project))
        guard agent.live, !project["archived"].flag,
              !setup["state"].oneOf("aborted", "superseded") else { return nil }
        if !session["runtime_admission_id"].isNull {
            guard let owner = agent.runtimeOwner,
                  owner.fields["task_id"] == J.null || (owner["task_id"].present &&
                      row("tasks", agent.ownerTaskID)["project_id"] == project["id"]) else { return nil }
        }
        return agent
    }

    func setupRequest(for session: J) -> J? {
        let pending = self["permission_requests"].items.filter {
            $0["session_id"] == session["id"] && ($0["actionable"].flag || $0.permissionDeliveryPending)
        }
        guard pending.count == 1, let request = pending.first,
              setupAgent(for: request)?.session == session else { return nil }
        return request
    }

    func terminalPermission(for session: J) -> J? {
        self["permission_requests"].items.first {
            $0.belongsTo(session) && ($0["actionable"].flag || $0.permissionDeliveryPending)
        }
    }
}

@MainActor
struct SessionScope {
    let model: DesktopModel
    let state: J
    let projectID: String
    let taskID: String
    let sessionID: String
    let target: J
    let identity: DesktopIdentity?
    private let route: DesktopBinding
    private let tab: Int?
    private let preparationID: ObjectIdentifier?

    init(_ model: DesktopModel) {
        route = model.preparationRoute
        tab = model.sessionTab
        preparationID = model.preparation.map(ObjectIdentifier.init)
        self.model = model
        state = model.state
        projectID = model.projectID
        taskID = model.taskID
        sessionID = model.sessionID
        target = model.target
        identity = model.identity
    }

    var current: Bool {
        guard model.showsSessionWorkspace, model.preparationRoute == route,
              !model.readOnly, let identity, model.identity == identity, !state.isNull,
              state["incarnation"].text == identity.incarnation,
              state["revision"] == model.state["revision"] else { return false }
        if route.page == .sessions { return true }
        return route.page == .inbox && !taskID.isEmpty && model.queueWatchTaskID == taskID
            && !projectID.isEmpty && state.row("tasks", taskID)["project_id"].text == projectID
            && sessionID.isEmpty && target.isNull && model.requestedWatch == nil
    }

    func watchBinding(for agent: AgentSession) -> WatchBinding? {
        guard current, !model.watchInvalidated, model.sessionTab == nil || model.sessionTab == 0,
              target["kind"] != "permission_request", !sessionID.isEmpty || !taskID.isEmpty,
              sessionID.isEmpty || sessionID == agent.id, agent.live, includes(agent),
              route.page == .sessions || !agent.isSetup,
              let run = WatchBinding(identity: identity, directory: model.managedDataDirectory, session: agent.session),
              model.requestedWatch == nil || model.requestedWatch == run else { return nil }
        return run
    }

    var liveAgents: [AgentSession] {
        guard !taskID.isEmpty || !sessionID.isEmpty else { return [] }
        return state["active_sessions"].items.compactMap { row -> AgentSession? in
            guard row["status"] == "running", sessionID.isEmpty || sessionID == row.id else { return nil }
            if route.page == .inbox && (row["task_id"].text != taskID || !row["setup_operation_id"].isNull) { return nil }
            let candidate = agent(row)
            return candidate.live && includes(candidate) ? candidate : nil
        }.sorted { lhs, rhs in
            let left = RunRole.tripOrder.firstIndex(of: lhs.session.roleKey) ?? 99
            let right = RunRole.tripOrder.firstIndex(of: rhs.session.roleKey) ?? 99
            return left == right ? lhs.id < rhs.id : left < right
        }
    }

    func setupDecision(_ request: J, decision: String? = nil) -> Bool {
        guard model.preparationRoute == route, model.sessionTab == tab, let agent = state.setupAgent(for: request),
              state.setupRequest(for: agent.session) == request,
              model.identity == identity, identity != nil, state["incarnation"].text == identity?.incarnation,
              !model.readOnly, model.terminalOwner.isEmpty,
              model.state == state, model.pending == nil, agent.session["input_control"].isNull,
              request["state"] == "pending", request["actionable"].flag, request["native_resolution"].isNull,
              request["delivery_state"] == "not_reserved", let deadline = request["deadline_at"].timestampDate,
              deadline > Date() else { return false }
        if let decision {
            guard decision == "deny" || (decision == "approve_once" && permissionCommand(request) != nil &&
                !["input", "requested_access", "reason", "command_display"].contains {
                    sensitivePermissionText(permissionFields(request[$0]))
                }) else { return false }
        }
        if route.page == .sessions && current {
            return includes(project: agent.project.id, task: agent.ownerTaskID) &&
                (sessionID.isEmpty || sessionID == agent.id) &&
                (target["kind"] != "permission_request" || (target["request_id"] == request["id"] && state.resolves(target)))
        }
        guard let run = model.preparation, ObjectIdentifier(run) == preparationID,
              run.selected(model), !run.blocked, run.projectID == agent.project.id,
              run.liveSession(model) == agent.session else { return false }
        return model.page == .projects && run.projectSetup || model.page == .inbox || model.page == .tickets
    }

    func includes(project: String, task: String) -> Bool {
        (projectID.isEmpty || projectID == project) && (taskID.isEmpty || taskID == task)
    }

    func includes(_ agent: AgentSession) -> Bool {
        if target["kind"] == "session" && target["session_id"].text == agent.id {
            return target.belongsTo(agent.session) && target["project_id"].text == agent.project.id
                && includes(project: agent.project.id, task: agent.session["task_id"].text)
        }
        return includes(project: agent.project.id, task: agent.ownerTaskID)
    }

    func selectAgent(_ id: String) {
        guard current, !model.busy, model.confirmation == nil else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        guard id != sessionID else { return }
        if !id.isEmpty {
            guard let row = state["active_sessions"].items.first(where: { $0.id == id }) else {
                model.showError("This session is no longer available. Refresh and choose it again.")
                return
            }
            let selection = agent(row)
            if !selection.project.isNull && (selection.isSetup || !selection.task.isNull) {
                open(.sessions, project: selection.project.id, task: selection.ownerTaskID, session: id)
                return
            }
        }
        guard model.canDiscardEdits() else { return }
        model.sessionID = id
    }

    func agent(_ session: J) -> AgentSession {
        let task = state["tasks"].items.first { $0["id"] == session["task_id"] } ?? .null
        let setups = state["trip_setups"].items.filter {
            !$0["setup_operation_id"].isNull && $0["setup_operation_id"] == session["setup_operation_id"]
        }
        let setup = setups.count == 1 ? setups[0] : J.null
        let owner = setup.isNull ? task["project_id"] : setup["project_id"]
        let project = state["projects"].items.first { $0["id"] == owner } ?? .null
        return AgentSession(session: session, task: task, setup: setup, project: project,
                            currentSetup: state.matchesTripSetup(session["setup_operation_id"], for: project))
    }

    @discardableResult
    func open(_ page: DesktopPage, project: String, task: String = "", session: String = "") -> Bool {
        guard current, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil, !model.ticketHasEdits,
              project.isEmpty || state["projects"].items.contains(where: { $0.id == project }),
              task.isEmpty || state["tasks"].items.contains(where: { $0.id == task && $0["project_id"].text == project })
        else { model.showError(DesktopError.stale.localizedDescription); return false }
        let active = state["active_sessions"].items.first { $0.id == session } ?? .null
        let setup = agent(active)
        if page == .sessions && setup.isSetup && active["status"] == "running" {
            guard setup.live, setup.project.id == project, setup.ownerTaskID == task else { return false }
        }
        if page == .sessions && (session.isEmpty ||
            (active["status"] == "running" && (setup.isSetup || active["task_id"].text == task))) {
            if project == projectID && task == taskID && session == sessionID && target.isNull && !model.canDiscardEdits() {
                return false
            }
            model.openOverview(page, revision: state["revision"].text, project: project, task: task, session: session)
            return model.page == page && model.projectID == project && model.taskID == task
                && model.sessionID == session && model.target.isNull
        }
        if page == model.page && target.isNull && !model.canDiscardEdits() { return false }
        model.navigate(page)
        guard model.page == page, model.target.isNull else { return false }
        model.projectID = project
        model.taskID = task
        model.sessionID = session
        return true
    }

    func submit(_ path: String, _ input: J, _ title: String, _ detail: String,
                operationID: String = UUID().uuidString, pane: PermissionPane? = nil, onSuccess: ((J) -> Void)? = nil,
                receipt: @escaping (J) -> String?) {
        let inline = path == "/api/command" && input["kind"] == "decide_permission" &&
            setupDecision(state.row("permission_requests", input["request_id"].text), decision: input["decision"].text)
        guard (route.page == .sessions && current || inline || pane?.current == true && current), state == model.state else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var body = input
        let id = J.string(operationID)
        if body["kind"] == "workflow" {
            body["command"]["operation_id"] = id
        } else if body["kind"] != "snapshot_freeze" {
            body["operation_id"] = id
        }
        model.submit(path, body: body, confirm: title, detail: detail, pane: pane, validate: { reply in
            receipt(reply["result"]) != nil
        }) { reply in
            let result = reply["result"]
            if let message = receipt(result) {
                onSuccess?(result)
                model.showError(message)
            } else {
                model.showError("The reply did not confirm this action. Refresh and inspect the same item before trying again.")
            }
        }
    }

    func command(_ input: J, _ title: String, _ detail: String, entity: String, id: String,
                 pane: PermissionPane? = nil, onSuccess: ((J) -> Void)? = nil, receipt: @escaping (J) -> String?) {
        submit("/api/command", input, title, detail, pane: pane, onSuccess: onSuccess) { result in
            guard result["entity_kind"].text == entity, result["entity_id"].text == id else { return nil }
            return receipt(result)
        }
    }
}

@MainActor
extension DesktopModel {
    func preparationWatch(_ row: J, projectID: String) -> WatchBinding? {
        let agent = SessionScope(self).agent(row)
        guard agent.project.id == projectID, agent.live else { return nil }
        return WatchBinding(identity: identity, directory: managedDataDirectory, session: row)
    }
}

@MainActor
struct SessionsView: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        SessionBrowser(model: model, scope: SessionScope(model))
            .id(model.state["incarnation"].text)
    }
}

@MainActor
private struct SessionBrowser: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let scope: SessionScope
    private var inbox: Bool { model.sessionTab == 2 }
    @State private var search = ""
    @State private var otherRun = ""
    @State private var toolbarWidth: CGFloat = 0

    private var agents: [AgentSession] {
        scope.state["active_sessions"].items.map { scope.agent($0) }.filter { scope.includes($0) }
    }

    private var requests: [J] {
        scope.state["permission_requests"].items.filter { request in
            let owner = scope.state.setupAgent(for: request)
            if !scope.state.row("active_sessions", request["session_id"].text)["setup_operation_id"].isNull && owner == nil {
                return false
            }
            guard scope.includes(project: owner?.project.id ?? request["project_id"].text,
                                 task: owner?.ownerTaskID ?? request["task_id"].text),
                  scope.sessionID.isEmpty || request["session_id"].text == scope.sessionID else { return false }
            let target = scope.target
            return target["kind"] != "permission_request" || (request["id"] == target["request_id"]
                && (!request["actionable"].flag || request["revision"] == target["request_revision"])
                && request["attempt_id"] == target["attempt_id"]
                && request["session_id"] == target["session_id"] && request["task_id"] == target["task_id"]
                && request["project_id"] == target["project_id"])
        }
    }

    @ViewBuilder private func receipts(_ rows: [J], focused: Bool) -> some View {
        let answered = rows.filter { !$0["actionable"].flag }
        let latest = scope.sessionID.isEmpty ? nil : answered.first?.id
        let visible = answered.filter { focused || $0.permissionDeliveryPending || $0.id == latest }
        ForEach(visible, id: \.id) { request in
            PermissionCard(scope: scope, request: request, openedSession: inbox || focused || scope.sessionID.isEmpty ? { scope.model.sessionTab = 1 } : nil)
        }
    }

    private var checks: [J] {
        guard scope.sessionID.isEmpty, scope.target.isNull else { return [] }
        let attempts = scope.state["tasks"].items.filter {
            scope.includes(project: $0["project_id"].text, task: $0.id)
        }.map { $0["active_attempt"].id }
        return scope.state["trip_task_verification"].items.filter {
            $0.containsText("attempt_id", "check_id") && attempts.contains($0["attempt_id"].text)
                && $0["authorization"]["source"] == "service_check"
        }
    }

    private func tabButton(_ title: String, _ index: Int, selected: Int) -> some View {
        Button {
            guard scope.current, !model.busy, model.confirmation == nil, model.terminalOwner.isEmpty,
                  model.canDiscardEdits(), scope.current else { return }
            if index == 0, !scope.sessionID.isEmpty {
                guard let agent = scope.liveAgents.first else { return }
                watchSelection(agent)
                return
            }
            scope.model.sessionTab = index
        } label: {
            Text(verbatim: title).fontWeight(.semibold)
                .foregroundColor(index == selected ? studio.colors.accent : studio.muted)
                .padding(.horizontal, studio.rowGap).frame(minHeight: studio.row)
                .overlay(alignment: .bottom) {
                    if index == selected { Rectangle().fill(studio.colors.accent).frame(height: 3) }
                }.contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(index == selected ? .isSelected : [])
    }

    private var terminalRequests: [AgentSession] {
        let pending = requests.filter { $0["actionable"].flag || $0.permissionDeliveryPending }
        return agents.filter { agent in
            guard agent.live, agent.session.promptTitle != nil,
                  scope.sessionID.isEmpty || agent.id == scope.sessionID else { return false }
            return !pending.contains { $0.belongsTo(agent.session) }
        }
    }

    private func openPrompt(_ agent: AgentSession) {
        guard scope.current, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil,
              model.canDiscardEdits(), scope.current,
              terminalRequests.contains(where: { $0.session == agent.session }) else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        scope.selectAgent(agent.id)
        guard scope.model.sessionID == agent.id, scope.model.page == .sessions else { return }
        if agent.session.acceptsTerminalInput {
            watchSelection(agent)
        } else {
            model.sessionTab = 1
        }
    }

    private func watchSelection(_ agent: AgentSession) {
        let selected = SessionScope(model)
        guard selected.current, model.page == .sessions, selected.identity == scope.identity,
              selected.includes(agent), selected.sessionID == agent.id, !model.watchInvalidated,
              selected.state.row("active_sessions", agent.id) == agent.session,
              let run = model.preparationWatch(agent.session, projectID: agent.project.id),
              model.requestedWatch == nil || model.requestedWatch == run,
              model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil else {
            model.showError("This session changed or can’t be verified. Choose Check again before opening Watch.")
            return
        }
        model.requestedWatch = run
        model.sessionTab = 0
    }

    private func watch(_ agent: AgentSession, run: WatchBinding) {
        guard scope.current, scope.includes(agent), scope.sessionID.isEmpty, scope.target.isNull,
              !model.watchInvalidated, model.requestedWatch == nil, model.terminalOwner.isEmpty,
              model.preparationWatch(model.state.row("active_sessions", agent.id), projectID: agent.project.id) == run
        else { model.showError(DesktopError.stale.localizedDescription); return }
        let session = agent.isSetup ? agent.id : ""
        guard scope.open(.sessions, project: agent.project.id, task: agent.ownerTaskID, session: session) else { return }
        guard model.identity == scope.identity, model.state["revision"] == scope.state["revision"],
              !model.watchInvalidated, model.terminalOwner.isEmpty, model.confirmation == nil, !model.busy,
              model.preparationWatch(model.state.row("active_sessions", agent.id), projectID: agent.project.id) == run
        else { model.showError(DesktopError.stale.localizedDescription); return }
        if agent.isSetup { model.requestedWatch = run }
        model.sessionTab = 0
    }

    private func searchHistory(_ selected: AgentSession?) {
        if let selected, !selected.project.isNull, !selected.task.isNull, !selected.isSetup {
            guard scope.open(.history, project: selected.project.id, task: selected.task.id, session: selected.id) else { return }
        } else {
            scope.model.navigate(.history)
        }
        if scope.model.page == .history { scope.model.historySection = .search }
    }

    private func openRequestedWatch() {
        guard model.sessionTab == nil || model.sessionTab == 0,
              let requested = scope.model.requestedWatch, scope.current, scope.target.isNull,
              requested.sessionID == scope.sessionID else { return }
        let session = scope.state.row("active_sessions", requested.sessionID)
        guard scope.model.preparationWatch(session, projectID: scope.agent(session).project.id) == requested else {
            scope.model.showError("The session changed. Review its current status before opening the terminal.")
            return
        }
        scope.model.sessionTab = 0
    }

    private func sessionActions(_ selected: AgentSession?, focused: Bool) -> some View {
        HStack(spacing: studio.rowGap) {
            if !scope.projectID.isEmpty || !scope.taskID.isEmpty || !scope.sessionID.isEmpty {
                Button("All sessions") {
                    if scope.open(.sessions, project: "") { model.sessionTab = focused || inbox ? 2 : 1 }
                }.desktopAction(.navigation).disabled(!model.terminalOwner.isEmpty)
                    .help("Show all projects, agents and approvals")
            }
            Button(model.refreshing ? "Checking…" : "Check again") { model.refresh() }
                .desktopAction(.secondary).disabled(model.refreshing)
                .help("Refresh session and permission status without sending a response")
            Button { searchHistory(selected) } label: { Label("Search history", systemImage: "clock.arrow.circlepath") }
                .desktopAction(.navigation).disabled(!model.terminalOwner.isEmpty)
        }
    }

    var body: some View {
        let selected = agents.first { $0.id == scope.sessionID }
        let focused = scope.target["kind"] == "permission_request"
        let running = scope.liveAgents.filter { model.preparationWatch($0.session, projectID: $0.project.id) != nil }
        let changedWatch = model.requestedWatch.map { requested in
            guard running.count == 1, let agent = running.first else { return true }
            return model.preparationWatch(agent.session, projectID: agent.project.id) != requested
        } ?? false
        let preferWatch = model.sessionTab.map { $0 == 0 } ?? (scope.target.isNull && scope.sessionID.isEmpty)
        let tab = focused || inbox ? 2 : preferWatch && (!running.isEmpty || model.sessionTab == 0) ? 0 : 1
        let watching = tab == 0
        let stacked = toolbarWidth < 52 * studio.bodySize
        let waiting = requests.filter {
            $0["actionable"].flag && ($0["deadline_at"].timestampDate ?? .distantPast) > Date()
        }.count + checks.filter(\.pendingServiceCheck).count + terminalRequests.count
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: studio.rowGap) {
                if focused {
                    Label("Permission request", systemImage: "lock.shield").font(.headline)
                    Button("Needs you") {
                        scope.model.navigate(.sessions)
                        if scope.model.target.isNull { scope.model.sessionTab = 2 }
                    }.desktopAction(.navigation)
                } else {
                    HStack(spacing: 4) {
                        if !running.isEmpty || watching { tabButton("Watch", 0, selected: tab) }
                        tabButton("Sessions", 1, selected: tab)
                        tabButton(waiting > 0 ? "Needs you (\(waiting))" : "Needs you", 2, selected: tab)
                    }
                    .disabled(!model.terminalOwner.isEmpty)
                }
                Spacer()
                if !stacked { sessionActions(selected, focused: focused) }
            }.fixedSize(horizontal: false, vertical: true)
                .background(GeometryReader { bounds in
                    Color.clear.onAppear { toolbarWidth = bounds.size.width }
                        .onChange(of: bounds.size.width) { toolbarWidth = $0 }
                })
            if stacked { sessionActions(selected, focused: focused) }
            Rectangle().fill(studio.border).frame(height: 1)
            if !focused, !inbox, running.isEmpty, scope.sessionID.isEmpty, scope.target.isNull,
               model.task["attention"] == "paused", !model.watchInvalidated,
               model.task["project_id"] == model.project["id"], !scope.state.agentCheckTaskIDs.contains(scope.taskID) {
                HStack(spacing: studio.gap) {
                    Text(verbatim: model.task["title"].text).font(studio.title)
                        .lineLimit(2).help(model.task["title"].text).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 0)
                    LiveTaskControls(scope: scope, context: DecisionContext(model, page: .sessions))
                }
            }
            if watching && (running.isEmpty || !scope.current || changedWatch || model.watchInvalidated) {
                StudioBadge("Watch unavailable", .pending)
                Text("This session changed or ended. Choose Check again to see the latest status.")
                Button("Choose a session") {
                    guard scope.current, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil,
                          model.canDiscardEdits(), scope.current else { return }
                    model.sessionTab = 1
                    model.sessionID = ""
                    model.requestedWatch = nil
                }.desktopAction(.secondary).disabled(!model.terminalOwner.isEmpty)
                if let run = model.preparation, run.projectSetup {
                    Button("Return to setup") {
                        model.openOverview(.projects, revision: scope.state["revision"].text, project: run.projectID)
                    }.disabled(!model.terminalOwner.isEmpty)
                }
            } else if watching {
                WatchDeck(scope: scope, agents: running) { id in
                    guard scope.current, model.terminalOwner.isEmpty, !model.busy,
                          model.confirmation == nil, model.canDiscardEdits(), scope.current,
                          let agent = running.first(where: { $0.id == id }), scope.watchBinding(for: agent) != nil else { return }
                    scope.selectAgent(id)
                    if model.sessionID == id { model.sessionTab = 1 }
                }
            } else {
                if !focused {
                    HStack(spacing: studio.gap) {
                        Text(inbox ? "Needs you" : "Sessions").font(studio.title)
                        Spacer()
                        selection(selected)
                    }
                }
                sessionContent(selected, focused: focused)
            }
        }
        .padding(studio.inset)
        .onAppear(perform: openRequestedWatch)
        .onChange(of: scope.model.requestedWatch) { _ in openRequestedWatch() }
        .onChange(of: scope.target) { target in
            if target["kind"] == "session" { scope.model.sessionTab = 1 }
        }
        .onChange(of: scope.sessionID) { _ in otherRun = "" }
    }

    private func sessionContent(_ selected: AgentSession?, focused: Bool) -> some View {
        let priorityReceipt = focused || (inbox && requests.contains(where: { $0.permissionDeliveryPending }))
        return ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                if scope.model.readOnly || scope.state.isNull {
                    Label("Session status unavailable", systemImage: "exclamationmark.triangle").font(.headline)
                    Text("Reconnect the service and choose Check again. Keep any edits here until it reconnects.")
                } else if !scope.target.isNull, let item = scope.state["attention"].items.first(where: { $0["target"] == scope.target }) {
                    Text(verbatim: item["title"].text).font(.headline).accessibilityAddTraits(.isHeader)
                    Text(verbatim: item["reason"].text).fixedSize(horizontal: false, vertical: true)
                }
                if focused || inbox {
                    if !focused {
                        Text("Review permissions, answer terminal questions and check delivery.")
                            .foregroundColor(studio.muted)
                    }
                    if priorityReceipt {
                        receipts(requests, focused: focused)
                    }
                    PermissionInbox(scope: scope, requests: requests, checks: checks, focused: focused,
                                    terminalRequests: terminalRequests, openPrompt: openPrompt) {
                        scope.model.sessionTab = 1
                    }
                } else if let selected {
                    SessionDetail(scope: scope, agent: selected, requests: requests) {
                        guard scope.current, model.terminalOwner.isEmpty, model.canDiscardEdits(), scope.current else { return }
                        watchSelection(selected)
                    }
                        .id([selected.id, selected.session.epoch, selected.session["role_generation_id"].text])
                } else if !scope.sessionID.isEmpty {
                    Text("This session is unavailable for this selection. Choose Check again or select another agent.")
                    if !scope.state["active_sessions"].items.contains(where: { $0.id == scope.sessionID }),
                       scope.target.isNull {
                        RecordedOutput(scope: scope, sessionID: scope.sessionID, latest: "", running: false, selected: $otherRun)
                            .id(scope.sessionID)
                    }
                } else {
                    sessionList
                }
                if !priorityReceipt {
                    receipts(requests, focused: false)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.bottom)
        }
        .id([scope.projectID, scope.taskID, scope.sessionID, scope.target["kind"].text,
             scope.target["request_id"].text, inbox ? "inbox" : "agent"])
    }

    @ViewBuilder private func selection(_ selected: AgentSession?) -> some View {
        HStack {
            Picker("Agent", selection: Binding(get: { scope.sessionID }, set: { scope.selectAgent($0) })) {
                Text("All agents").tag("")
                if selected == nil && !scope.sessionID.isEmpty {
                    Text(verbatim: scope.sessionID).tag(scope.sessionID)
                }
                ForEach(agents) { item in Text(verbatim: item.name).tag(item.id) }
            }.lineLimit(1)
            if !scope.sessionID.isEmpty {
                Button("All agents") { scope.selectAgent("") }.desktopAction(.navigation)
            }
        }
    }

    private var sessionList: some View {
        let filtered = agents.filter {
            search.isEmpty || [$0.name, $0.id, $0.watchRole, $0.project["display_name"].text]
                .joined(separator: " ").localizedCaseInsensitiveContains(search)
        }
        let decisions = Dictionary(grouping: scope.state["decisions"].items) { $0["subject"]["task_id"].text }
        let permissions = Dictionary(grouping: scope.state["permission_requests"].items) { $0["session_id"].text }
        let primary = scope.current ? QueueEntry.nextRequests(model.queueRequests, in: scope.state, identity: scope.identity) : [:]
        var nextRequests = [String: QueueEntry]()
        var progress = [String: QueueProgress]()
        for agent in filtered where !agent.isSetup && agent.currentTask && progress[agent.task.id] == nil {
            progress[agent.task.id] = QueueProgress(task: agent.task, decisions: decisions[agent.task.id] ?? [])
            if var request = primary[agent.task.id], request.ticket?.task == agent.task, request.project == agent.project {
                request.progress = progress[agent.task.id]
                nextRequests[agent.task.id] = request
            }
        }
        return VStack(alignment: .leading, spacing: studio.gap) {
            if scope.sessionID.isEmpty, scope.target.isNull, let ticket = model.selectedTask,
               !ticket.task["archived"].flag, !scope.state.agentCheckTaskIDs.contains(ticket.id) {
                Text(verbatim: ticket.task["title"].text).font(.headline).accessibilityAddTraits(.isHeader)
                TaskOwner(context: DecisionContext(model, page: .sessions))
            }
            Text("Follow an agent, read saved output or respond to a request.").foregroundColor(studio.muted)
            TextField("Filter by agent, task, project or session", text: $search).desktopFind()
                .textFieldStyle(.roundedBorder)
            if search.isEmpty, !scope.model.task["active_attempt"].id.isEmpty {
                RunTimeline(state: scope.state, task: scope.model.task, selectedSessionID: "", onSelect: scope.selectAgent)
            }
            ForEach([true, false], id: \.self) { active in
                let rows = filtered.filter {
                    ["running", "launch_reserved", "interrupt_requested", "recovery_required"].contains($0.session["status"].text) == active
                }
                VStack(alignment: .leading, spacing: studio.gap) {
                    HStack {
                        Text(active ? "Current sessions" : "Earlier sessions").font(.headline)
                        Text("\(rows.count)").foregroundColor(.secondary)
                    }
                    if rows.isEmpty {
                        Text(search.isEmpty
                            ? (active ? "No sessions are active here. Open a task to review its next step." : "No earlier sessions in this selection.")
                            : "No matches. Clear the filter or choose All sessions.").foregroundColor(.secondary)
                    }
                    ForEach(rows) { item in
                        Divider()
                        HStack(spacing: studio.gap) {
                            Button { scope.selectAgent(item.id) } label: {
                                sessionRow(item, active: active, progress: progress[item.task.id],
                                           next: nextRequests[item.task.id], permissions: permissions[item.id] ?? [])
                            }.buttonStyle(.plain)
                            if item.live, let run = model.preparationWatch(item.session, projectID: item.project.id) {
                                Button("Watch") { watch(item, run: run) }
                                    .desktopAction(.secondary)
                                    .accessibilityLabel(Text(verbatim: "Watch " + item.name))
                                    .accessibilityHint(Text(item.isSetup ? "Watch this setup session" : "Watch all live agents on this task"))
                                    .help(item.isSetup ? "Watch this setup session" : "Watch all live agents on this task")
                                    .disabled(!model.terminalOwner.isEmpty || model.busy || model.confirmation != nil)
                            }
                        }
                    }
                }.studioCard()
            }
            HStack {
                Button("Task settings") { scope.model.navigate(.tickets) }.desktopAction(.navigation)
                Button("Project settings") { scope.model.navigate(.projects) }.desktopAction(.navigation)
            }
        }
    }

    private func sessionRow(_ item: AgentSession, active: Bool, progress: QueueProgress?,
                            next: QueueEntry?, permissions: [J]) -> some View {
        let title = item.isSetup ? "Project setup" : item.task["title"].text
        let current = active && !item.isSetup && item.currentTask && item.session["attempt_id"].present &&
            item.session["has_newer_generation"].recordedFalse
        let requests = permissions.filter {
            $0.belongsTo(item.session) && ($0["actionable"].flag || $0.permissionDeliveryPending)
        }
        return HStack(spacing: studio.gap) {
            let role = item.session.roleKey
            Image(systemName: RunRole.symbol(role)).foregroundColor(studio.colors.accent)
                .frame(width: studio.row, height: studio.row)
                .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: title.isEmpty ? "Task unavailable" : title).font(studio.body.bold())
                Text(verbatim: item.watchRole + " · " + item.providerName + " · " + item.session["launch"]["model"].text)
                Text(verbatim: item.project["display_name"].text)
                    .font(studio.secondary).foregroundColor(studio.muted)
                if current, let progress {
                    Text(verbatim: progress.lastStep).font(studio.secondary)
                } else {
                    let updated = item.session["updated_at"].timestampDate.map { $0.formatted() } ?? "Time unavailable"
                    Text(verbatim: (item.isSetup ? "Setup session · " : "Session updated · ") + updated).font(studio.secondary)
                }
                if current, let next {
                    PermissionDeadline(deadline: next.deadline) { now in
                        let step = next.step(at: now)
                        Text(verbatim: ["Task · Next · " + step.owner.rawValue, step.reason, step.next]
                            .compactMap { $0 }.joined(separator: " · ")).font(studio.secondary)
                    }
                }
                if item.live, !requests.isEmpty {
                    if requests.contains(where: { !$0["actionable"].flag || $0["delivery_state"] != "not_reserved" }) {
                        Text("Delivery unconfirmed · Don’t answer again").foregroundColor(studio.colors.warning)
                    } else if !current || next?.item["target"]["kind"] != "permission_request" ||
                                next?.item["target"]["session_id"] != item.session["id"] {
                        let deadlines = requests.compactMap { $0["deadline_at"].timestampDate }
                        let deadline = deadlines.count == requests.count ? deadlines.min() : nil
                        PermissionDeadline(deadline: deadline) { now in
                            if let deadline, deadline > now {
                                Text("Needs you · Review request").foregroundColor(studio.colors.warning)
                            } else {
                                Text("Check permission status before answering").foregroundColor(studio.colors.warning)
                            }
                        }
                    }
                } else if item.live, let prompt = item.session.promptTitle {
                    Text(verbatim: "Needs you · " + prompt).foregroundColor(studio.colors.warning)
                } else if current, next == nil, let progress {
                    let owner = progress.ownerWithoutRequest(for: item.task)
                    Text(verbatim: ["Next · " + owner.rawValue, progress.reason, progress.next]
                        .compactMap { $0 }.joined(separator: " · ")).font(studio.secondary)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            Spacer()
            StudioBadge(item.live ? "Live" : item.session["status"].label.capitalized,
                        item.live ? .success : active ? .pending : .neutral)
            Image(systemName: "chevron.right").foregroundColor(studio.muted)
        }.frame(minHeight: studio.row)
        .contentShape(Rectangle())
    }
}

@MainActor
private final class WatchConnections: ObservableObject {
    @Published private(set) var items: [String: WatchTerminal] = [:]

    func update(_ runs: [WatchBinding], model: DesktopModel) {
        var next: [String: WatchTerminal] = [:]
        for run in runs {
            if let active = items[run.sessionID], active.run == run, active.currentRun {
                next[run.sessionID] = active
            } else {
                let terminal = WatchTerminal(run, model: model, keyboardProblem: Self.keyboardProblem)
                next[run.sessionID] = terminal
            }
        }
        for (id, terminal) in items where next[id] !== terminal { terminal.stop(removingView: true) }
        for (id, terminal) in next where items[id] !== terminal { terminal.start() }
        items = next
    }

    private static func keyboardProblem(_ run: WatchBinding, _ model: DesktopModel) async -> String? {
        let scope = SessionScope(model)
        let session = scope.state.row("active_sessions", run.sessionID)
        let agent = scope.agent(session)
        guard scope.watchBinding(for: agent) == run, agent.terminalFolder(scope.identity, store: model.preferences.store) != nil else {
            return "Can’t verify this session or its folder. Check again before typing."
        }
        guard scope.state.terminalPermission(for: session) == nil, scope.state.hiddenDeliveries(for: session) == 0 else {
            return "Review the pending request first."
        }
        if session["provider"] == "agy" {
            let path = "/api/providers/agy/sessions/\(desktopSegment(run.sessionID))/\(desktopSegment(run.epoch))/startup"
            guard let reply = try? await model.read(path), scope.current,
                  let stage = AGYStartup(rawValue: reply["stage"].text) else { return AGYStartup.unavailable.guidance }
            if !stage.canAttach { return stage.guidance }
        }
        return nil
    }
}

@MainActor
struct WatchDeck: View {
    @Environment(\.studio) private var studio
    @ObservedObject private var model: DesktopModel
    private let scope: SessionScope
    private let agents: [AgentSession]
    private let details: (String) -> Void
    @StateObject private var connections = WatchConnections()
    @State private var expanded: WatchBinding?
    @State private var oneColumn = false
    @State private var headerHeight: CGFloat = 0
    @MacSetting("terminal.fontSize") private var fontSize: Int?

    init(scope: SessionScope, agents: [AgentSession], details: @escaping (String) -> Void) {
        self.model = scope.model
        self.scope = scope
        self.agents = agents
        self.details = details
    }

    private var queue: Bool { model.page == .inbox }
    private var taskSessions: [J] {
        guard agents.contains(where: { !$0.isSetup && $0.currentTask && $0.task.id == scope.taskID }) else { return [] }
        return DecisionContext(model, page: model.page).sessions.filter { $0["setup_operation_id"].isNull }
    }

    var body: some View {
        let runs = agents.compactMap { scope.watchBinding(for: $0) }
        let current = expanded.flatMap { run in runs.contains(run) ? run.sessionID : nil }
        let visible = agents.filter { agent in
            (current == nil || agent.id == current) && runs.contains { $0.sessionID == agent.id }
        }
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if !queue && !scope.taskID.isEmpty && scope.taskID == model.task.id &&
                agents.contains(where: { !$0.isSetup && $0.currentTask && $0.ownerTaskID == scope.taskID }) {
                TargetReviewEntry(model: model, task: model.task)
            }
            grid(visible, expandedID: current)
            statusBar(count: runs.count)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear { connections.update(runs, model: model) }
        .onChange(of: runs) { newValue in
            if let expanded, !newValue.contains(expanded) || (agents.count == 1 && agents.first?.isSetup == true) {
                self.expanded = nil
            }
            connections.update(newValue, model: model)
        }
        .onChange(of: model.preparationRoute) { _ in
            expanded = nil
            connections.update(runs, model: model)
        }
        .onDisappear { connections.update([], model: model) }
    }

    private func grid(_ visible: [AgentSession], expandedID: String?) -> some View {
        GeometryReader { geometry in
            let width = geometry.size.width
            let font = WatchFont(studio: studio, size: fontSize)
            let twoColumns = !oneColumn && visible.count > 1 && width >= 720 * studio.textScale + studio.gap
            let column = GridItem(.flexible(minimum: 0), spacing: studio.gap, alignment: .top)
            let paneWidth = twoColumns ? (width - studio.gap) / 2 : width
            let rows = CGFloat(max(1, twoColumns ? (visible.count + 1) / 2 : visible.count))
            let minimum = studio.metrics.terminalHeaderHeight * studio.textScale + 2 * studio.row + 10 * font.lineHeight + 16
            let heading = expandedID == nil ? headerHeight + studio.gap : 0
            let available = geometry.size.height - heading - (rows - 1) * studio.gap
            let height = max(minimum, floor(available / rows))
            ScrollViewReader { page in
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if expandedID == nil {
                            header(width: width)
                                .background(GeometryReader { bounds in
                                    Color.clear.onAppear { headerHeight = bounds.size.height }
                                        .onChange(of: bounds.size.height) { headerHeight = $0 }
                                })
                        }
                        if visible.isEmpty {
                            Text("No live terminal is available. Open Sessions to check the agents and saved output.")
                                .foregroundColor(studio.muted)
                        }
                        LazyVGrid(columns: twoColumns ? [column, column] : [column], spacing: studio.gap) {
                            ForEach(visible) { agent in
                                pane(agent, width: paneWidth, height: height, font: font) {
                                    page.scrollTo("permission-" + agent.id)
                                }.id(agent.id)
                            }
                        }
                    }
                }
                .onChange(of: expandedID) { [expandedID] id in
                    if let id { page.scrollTo(id, anchor: .top) }
                    else if let expandedID, visible.contains(where: { $0.id == expandedID }) {
                        page.scrollTo(expandedID, anchor: .center)
                    }
                }
            }
        }
    }

    private func header(width: CGFloat) -> some View {
        let tasks: [WorkspaceTicket] = queue ? [] : model.workspaceIndex.tickets.filter {
            (scope.projectID.isEmpty || $0.project.id == scope.projectID) && $0.liveCount > 0
        }
        let task = model.task
        let context = DecisionContext(model, page: model.page)
        let sessions = taskSessions
        let narrow = width < 56 * studio.bodySize
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            if !queue {
                HStack(spacing: studio.gap) {
                    Text(verbatim: model.project["display_name"].text)
                    if let ticket = model.selectedTask {
                        Text(verbatim: ticket.workflow + " · " + ticket.status)
                    }
                }.font(studio.secondary).foregroundColor(studio.muted)
                Text(verbatim: task.isNull ? "Live setup" : task["title"].text)
                    .font(studio.title).fixedSize(horizontal: false, vertical: true)
                    .accessibilityAddTraits(.isHeader)
            }
            if agents.count == 1, let agent = agents.first, agent.isSetup {
                SetupWatchGuide(scope: scope, agent: agent)
                    .id([agent.id, agent.session.epoch, agent.session["role_generation_id"].text])
            }
            HStack(spacing: studio.gap) {
                LiveElapsed(sessions: sessions.isEmpty ? agents.map(\.session) : sessions)
                    .font(studio.secondary).foregroundColor(studio.muted)
                if !sessions.isEmpty, !scope.state.agentCheckTaskIDs.contains(scope.taskID) {
                    LiveTaskControls(scope: scope, context: context)
                }
                Spacer(minLength: 0)
                if !narrow { controls(tasks, task: task) }
                layoutMenu
            }
            if narrow { controls(tasks, task: task) }
            if !sessions.isEmpty { LiveStages(context: context) }
        }
    }

    private var layoutMenu: some View {
        Menu {
            Picker("Columns", selection: $oneColumn) {
                Text("Automatic").tag(false)
                Text("One column").tag(true)
            }.pickerStyle(.inline)
            Divider()
            Picker("Terminal font size", selection: $fontSize) {
                Text("Use density").tag(Int?.none)
                ForEach([10, 11, 12, 13, 14, 16, 18, 20, 24], id: \.self) { size in
                    Text("\(size) pt").tag(Optional(size))
                }
            }
        } label: {
            Label(oneColumn ? "One column" : "Automatic", systemImage: "rectangle.split.2x1")
        }
        .fixedSize().accessibilityLabel("Terminal layout")
        .accessibilityValue(Text(oneColumn ? "One column" : "Automatic"))
        .help("Choose one column or let Watch fit one or two columns to the available width.")
    }

    private func statusBar(count: Int) -> some View {
        let owner = connections.items.values.first { $0.ownsKeyboard }
        let keyboard = agents.first { $0.id == owner?.run.sessionID }
        let branch = scope.state.workspacePlan(for: model.task)["task_branch"]
        let branchLabel = !taskSessions.isEmpty && branch.validTaskBranch ? "Branch · " + branch.text : "Branch unavailable"
        let countLabel = count == 1 ? "1 session" : "\(count) sessions"
        let other = agents.filter { !$0.session["input_control"].isNull }.map(\.watchRole)
        let status = other.isEmpty ? "Keyboard · None here" : "Keyboard in use · " + other.joined(separator: ", ")
        return HStack(spacing: studio.gap) {
            Text(verbatim: countLabel).fixedSize()
            Text(verbatim: branchLabel).lineLimit(1).truncationMode(.middle).help(branchLabel)
            Spacer(minLength: 0)
            if let owner {
                FinishTyping(terminal: owner, agent: keyboard)
            } else {
                Text(verbatim: status).lineLimit(2).help(status)
            }
        }
        .font(studio.secondary).foregroundColor(studio.muted)
        .padding(.horizontal, studio.rowGap).frame(minHeight: studio.row)
        .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    private func controls(_ tasks: [WorkspaceTicket], task: J) -> some View {
        let taskAgents = agents.filter { $0.currentTask && !$0.isSetup && $0.task.id == task.id }
        return HStack(spacing: studio.gap) {
            if let current = taskAgents.first(where: { $0.session["role"] == "implementer" }) ?? taskAgents.first {
                Button("Progress") { details(current.id) }
                    .desktopAction(.navigation)
                    .help("Review the automatic summary, save a note or open file checkpoint controls in Details.")
            }
            if queue {
                Button("Sessions") {
                    if scope.open(.sessions, project: scope.projectID, task: scope.taskID) {
                        model.sessionTab = 1
                    }
                }.desktopAction(.navigation)
                    .help("Open session details, setup, history and recorded output.")
                Button("Task controls") {
                    guard scope.current else { return }
                    model.openOverview(.decisions, revision: scope.state["revision"].text,
                                       project: scope.projectID, task: scope.taskID)
                }.desktopAction(.navigation)
                    .help("Review pause, cancellation and recovery options.")
            } else if tasks.count > 1 || (!tasks.isEmpty && task.isNull) {
                Menu("Switch task") {
                    ForEach(tasks) { ticket in
                        Button { switchTask(to: ticket) } label: {
                            Text(verbatim: "\(ticket.project["display_name"].text) · \(ticket.task["title"].text)")
                        }
                        .disabled(ticket.id == scope.taskID && scope.sessionID.isEmpty)
                    }
                }.fixedSize()
            }
        }
        .disabled(!scope.current || model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty)
    }

    private func switchTask(to ticket: WorkspaceTicket) {
        guard scope.current, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil,
              scope.projectID.isEmpty || ticket.project.id == scope.projectID, model.canDiscardEdits(), scope.current,
              model.state.row("tasks", ticket.id) == ticket.task, ticket.liveCount > 0 else { return }
        if model.watchingTask {
            model.goBack()
            guard model.page == .inbox, model.taskID == scope.taskID, model.projectID == scope.projectID else { return }
        }
        let revision = scope.state["revision"].text
        model.openOverview(.inbox, revision: revision, project: ticket.project.id, task: ticket.id)
        guard model.page == .inbox, model.taskID == ticket.id, model.projectID == ticket.project.id, model.sessionID.isEmpty else { return }
        model.openOverview(.sessions, revision: revision, project: ticket.project.id, task: ticket.id)
    }

    @ViewBuilder private func pane(_ agent: AgentSession, width: CGFloat, height: CGFloat, font: WatchFont,
                                   reveal: @escaping () -> Void) -> some View {
        if let terminal = connections.items[agent.id], scope.watchBinding(for: agent) == terminal.run {
            WatchPane(model: model, agent: agent, terminal: terminal, width: width, height: height, font: font,
                      expanded: expanded == terminal.run, canExpand: !agent.isSetup || agents.count > 1 || expanded != nil,
                      reveal: reveal,
                      expand: {
                          guard terminal.currentRun, model.terminalOwner.isEmpty || terminal.ownsKeyboard,
                                connections.items[agent.id] === terminal else { return }
                          expanded = expanded == terminal.run ? nil : terminal.run
                      },
                      details: { details(agent.id) })
                .id(ObjectIdentifier(terminal))
        } else if queue {
            ProgressView("Opening terminal…").frame(height: height)
        } else {
            VStack(spacing: 8) {
                Text(verbatim: agent.name).fontWeight(.medium)
                Text("Can’t verify this session. Choose Check again or open its saved output.")
                Button("Session details") { details(agent.id) }.desktopAction(.secondary)
            }.studioCard().frame(maxWidth: .infinity, maxHeight: .infinity).frame(height: height)
        }
    }
}

// Keep keyboard release outside the scrolling stack of agent terminals.
@MainActor
private struct FinishTyping: View {
    @ObservedObject var terminal: WatchTerminal
    let agent: AgentSession?

    var body: some View {
        let name = agent.map { $0.watchRole + " · " + $0.providerName } ?? "Session"
        let mode = terminal.mode == .taking ? "Connecting" : terminal.mode == .returning ? "Returning keyboard" : "Keyboard"
        Text(verbatim: mode + " · " + name).lineLimit(2).help(name)
        Button("Finish typing", action: terminal.handBack)
            .desktopAction(.primary).fixedSize().disabled(terminal.mode != .typing)
            .keyboardShortcut(".", modifiers: .command)
            .help("Press Command-period to give the keyboard back and keep watching.")
    }
}

@MainActor
private struct WatchPane: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let agent: AgentSession
    @ObservedObject var terminal: WatchTerminal
    let width, height: CGFloat
    let font: WatchFont
    let expanded: Bool
    let canExpand: Bool
    let reveal: () -> Void
    let expand: () -> Void
    let details: () -> Void
    @State private var selection = PermissionSelection()

    private var role: String { agent.watchRole }
    private var owner: Bool { terminal.mode == .typing || terminal.mode == .returning || terminal.mode == .taking }
    private var connectionColor: Color {
        if terminal.mode == .failed || terminal.mode == .opening { return .gray }
        return Color(red: 0.47, green: 0.83, blue: 0.82)
    }
    private var connection: String {
        switch terminal.mode {
        case .opening, .taking: return "Connecting…"
        case .watching: return terminal.run.interactive ? "Watching" : "View only"
        case .occupied: return "View only"
        case .typing: return "Typing"
        case .returning: return "Returning…"
        case .failed: return "Disconnected"
        }
    }

    private var identity: some View {
        HStack(spacing: studio.rowGap) {
            Text(verbatim: role).font(studio.body.weight(.semibold)).help(role)
            Text(verbatim: agent.providerName).font(studio.secondary).foregroundColor(Color(white: 0.86))
            if let count = agent.session["resume_count"].number, count > 0 {
                Text("Resumes · \(count)").font(studio.secondary)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityElement(children: .combine).accessibilityAddTraits(.isHeader)
    }

    private var requests: [J] { model.state.watchPermissions(for: agent.session) }
    private var permission: J? {
        let requests = self.requests
        return requests.first { $0["actionable"].flag } ?? requests.first
    }
    private var panelStyle: StudioStyle {
        StudioStyle(appearance: studio.appearance, reading: studio.reading, density: studio.density, dark: true,
                    increased: studio.increased, textScale: studio.textScale)
    }

    private func follow(_ ids: [String], previous: [String]) {
        if selection.follow(ids, previous: previous) { showPanel() }
    }

    // The panel lies below the terminal, so only the page moves and the terminal keeps its size.
    private func showPanel() {
        guard model.terminalOwner.isEmpty, model.confirmation == nil else { return }
        DispatchQueue.main.async(execute: reveal)
    }

    private func openPanel(_ request: J) {
        if !requests.contains(where: { $0.id == selection.requestID }) { selection.requestID = request.id }
        selection.expanded = true
        showPanel()
    }

    private func review(_ request: J) {
        let scope = SessionScope(model)
        guard terminal.currentRun, model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil,
              scope.state.row("permission_requests", request.id) == request, scope.includes(agent),
              scope.state.row("active_sessions", agent.id) == agent.session,
              model.preparationWatch(agent.session, projectID: agent.project.id) == terminal.run,
              model.canDiscardEdits(), scope.current, terminal.currentRun,
              model.state.row("permission_requests", request.id) == request else { return }
        if let item = scope.state["attention"].items.first(where: {
            let target = $0["target"]
            return target["kind"] == "permission_request" && target["request_id"] == request["id"]
                && target["request_revision"] == request["revision"] && scope.state.resolves(target)
        }) {
            model.openAttention(item["target"], id: item.id)
            if model.page == .sessions, model.target == item["target"] { model.sessionTab = 2 }
        } else if scope.open(.sessions, project: agent.project.id, task: agent.ownerTaskID, session: agent.id) {
            model.sessionTab = 2
        }
    }

    var body: some View {
        let requests = self.requests
        let ids = requests.map(\.id)
        let hidden = model.state.hiddenDeliveries(for: agent.session)
        VStack(spacing: 0) {
            content.frame(height: height)
            if selection.shows(ids) || hidden > 0 {
                WatchPermissionPanel(model: model, terminal: terminal, requests: requests, hiddenDeliveries: hidden,
                                     selection: $selection, reveal: { DispatchQueue.main.async(execute: reveal) },
                                     inspect: review)
                    .environment(\.studio, panelStyle).environment(\.colorScheme, .dark)
                    .id("permission-" + agent.id)
            }
        }
        .background(studio.colors.paper)
        .clipShape(RoundedRectangle(cornerRadius: studio.radius))
        .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(owner ? studio.colors.good : studio.border)
            .allowsHitTesting(false))
        .onAppear { follow(ids, previous: []) }
        .onChange(of: ids) { [ids] latest in follow(latest, previous: ids) }
        .onChange(of: terminal.inputAvailable) { allowed in
            if !allowed { terminal.inputRevoked() }
        }
    }

    private var content: some View {
        VStack(spacing: 0) {
            header
            if model.taskID.isEmpty && !agent.isSetup && agent.currentTask &&
                !model.state.targetNotice(for: agent.task).isNull {
                TargetReviewEntry(model: model, task: agent.task)
            }
            if !terminal.notice.isEmpty {
                Text(verbatim: terminal.notice).foregroundColor(studio.colors.warning)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(studio.rowGap)
            }
            if permission != nil, terminal.mode == .failed {
                Button("Reconnect", action: terminal.start).desktopAction(.secondary)
            }
            if terminal.run.manager && !terminal.run.interactive && agent.currentTask && !agent.isSetup {
                HStack {
                    Text("View only. You can give the Manager feedback during review.")
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                    Button("Task controls") {
                        guard terminal.currentRun, model.terminalOwner.isEmpty, model.confirmation == nil,
                              model.state.row("active_sessions", agent.id) == agent.session,
                              model.task == agent.task, model.project == agent.project else { return }
                        model.openOverview(.decisions, revision: model.state["revision"].text,
                                           project: agent.project.id, task: agent.task.id)
                    }.disabled(!model.terminalOwner.isEmpty)
                }.font(studio.secondary).padding(studio.rowGap)
            }
            WatchTerminalView(terminal: terminal, watchFont: font)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(Color(white: 0.07))
                .accessibilityLabel(Text(verbatim: role + (terminal.run.interactive ? " terminal" : " activity")))
                .accessibilityHint("Click to scroll. Use Take keyboard to type in an interactive terminal.")
            HStack {
                if terminal.hasGap {
                    Image(systemName: "exclamationmark.triangle").foregroundColor(studio.colors.warning).help("Some output is missing.")
                }
                Text(verbatim: footer).fixedSize(horizontal: false, vertical: true).help(footer)
                    .foregroundColor(owner ? studio.colors.good : studio.muted)
                if terminal.run.manager, terminal.run.interactive, agent.session["launch"]["argv"].items.first == "internal-codex-trip" {
                    DesktopHelp("Talk to the Manager", "Press Return to send the Manager a message. This can change the work and use credits. Use Argus Prime to stop work or approve a request.")
                }
                if agent.session["provider"] == "agy", let folder = agent.terminalFolder(model.identity, store: model.preferences.store) {
                    DesktopHelp("Antigravity folder trust",
                                "Check the folder before trusting it. This session starts in \(folder). If tools are missing, type /mcp, wait for the role tools, press Escape, then choose Finish typing.")
                }
                Spacer(minLength: 0)
                Button(expanded && !agent.isSetup ? "Progress and details" : "Details", action: details)
                    .desktopAction(.navigation).disabled(!model.terminalOwner.isEmpty)
            }.font(studio.secondary).padding(.horizontal, studio.controlInset).padding(.vertical, studio.rowGap)
        }
    }

    private var header: some View {
        let stacked = width < 35 * studio.bodySize
        return VStack(alignment: .leading, spacing: 0) {
            if stacked { identity.padding(.top, studio.rowGap) }
            HStack(spacing: studio.rowGap) {
                if !stacked { identity }
                Spacer(minLength: 0)
                Circle().fill(connectionColor).frame(width: 8, height: 8).accessibilityHidden(true)
                Text(verbatim: connection).font(studio.secondary)
                if let permission, !owner {
                    Button(permission["actionable"].flag ? "Review request" : "Check delivery") {
                        openPanel(permission)
                    }.desktopAction(.primary)
                        .help("Show the request under this terminal")
                        .disabled(!model.terminalOwner.isEmpty || model.confirmation != nil)
                } else {
                    keyboardButton
                }
                if canExpand {
                    Button(action: expand) {
                        Image(systemName: expanded ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
                            .frame(width: studio.row, height: studio.row).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                        .accessibilityLabel(Text(verbatim: expanded ? "Restore all terminals" : "Expand " + role))
                        .help(expanded ? "Restore all terminals" : "Expand this agent")
                        .disabled(!owner && !model.terminalOwner.isEmpty)
                }
            }
        }
        .foregroundColor(.white)
        .padding(.horizontal, studio.controlInset).frame(minHeight: studio.metrics.terminalHeaderHeight)
        .background(Color(white: 0.15))
    }

    @ViewBuilder private var keyboardButton: some View {
        switch terminal.mode {
        case .opening, .taking, .returning: EmptyView()
        case .typing:
            Button("Finish typing", action: terminal.handBack)
                .desktopAction(.secondary).accessibilityLabel(Text(verbatim: "Finish typing in " + role))
        case .watching, .occupied:
            if terminal.run.interactive {
                Button("Take keyboard", action: terminal.take)
                    .desktopAction(.secondary)
                    .accessibilityLabel(Text(verbatim: "Take keyboard for " + role))
                    .help("Take keyboard for " + role)
                    .disabled(!terminal.canTake)
            }
        case .failed: Button("Reconnect", action: terminal.start).desktopAction(.secondary)
        }
    }

    private var footer: String {
        if terminal.mode == .failed { return "Disconnected" }
        if terminal.mode == .opening { return "Opening terminal…" }
        if agent.session["capture_state"] == "failed" {
            return "Terminal recording failed. Typing is paused. Check the session details."
        }
        if owner && permission != nil { return "Choose Finish typing to review the permission request." }
        if owner && terminal.run.manager && agent.session["launch"]["argv"].items.first == "internal-codex-trip" {
            return "Return sends text · Use Argus Prime to stop or approve"
        }
        if owner { return "Typing to \(role) · Choose Finish typing before leaving" }
        if let permission {
            return permission["actionable"].flag ? "Needs you · Review permission before typing" : "Delivery unconfirmed · Don’t answer again"
        }
        if let prompt = agent.session.promptTitle { return "Needs you · " + prompt }
        if !terminal.run.interactive { return "Live activity · View only" }
        if !agent.session["input_control"].isNull { return "Watching · Keyboard in use" }
        if agent.session["provider"] == "agy" { return "Check Antigravity status before typing." }
        if agent.session["provider"] == "claude", agent.session["readiness"] == "unknown" {
            return "For folder trust, choose Take keyboard. After answering, choose Finish typing."
        }
        return "Watching · Click to scroll. Choose Take keyboard to type."
    }
}

@MainActor
private struct SessionDetail: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    let requests: [J]
    let showWatch: () -> Void
    @State private var run = ""

    private var session: J { agent.session }
    private var running: Bool { session["status"] == "running" }
    private var pending: [J] { requests.filter { $0["actionable"].flag && $0["session_id"] == session["id"] } }
    private var awaitingDelivery: Bool {
        session["native_prompt"]["kind"] == "permission_prompt" && requests.contains {
            $0.permissionDeliveryPending && $0.belongsTo(session) && $0["native_session_id"] == session["native_session_id"]
        }
    }
    private var latestAttempt: Bool {
        !agent.isSetup && !agent.task.isNull && agent.task["active_attempt"]["id"] == session["attempt_id"]
    }

    var body: some View {
        let earlier = !run.isEmpty && run != session.epoch
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(verbatim: agent.isSetup ? "Project setup" : (agent.task.isNull ? agent.name : agent.task["title"].text))
                    .font(.title2.bold())
                Spacer()
                if !earlier && agent.live {
                    Button(session.acceptsTerminalInput ? "Open terminal in Watch" : "Watch activity", action: showWatch)
                        .desktopAction(.primary)
                }
                if !earlier && !agent.isSetup && !agent.task.isNull {
                    Button("Open task") {
                        scope.model.openOverview(.inbox, revision: scope.state["revision"].text,
                                                 project: agent.project.id, task: agent.task.id)
                    }.desktopAction(.secondary)
                    Button(agent.currentTask ? "Review task controls" : "Review task") {
                        scope.open(.decisions, project: agent.project.id, task: agent.task.id, session: session.id)
                    }.desktopAction(.navigation).help("Review pause, cancellation and recovery options in Needs you")
                }
            }
            if !earlier {
                Text(verbatim: progressSummary).font(.callout).foregroundColor(studio.muted)
                ForEach(pending, id: \.id) { request in
                    PermissionCard(scope: scope, request: request, openedSession: nil)
                        .id([request.id, request["revision"].valueLabel])
                }
                let prompt = session["native_prompt"]
                if running && !prompt.isNull && (pending.isEmpty || prompt["kind"] != "permission_prompt") {
                    if awaitingDelivery {
                        Text("Your earlier reply is unconfirmed. Check saved output before answering the terminal question. Don’t repeat your decision.")
                    } else {
                        promptNotice(prompt)
                    }
                }
                SessionFailures(scope: scope, agent: agent)
                if latestAttempt && agent.currentTask {
                    SessionProgress(scope: scope, agent: agent)
                }
                restartNotice
                ForEach(recoveryRecords, id: \.id) { record in recoveryRow(record) }
                if running || session["provider"] == "agy" {
                    SessionAccess(scope: scope, agent: agent, reviewingPermission: !pending.isEmpty || awaitingDelivery)
                }
                if session["status"] == "recovery_required" && restart == nil && recoveryRecords.isEmpty {
                    Button("Review recovery in Diagnostics") { openRecovery() }.desktopAction(.navigation)
                }
                if latestAttempt {
                    RunTimeline(state: scope.state, task: agent.task, selectedSessionID: session.id, onSelect: scope.selectAgent)
                    RecentSessionActivity(state: scope.state, task: agent.task)
                }
                StudioDisclosure("Session details") {
                    VStack(alignment: .leading, spacing: 8) {
                        inspector
                        status
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Label(earlier ? "Earlier run" : "Saved output", systemImage: "terminal").font(.headline)
                    Spacer()
                    StudioBadge("Read only")
                }
                Text(earlier ? "Choose Latest to return to the session controls."
                     : "Saved output may contain private text. You can’t answer prompts here.").foregroundColor(.secondary)
                RecordedOutput(scope: scope, sessionID: session.id, latest: session.epoch, running: running,
                               selected: scope.model.guardedSelection($run))
            }.frame(maxWidth: .infinity, alignment: .leading)
            .studioCard()
            if !earlier {
                if latestAttempt && agent.currentTask && agent.task["workflow"]["family"] != "single_agent" {
                    if scope.taskID == agent.task.id && scope.projectID == agent.project.id {
                        SessionGuidance(model: scope.model)
                    } else {
                        Button("Open task to guide the Manager") {
                            scope.open(.sessions, project: agent.project.id, task: agent.task.id, session: session.id)
                        }
                    }
                }
                ownerControls
                SessionContinuation(scope: scope, agent: agent)
            }
        }
    }

    @ViewBuilder private var inspector: some View {
        let role = session.roleKey
        let launch = session["launch"]
        HStack(spacing: 10) {
            Image(systemName: RunRole.symbol(role)).font(.title3).foregroundColor(RunRole.color(role))
                .frame(width: 38, height: 38)
                .background(RunRole.color(role).opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: session["role"].label.capitalized).font(.title3.bold())
                Text(verbatim: WorkspaceTicket.providerName(session["provider"].text) + " · " + launch["model"].valueLabel)
                    .foregroundColor(.secondary).font(.callout)
            }
        }
        HStack {
            Text("Status").foregroundColor(.secondary)
            Spacer()
            Text(verbatim: session["status"].label.capitalized).fontWeight(.medium)
        }
        HStack {
            Text("Effort").foregroundColor(.secondary)
            Spacer()
            Text(verbatim: launch["effort"].valueLabel.capitalized).fontWeight(.medium)
        }
        StudioDisclosure("Permissions at launch") {
            Text(verbatim: launch["permission_policy"].valueLabel).textSelection(.enabled)
                .font(.callout).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private var status: some View {
        let turn = session["native_turn"]
        let report = session["latest_invocation_report"]
        let recording = session["status"] == "exited" && session["capture_state"] == "capturing"
            ? String(localized: "Interrupted. Output may be incomplete.")
            : session["capture_state"].label
        Text(verbatim: "Startup · \(session["launch_state"].label)     Readiness · \(session["readiness"].label)     Recording · \(recording)")
        if session["launch"].containsText("executable_version") {
            Text(verbatim: "CLI used for this session · " + session["launch"]["executable_version"].text)
        }
        if turn.containsText("accepted_hook_event_id", "accepted_at") {
            Text(verbatim: "The agent last accepted a request at \(turn["accepted_at"].localTime)")
        } else if session["provider"] != "agy" {
            Text("No confirmed delivery yet. Output alone doesn’t show that the agent received the request.")
        }
        if !report.isNull {
            Text(verbatim: "Report · \(report["outcome"].label) · \(report["created_at"].localTime). Check the result before accepting it.")
        } else if session["manager_transition_completed"].flag {
            Text("The Manager handed off this work. Open the task to see the current step.")
        } else if session["status"] == "exited" {
            Text("This run stopped without a recorded report. Inspect its output and the current recovery options.")
        }
        StudioDisclosure("Usage and support details") {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: agent.details)
                Text(verbatim: "Generation \(session["generation"].valueLabel) · \(session["generation_status"].label)\nLane \(session["lane_id"].text) · \(session["workflow_version"].text)")
                Text(verbatim: "Native session · \(session["native_session_id"].valueLabel)")
                ForEach(["current_turn", "session"], id: \.self) { name in
                    let usage = session["observed_usage"][name]
                    let count = usage["counters"]
                    Text(verbatim: "\(name.replacingOccurrences(of: "_", with: " ").capitalized) · partial usage").bold()
                    if usage["status"] == "observed", !count.isNull {
                        Text(verbatim: "\(count["total_tokens"].valueLabel) tokens · input \(count["input_tokens"].valueLabel) including cached \(count["cached_input_tokens"].valueLabel) · cache writes \(count["cache_write_input_tokens"].valueLabel) · output \(count["output_tokens"].valueLabel) including reasoning \(count["reasoning_output_tokens"].valueLabel)")
                        Text(verbatim: "\(usage["observed_responses"].valueLabel) observed responses · \(usage["source"].text) · \(usage["last_observed_at"].localTime)")
                    } else {
                        Text(verbatim: "Usage unavailable. " + usage["reason"].text)
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
        }.font(.callout)
    }

    private var progressSummary: String {
        if !pending.isEmpty { return "The agent is waiting for your answer. Review the request below." }
        if running {
            if agent.task["attention"] == "paused" { return "The task is paused. This session is still open." }
            return "Session open. Check the latest output below for progress."
        }
        switch session["status"].text {
        case "launch_reserved": return "Preparing to start. Wait for the agent to connect."
        case "launch_failed":
            return agent.isSetup ? "The agent couldn’t start. Review the checks in Project setup." : "The agent couldn’t start. Review the task before trying again."
        case "interrupt_requested": return "Stopping the agent. Wait for confirmation before continuing."
        default: break
        }
        if !session.stopped { return "Argus Prime can’t confirm that this agent has stopped. Check Diagnostics before starting more work." }
        if session["manager_transition_completed"].flag && session["latest_invocation_report"].isNull {
            return "The Manager finished this turn and handed off the work."
        }
        return session["latest_invocation_report"].isNull
            ? "Agent stopped without a final report. Review the saved output before continuing."
            : "Agent stopped. Its report is saved. Review the task before continuing."
    }

    private var restart: J? {
        scope.state["restart_candidates"].items.first { $0.isOpenRestart(for: agent.task, session: session) }
    }

    private func openRecovery() {
        scope.open(.diagnostics, project: agent.project.id, task: agent.task.id, session: session.id)
    }

    @ViewBuilder private var restartNotice: some View {
        if let restart {
            Text(verbatim: "After restart · " + restart["state"].label).font(.headline)
            Text(verbatim: restart["reason"].text)
            if !running {
                Text("Review this session in Diagnostics. Resuming can use account quota. An old terminal can’t reconnect it.")
                Button("Review interrupted session") { openRecovery() }.desktopAction(.navigation)
            }
        }
    }

    @ViewBuilder private func promptNotice(_ prompt: J) -> some View {
        let binding = prompt["dismissal"]
        let dismissed = prompt["dismissed"].flag
        if !session.promptMatchesCurrentRun {
            Text("This prompt belongs to an earlier run. Don’t answer it. Choose Check again.")
        } else if dismissed {
            Text("Notice dismissed. The provider may still be waiting for an answer.")
        } else {
            Text(verbatim: agent.providerName + " is waiting in its terminal.").font(.headline)
            Text("Answer this question in the agent’s terminal.")
            switch prompt["kind"].text {
            case "permission_prompt":
                Text("Check the command, folder and duration before deciding.")
            case "elicitation_url_dialog":
                Text("A tool is asking you to visit a link. Verify the destination in the provider’s prompt.")
            case "elicitation_dialog":
                Text("A tool needs an answer. Review its question in the provider’s prompt.")
            default:
                Text("The provider asked for input. Check the current prompt before answering.")
            }
            Text(verbatim: "Reported " + prompt["observed_at"].localTime).font(.caption)
        }
        if !dismissed && agent.live && binding.identifiesRun(session) && binding.containsText("displayed_boundary_hook_event_id")
            && binding["accepted_hook_event_id"] == session["native_turn"]["accepted_hook_event_id"] {
            Button("Dismiss notice…") {
                var command = binding
                command["kind"] = "dismiss_native_prompt"
                scope.command(command, "Dismiss notice", "Hide only this notice. The prompt remains unanswered.\n\(agent.details)",
                              entity: "session", id: session.id) { result in
                    result["state"] == "native_prompt_dismissed" ? "Notice dismissed. Check the terminal for the actual prompt status." : nil
                }
            }.desktopAction(.secondary).help("Hide the notice without answering the prompt")
        }
    }

    @ViewBuilder private var ownerControls: some View {
        let project = agent.project.id
        if agent.isSetup {
            Button("Review project settings") {
                scope.open(.projects, project: project, session: session.id)
            }.disabled(project.isEmpty || agent.setup.isNull)
        } else if !agent.task.isNull {
            Button("Open task") { scope.open(.inbox, project: project, task: agent.task.id) }.desktopAction(.navigation)
        } else {
            Text("The task for this session is unavailable. Choose Check again or return to All sessions.")
        }
    }

    private var recoveryRecords: [J] {
        scope.state["recovery"].items.filter { record in
            guard record["state"] == "attention_required", record["attempt_id"] == session["attempt_id"] else { return false }
            return record["session_id"].isNull || record["session_id"] == session["id"]
        }
    }

    private func recoveryTarget(for record: J) -> J? {
        for item in scope.state["attention"].items {
            let target = item["target"]
            guard target["kind"] == "recovery_record", target["recovery_id"] == record["id"],
                  target["task_id"] == session["task_id"], target["attempt_id"] == session["attempt_id"],
                  target["project_id"].text == agent.project.id else { continue }
            return target
        }
        return nil
    }

    private func recoveryRow(_ record: J) -> some View {
        let target = recoveryTarget(for: record)
        return HStack {
            Text(verbatim: "Recovery required · \(record["detail"]["kind"].label)")
            if let target {
                Button("Review recovery record") { scope.model.navigate(.decisions, target: target) }
            } else {
                Button("Open Diagnostics") { scope.model.navigate(.diagnostics) }
            }
        }
    }
}

private enum AGYStartup: String {
    case starting
    case tools = "waiting_for_role_tools"
    case handBack = "return_keyboard"
    case reconnect = "reconnect_role_tools"
    case conversation = "waiting_for_native_turn"
    case released = "task_released"
    case accepted = "task_accepted"
    case turnError = "native_turn_error"
    case mismatch = "conversation_mismatch"
    case earlyExit = "exited_before_task_release"
    case exited = "exited_after_task_release"
    case unattached = "session_unattached"
    case stopping
    case recovery = "recovery_required"
    case failed = "launch_failed"
    case unavailable

    var canAttach: Bool {
        switch self {
        case .tools, .handBack, .reconnect, .conversation, .released, .accepted, .turnError: return true
        default: return false
        }
    }

    var guidance: String {
        switch self {
        case .starting: return "Antigravity is starting. Wait for the session to connect, then check again."
        case .tools: return "Choose Take keyboard. Enter /mcp and wait for the role tools to appear. Press Escape, then choose Finish typing."
        case .reconnect: return "Open /mcp and reconnect the role tools in this session. Press Escape, then choose Finish typing."
        case .handBack: return "Role tools connected. Press Escape to close the menu, then choose Finish typing."
        case .conversation: return "Waiting for Antigravity to confirm the conversation. Check Antigravity status again shortly."
        case .released: return "Antigravity received the task. It hasn’t confirmed a model request yet."
        case .accepted: return "Antigravity started a model request for this task."
        case .turnError: return "Antigravity reported an error. Review the saved output and any changes before continuing."
        case .mismatch: return "The conversation, folder or model didn’t match. Don’t answer that prompt. Review recovery for this session."
        case .earlyExit: return "Antigravity stopped before the service released the task."
        case .exited: return "Antigravity stopped after the service released the task. Check the saved output for results."
        case .unattached: return "The service can’t confirm a live connection. Review saved output and check again."
        case .stopping: return "Antigravity is stopping. Wait for it to finish before reviewing recovery."
        case .recovery: return "This session needs recovery. Review Diagnostics before continuing."
        case .failed: return "Antigravity couldn’t start. Check launch details and the installed version in AI tools."
        case .unavailable: return "Session status is unavailable. Choose Check again, then check Antigravity status."
        }
    }
}

@MainActor
private struct SetupWatchGuide: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    @State private var stage = AGYStartup.unavailable
    @State private var check = 0

    var body: some View {
        let session = agent.session
        let request = scope.state.setupRequest(for: session)
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(verbatim: agent.providerName + " · " + session.roleKey.roleTitle).font(.headline)
                Spacer()
                // A task-initiated check keeps its return action in the preparation banner.
                if scope.model.preparation?.liveSession(scope.model) != session || scope.model.preparation?.projectSetup == true {
                    Button("Return to setup") {
                        guard scope.current, scope.model.terminalOwner.isEmpty else { return }
                        scope.model.openOverview(.projects, revision: scope.state["revision"].text, project: agent.project.id)
                        if scope.model.page == .projects { scope.model.projectSetupPanel = "Setup" }
                    }.desktopAction(.secondary).disabled(!scope.model.terminalOwner.isEmpty)
                }
            }
            if let folder = agent.terminalFolder(scope.identity, store: scope.model.preferences.store) {
                Text(verbatim: "Expected terminal folder · " + folder).textSelection(.enabled)
                if folder != session["launch"]["cwd"].text {
                    Text(verbatim: "Test checkout · " + session["launch"]["cwd"].text).textSelection(.enabled)
                }
            } else {
                Text("Can’t verify the test folder. Choose Check again before typing.")
            }
            if let request {
                Text(request["actionable"].flag
                     ? "Review the request under the terminal before taking the keyboard."
                     : "Delivery is unconfirmed. Check saved output and don’t answer again.")
            } else if !session.acceptsTerminalInput {
                Text("View only. Open Sessions to check the available controls.")
            } else if scope.model.preparation?.liveSession(scope.model) == session,
                      scope.model.preparation?.verifierProgress(scope.model)?.needsReview == true {
                Text("Review the saved check. If no work remains, take the keyboard, exit Antigravity and choose Finish typing.")
            } else if session["provider"] == "agy" {
                if !session["input_control"].isNull && scope.model.terminalOwner.isEmpty {
                    Text("Keyboard in use. Release it in the other terminal, then choose Check again.")
                }
                HStack {
                    Text(verbatim: stage.guidance)
                    Button("Check Antigravity status") { check += 1 }.desktopAction(.secondary)
                }.task(id: check) {
                    let path = "/api/providers/agy/sessions/\(desktopSegment(agent.id))/\(desktopSegment(session.epoch))/startup"
                    let reply = try? await scope.model.read(path)
                    guard !Task.isCancelled, scope.current else { return }
                    stage = AGYStartup(rawValue: reply?["stage"].text ?? "") ?? .unavailable
                }
            } else if !session["input_control"].isNull && scope.model.terminalOwner.isEmpty {
                Text("Keyboard in use. Release it in the other terminal, then choose Check again.")
            } else {
                Text("Verify the folder before answering. Choose Take keyboard to type and Finish typing before leaving.")
            }
        }.fixedSize(horizontal: false, vertical: true)
            .padding(studio.gap)
            .background(request == nil ? studio.colors.soft : studio.colors.warningFill, in: RoundedRectangle(cornerRadius: 12))
    }
}

@MainActor
private struct SessionAccess: View {
    let scope: SessionScope
    let agent: AgentSession
    let reviewingPermission: Bool
    @State private var stage = AGYStartup.unavailable
    @State private var checked: [String] = []
    @State private var check = 0
    @State private var showCommands = false
    @State private var connectionIssue = ""

    private var session: J { agent.session }
    private var agy: Bool { session["provider"] == "agy" }
    private var running: Bool { session["status"] == "running" }
    private var key: [String] { [scope.state["revision"].text, session["status"].text, String(check)] }
    private var waiting: Bool {
        let prompt = session["native_prompt"]
        if agy { return checked == key && (stage == .tools || stage == .reconnect || stage == .handBack) }
        return (!prompt.isNull && !prompt["dismissed"].flag) || session["readiness"] == "unknown"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(session["unaccepted_inputs"].items, id: \.id) { input in
                Text(verbatim: "\(input["kind"].label.capitalized) · No confirmation since \(input["since"].localTime). Check the saved output before sending more.")
            }
            if running {
                if let folder = agent.terminalFolder(scope.identity, store: scope.model.preferences.store),
                   scope.current, scope.sessionID == agent.id {
                    if agy { startup }
                    if !agy || (checked == key && stage.canAttach) {
                        instructions(folder)
                        let terminal = SurfaceStatus(session["cmux_surface"])
                        let external = TerminalAccess(scope: scope, agent: agent, folder: folder,
                                                      needsInput: waiting && !reviewingPermission && session.acceptsTerminalInput,
                                                      readyToReturn: agy && stage == .handBack && !reviewingPermission,
                                                      showCommands: $showCommands, connectionIssue: $connectionIssue)
                        if (terminal == .absent || terminal == .closed) && session["input_control"].isNull {
                            StudioDisclosure("Connect with cmux or another terminal") { external }
                        } else { external }
                    }
                } else {
                    Label("Terminal unavailable", systemImage: "exclamationmark.triangle").font(.headline)
                    Text("The service can’t verify this session or its folder. Don’t answer a prompt in another window. Choose Check again.")
                }
            } else if agy {
                startup
                Text("Use Argus Prime for recovery. Starting Antigravity separately won’t reconnect this session. Resuming may use credits.")
            }
            if (waiting || (agy && stage == .turnError)) && session["native_turn"]["failure"].isNull {
                StudioDisclosure("Sign-in or usage limits") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("If asked to sign in, use your provider’s usual CLI on this Mac. Keep credentials out of the agent session.")
                        Button("Review sign-in in AI tools") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
                        Text("If you reached a limit, check the provider’s reset time. A new request can use quota.")
                        Button("Review usage in AI tools") { scope.model.openProviders(.usage) }.desktopAction(.navigation)
                        Text("Go back to Sessions and choose Check again.")
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var startup: some View {
        if session.epoch.isEmpty || scope.sessionID != agent.id || (running && !agent.live) {
            Text("Antigravity session details are incomplete. Choose Check again before continuing.")
        } else {
            let checking = checked != key
            if !checking { Text(verbatim: stage.guidance).font(.headline) }
            HStack {
                Button(checking ? "Checking Antigravity…" : "Check Antigravity status") { check += 1 }
                    .desktopAction(.secondary).disabled(checking)
                DesktopHelp("Antigravity status", "This reads the local service’s report for this start of Antigravity. It sends no input and makes no model request.")
                if !checking && stage == .failed {
                    Button("Open AI tools") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
                }
            }
            .task(id: key) { await inspectStartup() }
        }
    }

    private func inspectStartup() async {
        let path = "/api/providers/agy/sessions/\(desktopSegment(agent.id))/\(desktopSegment(session.epoch))/startup"
        do {
            let reply = try await scope.model.read(path)
            guard !Task.isCancelled, scope.current else { return }
            let reported = AGYStartup(rawValue: reply["stage"].text) ?? .unavailable
            stage = !running && reported.canAttach ? .unavailable : reported
        } catch {
            guard !Task.isCancelled else { return }
            stage = .unavailable
        }
        checked = key
    }

    @ViewBuilder private func instructions(_ folder: String) -> some View {
        Text(verbatim: "\(agent.providerName) · \(session["role"].label) · \(agent.project["display_name"].text)")
            .font(.headline)
        Text(verbatim: "Terminal folder · " + folder).textSelection(.enabled)
        if agy {
            Text(verbatim: "Project checkout · " + session["launch"]["cwd"].text).textSelection(.enabled)
            if waiting {
                let resumed = (session["resume_count"].number ?? 0) > 0
                Text(resumed
                     ? "Resumed session · AGY can ask again because this session can’t save trust in your global settings."
                     : "AGY uses a separate folder for each session. It may ask for trust again on resume.")
                DesktopHelp("Why AGY asks again", "Compare the prompt with Terminal folder above. Trusting the project checkout alone doesn’t cover this folder. Argus Prime protects your CLI settings from changes by agents. Pairing cmux only helps you reach the terminal.")
            }
        }
        let terminal = SurfaceStatus(session["cmux_surface"])
        if reviewingPermission {
            Text("Check the permission details above. Don’t repeat a decision in the terminal.")
        } else if waiting && session.acceptsTerminalInput {
            Text("Check the folder and what the agent wants to do before answering. Stop if the folder differs. Continuing can use account quota.")
            if terminal == .controlling || !session["input_control"].isNull {
                if agy && (stage == .tools || stage == .reconnect) {
                    Text("In the connected Antigravity terminal, review any folder request. Dismiss the welcome card with Esc if shown. Type /mcp and press Return. Wait for the role tools, press Esc, then choose Check Antigravity status.")
                } else if agy && stage == .handBack {
                    Text("Close the /mcp panel with Esc if it’s still open.")
                } else {
                    Text("Review the prompt in the terminal that has keyboard control.")
                }
                if terminal == .controlling && (!agy || stage == .handBack) {
                    Text(agy
                         ? "Keep cmux open. Choose Release keyboard control below, then Check Antigravity status."
                         : "When finished, choose Release keyboard control below, then Check again.")
                } else if !agy || stage == .handBack {
                    Text("In the terminal where you ran attach, hold Control and press ] (right bracket). When your shell prompt returns, check the session again.")
                }
            } else {
                Text("Open the terminal in Watch and choose Take keyboard. Choose Finish typing to release it.")
                if agy && (stage == .tools || stage == .reconnect) {
                    Text("If the folder matches, review any trust prompt. Type /mcp and press Return. Wait for the role tools and press Escape before returning control.")
                }
            }
        }
    }
}

private enum SurfaceStatus {
    case absent, pending, unknown, held, closed, retiring, viewing, controlling, blocked, invalid

    init(_ surface: J) {
        if surface.isNull { self = .absent; return }
        let state = surface["surface_state"].text
        let connection = surface["attachment_state"].text
        guard surface.containsText("id"), let binding = surface["binding_revision"].number, binding > 0,
              let applied = surface["applied_revision"].number, applied >= 0,
              let control = surface["control_revision"].number, applied <= control,
              ["pending", "live", "ended", "failed"].contains(connection),
              ["opening", "open", "unknown", "lost", "retired", "failed"].contains(state),
              ["view_only", "control"].contains(surface["desired_input_state"].text)
        else { self = .invalid; return }
        if state == "unknown" { self = connection == "live" ? .held : .unknown }
        else if ["lost", "retired", "failed"].contains(state) { self = connection == "live" ? .retiring : .closed }
        else if connection == "ended" || connection == "failed" { self = .closed }
        else if state == "opening" || connection == "pending" || applied < control { self = .pending }
        else {
            guard surface.containsText("workspace_id", "surface_id") else { self = .invalid; return }
            switch surface["actual_input_state"].text {
            case "view_only", "lost": self = .viewing
            case "control": self = .controlling
            case "blocked": self = .blocked
            default: self = .invalid
            }
        }
    }

    var live: Bool { self == .viewing || self == .controlling || self == .blocked }

    var explanation: String {
        switch self {
        case .absent: return "Opens in view-only mode."
        case .pending: return "The connection or keyboard change is pending. Wait and choose Check again before typing."
        case .unknown: return "The service can’t confirm that the terminal opened. Check cmux before discarding the reservation."
        case .held: return "The connection is live but its display is unconfirmed. Input is on hold. Wait for the connection to settle."
        case .closed: return "The last connection ended or failed. Check cmux access before requesting a new view."
        case .retiring: return "Wait for the previous terminal connection to close."
        case .viewing: return "View only. Choose Show in cmux to find the terminal."
        case .controlling: return "cmux reported keyboard control. Choose Show in cmux to find the terminal."
        case .blocked: return "Another terminal owns input. Release it there, then choose Check again here."
        case .invalid: return "The terminal state could not be verified. Choose Check again before requesting access."
        }
    }
}

private struct TerminalCommands {
    let pair, view, control, handBack: String

    init?(root: String, key: String, executable: String, session: J) {
        let process = session["process_identity"]
        guard root.hasPrefix("/"), desktopDigest(root) == key, executable.hasPrefix("/"),
              [session.id, session.epoch, session["role_generation_id"].text].allSatisfy({ UUID(uuidString: $0) != nil }),
              let pid = process["pid"].number, pid > 0, let group = process["process_group_id"].number, group > 0,
              process.containsText("native_start_marker", "observed_started_at") else { return nil }
        let values = [executable, root, process["native_start_marker"].text, process["observed_started_at"].text]
        guard values.allSatisfy({ $0.rangeOfCharacter(from: .controlCharacters) == nil }) else { return nil }
        let quoted = BundledCLI.quoted
        let cli = quoted(executable), folder = quoted(root)
        pair = "\(cli) service --data-dir \(folder) --expected-instance-key \(key) pair-cmux"
        handBack = "\(cli) capability --data-dir \(folder) return-keyboard --session \(session.id) --expected-epoch \(session.epoch)"
        control = [
            cli, "attach --data-dir", folder, "--session", session.id,
            "--expected-generation", session["role_generation_id"].text, "--expected-epoch", session.epoch,
            "--expected-pid", String(pid), "--expected-process-group", String(group),
            "--expected-start-marker", quoted(process["native_start_marker"].text),
            "--expected-observed-at", quoted(process["observed_started_at"].text)
        ].joined(separator: " ")
        view = control + " --view-only"
    }
}

@MainActor
private struct TerminalAccess: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    let folder: String
    let needsInput: Bool
    private var session: J { agent.session }
    private var surface: J { session["cmux_surface"] }
    private var status: SurfaceStatus { SurfaceStatus(surface) }
    let readyToReturn: Bool
    @Binding var showCommands: Bool
    @Binding var connectionIssue: String

    private var commands: TerminalCommands? {
        guard let key = scope.identity?.instanceKey, let root = scope.model.managedDataDirectory else { return nil }
        return TerminalCommands(root: root, key: key,
            executable: BundledCLI.url.path, session: session)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Terminal access", systemImage: "terminal").font(.headline)
            if !session.acceptsTerminalInput {
                Text("This session is view only. Open Needs you to answer permission requests.")
            }
            if (session.acceptsTerminalInput || status != .viewing)
                && !(status == .absent && !session["input_control"].isNull) {
                Text(verbatim: status.explanation)
            }
            if !session["input_control"].isNull && status != .controlling && !readyToReturn {
                Text("Another terminal has keyboard control. Use that terminal to answer prompts.").bold()
            }
            if readyToReturn && needsInput && status != .controlling, let commands {
                Text("Shortcut didn’t work? Leave Antigravity open. Run this command in a second terminal to return control, then choose Check Antigravity status. This can start a paid request.")
                CopyReviewText(title: "Copy return keyboard command", text: commands.handBack)
            }
            HStack {
                if status == .unknown {
                    Button("Clear unconfirmed connection record…") { request("cmux_discard_unknown", "Clear unconfirmed connection record") }
                        .desktopAction(.destructive)
                } else if status.live || status == .absent || status == .closed {
                    Button(status.live ? "Show in cmux…" : "Open in cmux…") {
                        request("cmux_view", "Show session in cmux")
                    }.desktopAction(needsInput && !status.live ? .primary : .secondary)
                    if session.acceptsTerminalInput && status == .viewing && session["input_control"].isNull {
                        Button("Take keyboard control…") { request("cmux_set_keyboard_control", "Take keyboard control", "acquire") }
                            .desktopAction(needsInput ? .primary : .secondary)
                    }
                    if status.live && (status == .controlling || surface["desired_input_state"] == "control") {
                        Button("Release keyboard control…") { request("cmux_set_keyboard_control", "Release keyboard control", "release") }
                            .desktopAction(.secondary)
                    }
                }
                DesktopHelp("Terminal access", "Opening cmux sends no keys. Only the controlling window can type. Review any trust request and startup hooks first. To return control, use Release keyboard control or press Ctrl-] in that window. A service or cmux restart may require pairing again.")
            }
            if !connectionIssue.isEmpty {
                Label(connectionIssue, systemImage: "exclamationmark.circle").foregroundColor(studio.colors.warning)
            }
            StudioDisclosure("Connect from a terminal", isExpanded: $showCommands) {
                terminalCommands
            }
            StudioDisclosure("Terminal details") {
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: agent.details)
                    if !surface.isNull {
                        Text(verbatim: "cmux workspace \(surface["workspace_id"].valueLabel) · surface \(surface["surface_id"].valueLabel)")
                        Text(verbatim: "Connection \(surface["attachment_state"].label) · binding \(surface["binding_revision"].valueLabel)")
                        Text(verbatim: "Requested \(surface["desired_input_state"].label) · reported \(surface["actual_input_state"].label) · applied \(surface["applied_revision"].valueLabel) of \(surface["control_revision"].valueLabel)")
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }.font(.callout)
        }.frame(maxWidth: .infinity, alignment: .leading)
        .studioCard()
    }

    @ViewBuilder private var terminalCommands: some View {
        if let commands {
            let canAttach = needsInput && session["input_control"].isNull && !readyToReturn
                && (status == .absent || status == .closed || status == .viewing)
            VStack(alignment: .leading, spacing: 8) {
                Text("Connect from another terminal").font(.headline)
                Text("Paste one command into a new terminal. It connects to this session without starting another agent or pairing cmux.")
                HStack {
                    CopyReviewText(title: "Copy view-only command", text: commands.view)
                    if canAttach {
                        CopyReviewText(title: "Copy keyboard command", text: commands.control)
                    }
                }
                if canAttach {
                    Text("Use the keyboard command to answer a prompt. Wait for control and verify the folder first.")
                    if session["provider"] == "agy" {
                        Text("After trust, type /mcp and press Return. Once the role tools appear, press Esc and choose Check Antigravity status for the next step.")
                    } else {
                        Text("When finished, hold Control and press ] (right bracket) to return to the shell.")
                    }
                }
                Divider()
                Text("Connect cmux to Argus Prime").font(.headline)
                Text("Paste the pairing command into a regular cmux terminal. After pairing, choose Open in cmux again. Repeat after either cmux or the service restarts.")
                CopyReviewText(title: "Copy pairing command", text: commands.pair)
            }.frame(maxWidth: .infinity, alignment: .leading)
        } else {
            Text("The session or service folder couldn’t be verified. Refresh before connecting.")
        }
    }

    private func request(_ kind: String, _ title: String, _ action: String = "") {
        guard scope.current, scope.sessionID == agent.id,
              agent.terminalFolder(scope.identity, store: scope.model.preferences.store) == folder else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var input: J = ["kind": .string(kind), "session_id": session["id"]]
        let effect: String
        switch kind {
        case "cmux_view":
            guard status.live || status == .absent || status == .closed else { return }
            input["expected_epoch"] = session["transcript_epoch"]
            effect = "Ask cmux to show this session. Keyboard control stays unchanged. No prompt will be answered."
        case "cmux_discard_unknown":
            guard status == .unknown else { return }
            input["surface_route_id"] = surface["id"]
            effect = "Retire only this reservation. This does not close a terminal or stop the agent."
        case "cmux_set_keyboard_control":
            guard status.live, action == "release" || (action == "acquire" && session.acceptsTerminalInput
                && status == .viewing && session["input_control"].isNull) else { return }
            input["surface_route_id"] = surface["id"]
            input["expected_binding_revision"] = surface["binding_revision"]
            input["expected_control_revision"] = surface["control_revision"]
            input["action"] = .string(action)
            effect = action == "release" ? "Return to view only. The agent may continue and use account quota." :
                "Request keyboard control for this terminal. Verify the folder before answering any prompt. Continuing can use account quota."
        default: return
        }
        scope.submit("/api/operation", input, title, effect + "\nTerminal folder · " + folder + "\n" + agent.details,
                     onSuccess: { result in
            guard kind == "cmux_view", scope.model.identity == scope.identity,
                  scope.model.sessionID == agent.id, scope.model.page == .sessions else { return }
            connectionIssue = result.cmuxConnectionIssue ?? ""
            showCommands = !connectionIssue.isEmpty
        }) { result in
            let route = result["surface"]
            if !route.isNull {
                let binding = route["binding"]
                guard route["service_boot_id"].text == scope.identity?.incarnation, binding["session_id"] == session["id"],
                      binding["role_generation_id"] == session["role_generation_id"], binding.epoch == session.epoch,
                      !binding["process"].isNull, binding["process"] == session["process_identity"] else { return nil }
            }
            if kind == "cmux_discard_unknown" {
                guard route["binding_revision"] == surface["binding_revision"], route["surface_state"] == "retired",
                      route["attachment_state"] != "live"
                else { return nil }
                return "Reservation discarded. Opening another terminal is a separate action."
            }
            if kind == "cmux_set_keyboard_control" {
                guard route["binding_revision"] == surface["binding_revision"], result["state"] == "pending",
                      route["control_revision"].isNext(after: surface["control_revision"]),
                      route["desired_input_state"].text == (action == "acquire" ? "control" : "view_only") else { return nil }
                return "Keyboard change requested. Check the refreshed terminal state before typing."
            }
            switch result["state"].text {
            case "recorded_output": return "No live connection was confirmed. Choose Show saved output under Saved output."
            case "failed", "lost": return result.cmuxConnectionIssue
            case "unknown", "unknown_live": return "The terminal display is unconfirmed. Check the refreshed reservation before continuing."
            case "pending": return "The terminal connection is pending. Choose Check again to see its status."
            case "control", "view_only", "blocked":
                guard route.containsText("workspace_id", "surface_id"), SurfaceStatus(route).live else { return nil }
                return "cmux reported a connection. Verify the session and folder there. Keyboard control is unchanged."
            default: return nil
            }
        }
    }
}

@MainActor
private struct RecordedOutput: View {
    let scope: SessionScope
    let sessionID: String
    let latest: String
    let running: Bool
    @Binding var selected: String
    @State private var earlier: [String] = []
    @State private var discovery = false
    @State private var note = ""
    @State private var showing = false

    private var runs: [String] { (latest.isEmpty ? [] : [latest]) + earlier }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                showing.toggle()
                if !showing { selected = "" }
            } label: {
                Label(showing ? "Hide saved output" : "Show saved output", systemImage: "terminal")
                    .frame(maxWidth: .infinity, alignment: .leading).padding(10)
                    .foregroundColor(.white)
                    .background(Color(white: 0.12), in: RoundedRectangle(cornerRadius: 8))
            }
            .buttonStyle(.plain).disabled(selected.isEmpty && latest.isEmpty)
            Button(discovery ? "Looking for saved output…" : "Find earlier runs of this session") { discovery = true }
                .disabled(discovery).controlSize(.small)
            if runs.isEmpty { Text("Find an earlier run, then choose it to read saved output.").font(.callout) }
            if !runs.isEmpty {
                Picker("Session start", selection: Binding(get: { selected.isEmpty ? latest : selected }, set: { run in
                    selected = run
                    showing = !run.isEmpty
                })) {
                    if latest.isEmpty { Text("Choose a start").tag("") }
                    ForEach(runs, id: \.self) { run in
                        let prefix = latest.isEmpty ? "Retained" : (run == latest ? "Latest" : "Earlier")
                        Text(verbatim: "\(prefix) · \(run)").tag(run)
                    }
                }.lineLimit(1)
            }
            if !note.isEmpty { Text(verbatim: note).font(.callout) }
            if showing {
                let epoch = selected.isEmpty ? latest : selected
                if !epoch.isEmpty {
                    OutputReader(scope: scope, sessionID: sessionID, epoch: epoch, live: running && epoch == latest)
                        .id([sessionID, epoch])
                }
            }
        }
        .task(id: discovery) {
            guard discovery else { return }
            defer { discovery = false }
            do {
                var cursor: J = ["after_epoch": .null, "after_sequence": 0]
                var found: [String] = []
                var seen = Set<String>()
                var gaps = false
                repeat {
                    try Task.checkCancellation()
                    guard scope.current else { throw DesktopError.stale }
                    var input = cursor
                    input["kind"] = "transcript"
                    input["session_id"] = .string(sessionID)
                    input["limit_bytes"] = 524288
                    let page = try await scope.model.read("/api/operation", body: input)["result"]
                    for frame in page["frames"].items {
                        if frame["gap"].flag { gaps = true; continue }
                        let epoch = frame["epoch"].text
                        if UUID(uuidString: epoch) != nil && epoch != latest && !found.contains(epoch) { found.append(epoch) }
                    }
                    if !page["has_more"].flag { break }
                    guard page.containsText("next_epoch"),
                          seen.insert(page["next_epoch"].text + "/" + page["next_sequence"].valueLabel).inserted
                    else { throw DesktopError.invalid }
                    cursor = ["after_epoch": page["next_epoch"], "after_sequence": page["next_sequence"]]
                } while true
                try Task.checkCancellation()
                guard scope.current else { throw DesktopError.stale }
                earlier = found.reversed()
                if !selected.isEmpty && !runs.contains(selected) {
                    showing = false
                    selected = ""
                }
                note = "\(found.count) earlier starts saved." + (gaps ? " Some output is missing." : "")
            } catch {
                if !Task.isCancelled { note = (error as? DesktopError ?? .stale).localizedDescription }
            }
        }
    }
}

// UTF-8 scalars and terminal control strings can span frame and page boundaries.
private struct OutputCursor {
    private enum Mode { case text, escape, intermediate, csi, string, osc, stringEscape, oscEscape }
    private var mode = Mode.text
    private var pending: [UInt8] = []
    private var afterReturn = false
    var sequence: Int64 = 0

    private mutating func append(_ scalar: Unicode.Scalar, to text: inout String) {
        let n = scalar.value
        let lineFeed = afterReturn && n == 10
        afterReturn = mode == .text && n == 13
        if lineFeed { return }
        switch mode {
        case .text:
            switch n {
            case 27: mode = .escape
            case 155: mode = .csi
            case 157: mode = .osc
            case 144, 152, 158, 159: mode = .string
            case 13: text.append("\n")
            case 9, 10, 32...126, 160...: text.unicodeScalars.append(scalar)
            default: break
            }
        case .escape, .intermediate:
            switch n {
            case 27: mode = .escape
            case 32...47: mode = .intermediate
            case 91 where mode == .escape: mode = .csi
            case 93 where mode == .escape: mode = .osc
            case 80, 88, 94, 95: mode = mode == .escape ? .string : .text
            default: mode = .text
            }
        case .csi:
            if (64...126).contains(n) { mode = .text }
        case .string, .osc, .stringEscape, .oscEscape:
            let escaped = mode == .stringEscape || mode == .oscEscape
            let osc = mode == .osc || mode == .oscEscape
            if n == 156 || (escaped && n == 92) || (osc && n == 7) { mode = .text }
            else if n == 27 { mode = osc ? .oscEscape : .stringEscape }
            else { mode = osc ? .osc : .string }
        }
    }

    private mutating func flush(_ text: inout String) {
        if !pending.isEmpty {
            append("\u{FFFD}", to: &text)
            pending.removeAll(keepingCapacity: true)
        }
    }

    private mutating func decode(_ bytes: Data, into text: inout String) {
        for byte in bytes {
            if let first = pending.first, (128...191).contains(byte) {
                pending.append(byte)
                if pending.count == (first <= 223 ? 2 : first <= 239 ? 3 : 4) {
                    let scalar = String(bytes: pending, encoding: .utf8)?.unicodeScalars.first
                    append(scalar ?? "\u{FFFD}", to: &text)
                    pending.removeAll(keepingCapacity: true)
                }
            } else {
                flush(&text)
                if byte <= 159 { append(Unicode.Scalar(byte), to: &text) }
                else if (194...244).contains(byte) { pending.append(byte) }
                else { append("\u{FFFD}", to: &text) }
            }
        }
    }

    func render(_ page: J, epoch: String, final: Bool) async throws -> (OutputCursor, String) {
        guard page["next_epoch"].isNull || page["next_epoch"].text == epoch else { throw DesktopError.invalid }
        var next = self
        var text = ""
        for frame in page["frames"].items {
            try Task.checkCancellation()
            if frame["gap"].flag {
                next.flush(&text)
                next.mode = .text
                text += "\n[Capture gap] "
            } else {
                guard frame["epoch"].text == epoch, let value = frame["sequence"].number, value > next.sequence
                else { throw DesktopError.invalid }
                next.sequence = value
            }
            if frame["encoding"] == "base64" {
                guard let data = Data(base64Encoded: frame["data"].text) else { throw DesktopError.invalid }
                next.decode(data, into: &text)
            } else {
                next.flush(&text)
                for scalar in frame["data"].text.unicodeScalars { next.append(scalar, to: &text) }
            }
            if frame["gap"].flag { text += "\n" }
        }
        guard page["next_sequence"].number == next.sequence, !page["has_more"].flag || next.sequence > sequence
        else { throw DesktopError.invalid }
        if final && !page["has_more"].flag { next.flush(&text) }
        return (next, text)
    }
}

@MainActor
private struct OutputReader: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let sessionID: String
    let epoch: String
    let live: Bool
    @State private var prior: [OutputCursor] = []
    @State private var start = OutputCursor()
    @State private var next = OutputCursor()
    @State private var output = ""
    @State private var more = false
    @State private var loaded = false
    @State private var following = false
    @State private var refresh = 0
    @State private var error = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            StudioDisclosure("Output details") {
                Text(verbatim: "Session \(sessionID)\nStart \(epoch)").textSelection(.enabled)
            }.font(.callout)
            HStack {
                Button("Previous") {
                    if let before = prior.popLast() { move(to: before) }
                }.disabled(prior.isEmpty || (live && following))
                Button("Next") {
                    prior.append(start)
                    move(to: next)
                }.disabled(!loaded || !more || (live && following))
                Button("Reload page") { move(to: start) }
                if !loaded && error.isEmpty { ProgressView().controlSize(.small) }
            }.controlSize(.small)
            if live { Toggle("Follow new output", isOn: $following) }
            if !error.isEmpty { Text(verbatim: error).foregroundColor(studio.colors.warning) }
            if loaded {
                Text("Page \(prior.count + 1) · through frame \(next.sequence)").font(.caption)
                ScrollViewReader { proxy in
                    ScrollView {
                        Text(verbatim: output.isEmpty ? "No visible text on this page." : output)
                            .font(.system(.callout, design: .monospaced)).foregroundColor(.white).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .accessibilityLabel(Text(verbatim: output.isEmpty ? "No visible output" : output))
                        Color.clear.frame(height: 1).id("end")
                    }
                    .padding(8).frame(height: 260).background(Color(white: 0.12), in: RoundedRectangle(cornerRadius: 8))
                    .onChange(of: next.sequence) { _ in
                        if following { proxy.scrollTo("end", anchor: .bottom) }
                    }
                }
            }
        }
        .onChange(of: live) { isLive in
            if !isLive {
                following = false
                move(to: start)
            }
        }
        .task(id: [String(refresh), String(live && following), scope.state["revision"].text]) {
            if loaded && !(live && following) { return }
            await load()
        }
    }

    private func move(to cursor: OutputCursor) {
        start = cursor
        loaded = false
        output = ""
        refresh += 1
    }

    private func load() async {
        error = ""
        do {
            repeat {
                try Task.checkCancellation()
                guard scope.current else { return }
                let origin = start
                let advancing = live && following && loaded && more
                let cursor = advancing ? next : origin
                let input: J = ["kind": "history_page", "session_id": .string(sessionID),
                                "transcript_epoch": .string(epoch), "after_sequence": .int(cursor.sequence),
                                "limit_bytes": 65536]
                let page = try await scope.model.read("/api/operation", body: input)["result"]
                let (end, text) = try await cursor.render(page, epoch: epoch, final: !live)
                try Task.checkCancellation()
                guard scope.current, origin.sequence == start.sequence else { return }
                if advancing {
                    prior.append(origin)
                    start = cursor
                }
                next = end
                output = text
                more = page["has_more"].flag
                loaded = true
                guard live && following else { return }
                if !more {
                    try await Task.sleep(nanoseconds: 3_000_000_000)
                }
            } while !Task.isCancelled
        } catch {
            if Task.isCancelled { return }
            self.error = (error as? DesktopError ?? .stale).localizedDescription
        }
    }
}

@MainActor
private struct SessionFailures: View {
    @Environment(\.studio) private var studio
    let scope: SessionScope
    let agent: AgentSession
    private var session: J { agent.session }

    var body: some View {
        let failure = session["native_turn"]["failure"]
        let stop = session["failed_session_stop"]
        let pause = session["failure_stop_pause"]
        let canContinue = agent.task.isolatedTask && !agent.task["workflow"]["checkout_authorized"].flag
        if !failure.isNull {
            remedy(failure["kind"])
            Text("Check the saved output and any changes before continuing. Nothing was retried here.")
            StudioDisclosure("Provider details") {
                Text(verbatim: sessionDiagnostic("\(failure["provider_error"].text)\n\(failure["details"].text)\n\(failure["observed_at"].localTime) · \(failure["hook_event_id"].text)"))
                    .textSelection(.enabled)
            }
        }
        if !session["exit_code"].isNull || session.containsText("exit_status") || session.containsText("launch_error") || session.containsText("exit_reason") {
            StudioDisclosure("Launch and exit details") {
                Text(verbatim: sessionDiagnostic("Exit code \(session["exit_code"].valueLabel) · \(session["exit_status"].text)\n\(session["launch_error"].text)\n\(session["exit_reason"].text)"))
                    .textSelection(.enabled)
            }
        }
        if !pause.isNull {
            if pause["state"] == "finished" {
                Text(canContinue ? "The failed session stopped. Review Continue or Run next in Needs you. Provider holds still apply."
                     : "The failed session stopped. You can review its saved output.")
            } else {
                Text("Task advancement is paused while the service checks the stop. Open Needs you for recovery.")
            }
        }
        if !agent.isSetup && agent.currentTask && session["status"] == "running" && stop.identifiesRun(session)
            && stop["expected_task_version"] == agent.task["version"] && !stop["process_identity"].isNull
            && stop["process_identity"] == session["process_identity"] && !stop["failure_source"].isNull {
            Button("Stop failed session and pause task…") {
                var command = stop
                command["kind"] = "stop_failed_session"
                let effect = "Request a graceful stop for this session only. Other agents may finish. Advancement stays paused until an eligible continuation."
                scope.command(command, "Stop failed session and pause task", effect + "\n" + agent.details,
                              entity: "session", id: session.id) { result in
                    guard result["detail"].containsText("control_id"), result["version"].isNext(after: stop["expected_task_version"])
                    else { return nil }
                    switch result["state"].text {
                    case "stop_recovery_required": return "Pause reserved. Stop delivery is unconfirmed. Check the exit and recovery controls."
                    case "stop_requested", "stop_already_requested": return "Stop requested. Check the session exit before continuing."
                    default: return nil
                    }
                }
            }
        }
        ForEach(session["provider_failure_holds"].items, id: \.id) { hold in
            VStack(alignment: .leading, spacing: 6) {
                if !hold.identifiesRun(session) {
                    Text("This hold doesn’t match the current session start. Choose Check again to review it.")
                } else if hold["kind"] != failure["kind"] {
                    remedy(hold["kind"])
                }
                StudioBadge("Waiting for " + agent.providerName, .pending)
                Text(verbatim: hold["cause"].text).bold()
                Text(verbatim: hold["remedy"].text).foregroundColor(studio.muted)
                if hold.containsText("expires_at") {
                    Text(verbatim: "Argus Prime will wait until \(hold["expires_at"].localTime). Your provider may reset earlier or later.")
                }
                if canContinue || agent.isSetup {
                    Text("Check your provider’s limit first. Lifting this app hold won’t reset your quota. Approved work may continue and use credits.")
                    if canRelease(hold) {
                        Button("Lift Argus Prime hold…") { release(hold) }.desktopAction(.secondary)
                    } else if agent.isSetup {
                        Text("Wait for the session to stop and choose Check again. The hold must still match the current project setup.")
                    } else {
                        Text("Wait for the session to stop and choose Check again. The hold must still match this task.")
                    }
                } else {
                    Text(retiredCheckoutNotice)
                }
                StudioDisclosure("Hold details") {
                    Text(verbatim: "\(hold.id) · \(hold["created_at"].localTime) · \(hold["attribution"].label)\n\(hold["source"].label) \(hold["failure_hook_event_id"].text)\(hold["history_observation_id"].text)")
                        .textSelection(.enabled)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            .studioCard()
        }
    }

    @ViewBuilder private func remedy(_ kind: J) -> some View {
        switch kind.text {
        case "authentication_failed", "cloud_credential_error", "verification_required":
            Text(verbatim: "\(agent.providerName) could not verify your account.").font(.headline)
            Text("Sign in through the provider’s usual CLI on this Mac. Don’t enter credentials in the session. Verify the account in AI tools, then go back and choose Check again.")
            Button("Review sign-in in AI tools") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
        case "billing_error", "account_on_hold", "oauth_org_not_allowed":
            Text(verbatim: "\(agent.providerName) restricted this account · \(kind.label)").font(.headline)
            Text("Check billing or organization access with the provider. Signing in again may not remove the restriction.")
            Button("Review account in AI tools") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
        case "rate_limit", "usage_limit_exceeded":
            Text(verbatim: "\(agent.providerName) reported a usage limit.").font(.headline)
            Text("Check quota and reset times with the provider. Wait for capacity before resuming. A new request can use quota.")
            Button("Review usage in AI tools") { scope.model.openProviders(.usage) }.desktopAction(.navigation)
        case "overloaded", "server_error":
            Text(verbatim: "\(agent.providerName) is unavailable or busy. Wait and choose Check again before continuing.").font(.headline)
        default:
            Text(verbatim: "\(agent.providerName) reported an error · \(kind.label)").font(.headline)
        }
    }

    private func canRelease(_ hold: J) -> Bool {
        session.stopped && hold.identifiesRun(session) && hold.containsText("id") && hold["task_version"].revisionValid
            && (agent.isSetup || hold["task_version"] == agent.task["version"])
            && scope.state.permitsHoldRelease(releaseCommand(hold))
    }

    private func releaseCommand(_ hold: J) -> J {
        ["kind": "release_provider_failure_hold", "task_id": hold["task_id"],
         "attempt_id": hold["attempt_id"], "session_id": hold["session_id"],
         "hold_id": hold["id"], "expected_task_version": hold["task_version"]]
    }

    private func release(_ hold: J) {
        scope.command(releaseCommand(hold), "Lift Argus Prime hold", "Remove this hold in Argus Prime only. Your provider’s limit won’t change. Approved work may continue and use credits.\n\(agent.details)\nHold \(hold.id)",
                      entity: "provider_failure_hold", id: hold.id) { result in
            let version = result["version"]
            guard result["state"] == "released" ? version.isNext(after: hold["task_version"]) : version == hold["task_version"]
            else { return nil }
            switch result["state"].text {
            case "released": return "Hold removed. Review how to continue."
            case "already_released": return "The hold had already been released."
            case "expired": return "The cooldown had already expired."
            case "superseded": return "This hold no longer applies. Check the current session."
            default: return nil
            }
        }
    }
}

@MainActor
private struct SessionContinuation: View {
    let scope: SessionScope
    let agent: AgentSession
    @State private var message = ""
    private var session: J { agent.session }
    private var task: J { agent.task }
    private var actions: [J] {
        scope.state["continuation_actions"].items.filter { $0["binding"]["session_id"] == session["id"] }
    }
    private var held: Bool {
        scope.state["active_sessions"].items.contains {
            $0["attempt_id"] == session["attempt_id"] && (!$0["provider_failure_holds"].items.isEmpty
                || (!$0["failure_stop_pause"].isNull && $0["failure_stop_pause"]["state"] != "finished"))
        }
    }

    var body: some View {
        if held { Text("A provider hold or pending stop blocks continuation. Check the affected sessions.") }
        if agent.currentTask && task["workflow"]["family"] == "single_agent" {
            writerResume
        } else if !agent.isSetup {
            ForEach(actions.indices, id: \.self) { index in
                let action = actions[index]
                Text(verbatim: action["reason"].text)
                if action.containsText("accounting_note") {
                    Text(verbatim: action["accounting_note"].text).font(.callout)
                }
                if let input = launchInput(action) {
                    let title = launchTitle(input["kind"].text)
                    Button(title + "…") { launch(input, title) }.disabled(held)
                }
            }
        }
    }

    private var roleResume: J {
        ["kind": "role_resume", "session_id": session["id"], "expected_epoch": session["transcript_epoch"], "prompt": ""]
    }

    private func launchInput(_ action: J) -> J? {
        let binding = action["binding"]
        guard action["enabled"].flag, action["owner"] == "human", binding.belongsTo(session),
              session.containsText("transcript_epoch"), session["role"] != "final_verifier",
              agent.currentTask, !agent.isSetup, task.isolatedTask, !task["workflow"]["checkout_authorized"].flag
        else { return nil }
        switch (action["kind"].text, action["operation"].text) {
        case ("exact_resume", "restart_resume"):
            guard agent.currentTask, binding["expected_task_version"] == task["version"],
                  binding["project_id"] == agent.project["id"], binding["expected_project_version"] == agent.project["version"]
            else { return nil }
            return ["kind": "restart_resume", "session_ids": [session["id"]]]
        case ("exact_resume", "role_resume"):
            guard agent.currentTask, session.stopped, binding.identifiesRun(session),
                  binding["role"] == session["role"], session["validation_cell"] != "trip_runtime_probe" else { return nil }
            return roleResume
        default: return nil
        }
    }

    private func launchTitle(_ kind: String) -> String {
        switch kind {
        case "restart_resume": return "Resume after restart"
        default: return "Resume the stopped session"
        }
    }

    private func launch(_ input: J, _ title: String) {
        let profile = session["launch"]
        guard task["workflow"]["family"] != "single_agent",
              profile["provider"] == session["provider"], profile.containsText("provider", "model", "effort") else {
            scope.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        preflightTripResume(profile, model: scope.model, expectedVersion: profile["executable_version"].text) {
            submitLaunch(input, title, warning: $0)
        }
    }

    private func submitLaunch(_ input: J, _ title: String, warning: String) {
        let detail = "Resume this session with its existing permissions. This can use provider quota."
        scope.submit("/api/operation", input, title, [detail, warning, agent.details].filter { !$0.isEmpty }.joined(separator: "\n")) { result in
            if input["kind"] == "restart_resume" {
                guard result["selected_ids"] == [session["id"]] else { return nil }
                if result["queued_ids"] == [session["id"]] && result["outcomes"].items.isEmpty {
                    return "Restart queued. Waiting for checks and an available slot."
                }
                guard let outcome = result["outcomes"].items.first(where: { $0["session_id"] == session["id"] })
                else { return nil }
                switch outcome["state"].text {
                case "resumed": return "Session resumed. Check whether the agent is ready and received the request."
                case "queued_capacity", "queued", "admitting": return "Waiting for admission or capacity. A running process is unconfirmed."
                default: return "Restart outcome · " + outcome["state"].label + ". " + outcome["reason"].text
                }
            }
            guard result["attempt_id"] == session["attempt_id"], result["task_id"] == session["task_id"],
                  result["launch"]["role"] == session["role"],
                  result["session_id"] == session["id"], result["role_generation_id"] == session["role_generation_id"]
            else { return nil }
            return "Process started for session \(result["session_id"].text). Check startup, turn acceptance and verification separately."
        }
    }

    @ViewBuilder private var writerResume: some View {
        let workflow = task["workflow"]
        let run = workflow["run"]
        let resume = run["resume"]
        if task.isolatedTask && !workflow["checkout_authorized"].flag
            && resume["session_id"] == session["id"] && run["attempt_id"] == session["attempt_id"] {
            if session["role"] == "single_agent" && session.stopped && session["generation_status"] == "exited"
                && session.containsText("native_session_id", "transcript_epoch") && resume["resume_count"] == session["resume_count"]
                && resume.epoch == session.epoch && resume["available"].flag && run["available_actions"].items.contains("resume_run")
                && ["", "single_agent"].contains(workflow["preset"].text) && ["", "single_agent"].contains(run["preset"].text) {
                Text("Optional message for the agent · Resuming may use credits.")
                TextEditor(text: $message).frame(height: 74).accessibilityLabel("Resume message")
                    .protectEdits(scope.model, name: "resume message", when: !message.isEmpty)
                if message.utf8.count > 16384 { Text("Shorten the message to 16 KiB or less.") }
                Button("Resume agent…") {
                    let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
                    let command: J = ["kind": "resume_run", "task_id": task["id"], "attempt_id": run["attempt_id"],
                                      "expected_version": task["version"], "session_id": resume["session_id"],
                                      "transcript_epoch": resume["transcript_epoch"],
                                      "message": trimmed.isEmpty ? .null : .string(trimmed)]
                    scope.submit("/api/operation", ["kind": "workflow", "command": command], "Resume agent",
                                 "Continue this conversation with the reviewed message. This can use account quota and grants no new permission.\n\(agent.details)",
                                 onSuccess: { _ in message = "" }) { result in
                        let detail = result["detail"]
                        guard result["state"] == "resume_reserved", result["entity_kind"] == "session",
                              result["entity_id"] == resume["session_id"], result["version"].isNext(after: task["version"]),
                              detail["session_id"] == resume["session_id"], detail["attempt_id"] == run["attempt_id"],
                              detail["prior_transcript_epoch"] == resume["transcript_epoch"], detail["automatic"] == false,
                              detail["native_session_id"] == session["native_session_id"], detail["resume_ordinal"].isNext(after: session["resume_count"]),
                              !detail.epoch.isEmpty, detail.epoch != session.epoch else { return nil }
                        return "Resume requested. Check whether the new run started and received the message."
                    }
                }.desktopAction(.secondary).disabled(held || message.utf8.count > 16384)
            } else if resume.containsText("reason") {
                Text(verbatim: resume["reason"].text)
                Text("If the tool changed, check this agent again in Project setup. A new task can use the updated settings. This run keeps its earlier work.")
                Button("Project setup") { scope.model.openProjectSetup() }.desktopAction(.navigation)
            }
        }
    }
}

private func hasEffectiveRoleSetting(_ session: J, task: J) -> Bool {
    task["role_settings"].items.contains {
        $0["role"] == session["role"] && $0["effective_generation_id"] == session["role_generation_id"]
            && $0["revision"] == session["config_revision"]
    }
}

func canFreezeCheckpoint(session: J, task: J, state: J) -> Bool {
    let attempt = task["active_attempt"]
    let sessions = state["active_sessions"].items
    guard session["role"] == "implementer", session.stopped, session["generation_status"] == "exited",
          session.containsText("id", "task_id", "attempt_id", "role_generation_id"),
          session["task_id"] == task["id"], session["attempt_id"] == attempt["id"], attempt["phase"] == "implementation",
          session["has_newer_generation"].recordedFalse, let generation = session["generation"].number,
          session["config_revision"].number != nil, hasEffectiveRoleSetting(session, task: task),
          sessions.contains(session) else { return false }

    for writer in sessions where writer["attempt_id"] == attempt["id"] && writer["role"] == "implementer" {
        guard let number = writer["generation"].number, number <= generation else { return false }
        if state["recovery"].items.contains(where: {
            $0["state"] == "attention_required" && $0["attempt_id"] == attempt["id"] && $0["session_id"] == writer["id"]
        }) { return false }
        // Proven launch failures store only the failure reason, so projected exit quiescence defaults to zero.
        if number < generation && writer["status"] == "launch_failed" && writer["generation_status"] == "launch_failed" {
            continue
        }
        guard writer.stopped, ["exited", "replaced", "revoked"].contains(writer["generation_status"].text)
        else { return false }
    }
    return true
}

private func permissionFields(_ value: J, indent: String = "") -> String {
    func line(_ key: String, _ field: J) -> String {
        let nested = !field.fields.isEmpty || !field.items.isEmpty
        let prefix = indent + key + (nested ? "\n" : " · ")
        return prefix + permissionFields(field, indent: indent + "    ")
    }
    switch value {
    case .object(let fields):
        return fields.isEmpty ? "No fields" : fields.keys.sorted().map { line($0, value[$0]) }.joined(separator: "\n")
    case .array(let items):
        return items.isEmpty ? "No items" : items.enumerated().map { line("Item \($0.offset + 1)", $0.element) }.joined(separator: "\n")
    case .string(let text): return text.isEmpty ? "Empty text" : text
    case .null: return "Not supplied"
    case .int(let number): return String(number)
    case .double(let number): return String(number)
    case .bool(let yes): return yes ? "True" : "False"
    }
}

private func permissionBoundary(_ preview: J) -> String {
    let fields = [("command_family", "Executable family"), ("arguments", "Arguments"), ("registered_root", "Project root"),
                  ("native_session", "Native session"), ("worktree", "Worktree"), ("coverage", "Coverage"),
                  ("configuration_binding", "Configuration"), ("warning", "Warning")]
    return fields.compactMap { key, title in
        preview.containsText(key) ? "\(title) · \(preview[key].text)" : nil
    }.joined(separator: "\n")
}

private func permissionCommand(_ request: J) -> String? {
    let fields = ["command", "cmd", "argv"].compactMap { request["input"].fields[$0] }
    guard let command = fields.first, fields.allSatisfy({ $0 == command }) else { return nil }
    switch command {
    case .string(let text):
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              request["command_display"].isNull || request["command_display"] == command else { return nil }
        return text
    case .array(let arguments):
        guard request["provider"] == "codex", let first = arguments.first,
              !first.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              arguments.allSatisfy({ $0 == .string($0.text) }) else { return nil }
        if !request["command_display"].isNull {
            guard arguments.count == 3, ["-c", "-lc"].contains(arguments[1].text),
                  arguments[2] == request["command_display"] else { return nil }
        }
        // Keep argument boundaries, including empty arguments and shell flags.
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        guard let data = try? encoder.encode(arguments) else { return nil }
        return String(decoding: data, as: UTF8.self)
    default: return nil
    }
}

func sensitivePermissionText(_ text: String) -> Bool {
    let pattern = #"(?i)(?:\bbearer\s+\S+|(?:password|passwd|api[_-]?key|token|secret|authorization|cookie|credential)["']?\s*[:=·]\s*\S|--(?:password|token|api-key|secret)\s+\S|://[^/\s:]+:[^/\s]+@|-----BEGIN [^\n]*PRIVATE KEY-----|\b(?:sk-|gh[pousr]_)[a-z0-9_-]{20,})"#
    return text.range(of: pattern, options: .regularExpression) != nil
}

private func sessionDiagnostic(_ text: String) -> String {
    sensitivePermissionText(text) ? "Details hidden because they may contain credentials." : text
}

private let ruleRevocation = "To stop future matches, open Sessions → Needs you → Saved rules → Revoke rule. Earlier actions and provider permissions stay unchanged."

enum SessionAttention: Identifiable {
    case permission(J)
    case prompt(AgentSession)
    case serviceCheck(task: J, check: J)

    var id: [String] {
        switch self {
        case .permission(let request): return ["permission", request.id]
        case .prompt(let agent): return ["prompt", agent.id]
        case .serviceCheck(let task, let check): return ["check", task.id, check["attempt_id"].text, check["check_id"].text]
        }
    }

    fileprivate var isServiceCheck: Bool {
        if case .serviceCheck = self { return true }
        return false
    }

    private func hostItem(in items: [String: J]) -> J {
        func lookup(_ prefix: String, _ sourceID: J) -> J? {
            let key = prefix + sourceID.text
            guard sourceID.present, let item = items[key], item.id.utf8.elementsEqual(key.utf8),
                  item["category"].present else { return nil }
            return item
        }

        switch self {
        case .permission(let request):
            guard let item = lookup("permission_request:", request["id"]) else { return .null }
            let target = item["target"]
            guard target["project_id"].matchesIdentifier(request["project_id"]),
                  target["task_id"].matchesIdentifier(request["task_id"]),
                  target["attempt_id"].matchesIdentifier(request["attempt_id"]),
                  target["session_id"].matchesIdentifier(request["session_id"]) else { return .null }
            // A request can still be pending after exit, when the host routes it to session output.
            if target["kind"] == "session" {
                return target["role_generation_id"].matchesIdentifier(request["role_generation_id"]) ? item : .null
            }
            guard target["kind"] == "permission_request", target["request_id"].matchesIdentifier(request["id"]),
                  request["revision"].revisionValid, target["request_revision"] == request["revision"] else { return .null }
            return item
        case .prompt(let agent):
            guard let item = lookup("native_prompt:", agent.session["native_prompt"]["hook_event_id"]) else { return .null }
            let target = item["target"]
            let project = agent.isSetup ? agent.setup["fixture_project_id"] : agent.project["id"]
            guard target["kind"] == "session", target["project_id"].matchesIdentifier(project),
                  target["task_id"].matchesIdentifier(agent.session["task_id"]),
                  target["attempt_id"].matchesIdentifier(agent.session["attempt_id"]),
                  target["session_id"].matchesIdentifier(agent.session["id"]),
                  target["role_generation_id"].matchesIdentifier(agent.session["role_generation_id"]) else { return .null }
            return item
        case .serviceCheck:
            return .null
        }
    }

    static func ordered(state: J, tickets: [WorkspaceTicket], waiting: [J], prompts: [AgentSession], service: [J]) -> [Self] {
        guard !waiting.isEmpty || !prompts.isEmpty || !service.isEmpty else { return [] }
        let attention = TaskAttention(state: state, tickets: tickets)
        let items = Dictionary(state["attention"].items.map { ($0.id, $0) }, uniquingKeysWith: { _, _ in J.null })
        let byID = Dictionary(tickets.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var ranked = [(card: Self, rank: TaskAttentionRank, offset: Int)]()
        var rules = [Self]()

        func append(_ card: Self, task: String, project: String, fallback: TaskAttentionRank.Category, requested: Date?) {
            let ticket = byID[task].flatMap { $0.project.id == project ? $0 : nil }
            let item = card.hostItem(in: items)
            let base = attention.rank(item, ticket: ticket)
            // A task can have several waits. Only the card's own timestamp describes its age.
            let rank = TaskAttentionRank(category: item.isNull ? fallback : base.category, serviceHold: base.serviceHold,
                                         priority: base.priority, dependents: base.dependents, requested: requested ?? .distantFuture)
            ranked.append((card, rank, ranked.count))
        }

        // Keep the previous display order for exact ties, including independent waits on one task.
        for agent in prompts {
            append(.prompt(agent), task: agent.ownerTaskID, project: agent.project.id, fallback: .decision,
                   requested: agent.session["native_prompt"]["observed_at"].timestampDate)
        }
        for request in waiting {
            let owner = state.setupAgent(for: request)
            append(.permission(request), task: owner?.ownerTaskID ?? request["task_id"].text,
                   project: owner?.project.id ?? request["project_id"].text, fallback: .permission,
                   requested: request["created_at"].timestampDate)
        }
        for check in service {
            guard let task = state["tasks"].items.first(where: { $0["active_attempt"]["id"] == check["attempt_id"] }) else { continue }
            let card = Self.serviceCheck(task: task, check: check)
            if check.pendingServiceCheck {
                append(card, task: task.id, project: task["project_id"].text, fallback: .decision, requested: nil)
            } else {
                rules.append(card)
            }
        }
        return ranked.sorted {
            $0.rank == $1.rank ? $0.offset < $1.offset : $0.rank < $1.rank
        }.map(\.card) + rules
    }
}

@MainActor
private struct PermissionInbox: View {
    let scope: SessionScope
    let requests: [J]
    let checks: [J]
    let focused: Bool
    let terminalRequests: [AgentSession]
    let openPrompt: (AgentSession) -> Void
    private var setupSession: Bool { !scope.state.row("active_sessions", scope.sessionID)["setup_operation_id"].isNull }
    let openedSession: () -> Void

    var body: some View {
        let waiting = requests.filter { $0["actionable"].flag }
        let answered = requests.filter { !$0["actionable"].flag && !$0["native_resolution"].isNull }
        let decisions = requests.filter { !$0["actionable"].flag && $0["native_resolution"].isNull }
        let service = checks.filter { $0.pendingServiceCheck || !$0["authorization"]["matching_rule"].isNull }
        let cards = focused ? waiting.map(SessionAttention.permission) :
            SessionAttention.ordered(state: scope.state, tickets: scope.model.workspaceIndex.tickets,
                                     waiting: waiting, prompts: terminalRequests, service: service)
        if requests.isEmpty && focused {
            StudioBadge("Request changed", .pending)
            Text("Choose Check again, then open Needs you.")
        } else if waiting.isEmpty && !focused && terminalRequests.isEmpty
                    && !decisions.contains(where: { $0.permissionDeliveryPending })
                    && !service.contains(where: { $0["authorization"]["action_state"] == "actionable" }) {
            VStack(alignment: .leading, spacing: 8) {
                StudioBadge("No pending requests")
                Text("Check the agent’s terminal for provider prompts.")
            }.studioCard()
        }
        ForEach(Array(cards.enumerated()), id: \.element.id) { entry in
            switch entry.element {
            case .permission(let request):
                PermissionCard(scope: scope, request: request, openedSession: openedSession)
                    .id([request.id, request["revision"].valueLabel, request["session_id"].text])
            case .prompt(let agent):
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        Label(agent.session.promptTitle ?? "Waiting for a reply", systemImage: "terminal").font(.headline)
                        Text(verbatim: agent.session.roleKey.roleTitle + " · " + agent.providerName)
                        Text(verbatim: agent.isSetup ? agent.project["display_name"].text : agent.task["title"].text)
                            .font(.callout).foregroundColor(.secondary)
                    }
                    Spacer()
                    Button(agent.session.acceptsTerminalInput ? "Open terminal" : "View request") {
                        openPrompt(agent)
                    }.desktopAction(.primary)
                }.taskPanel()
            case .serviceCheck(let task, let check):
                if entry.offset == 0 || !cards[entry.offset - 1].isServiceCheck {
                    Text("Checks run by Argus Prime").font(.headline)
                    Text("Allowing a check gives the agent no additional access.")
                }
                ServiceCheckPermission(scope: scope, task: task, check: check)
                    .id([task.id, check["check_id"].text, check["scope_hash"].text, check["exact_command_hash"].text])
            }
        }
        if !focused {
            if !scope.sessionID.isEmpty && !setupSession {
                Text("Rules include this session and project rules for its role and provider. Choose All agents to see task checks and other sessions.").font(.callout)
            }
            if !setupSession { SavedPermissionRules(scope: scope) }
            history("Answered in the agent", answered)
            history("Recent decisions", decisions.filter { !$0.permissionDeliveryPending })
        }
    }

    private func history(_ title: String, _ rows: [J]) -> some View {
        StudioDisclosure("\(title) (\(rows.count))") {
            ForEach(rows, id: \.id) { request in PermissionCard(scope: scope, request: request, openedSession: openedSession) }
        }
    }
}

@MainActor
private struct SavedPermissionRules: View {
    let scope: SessionScope
    var request: J = .null

    private var rules: [J] {
        let sessions = scope.state["active_sessions"].items
        let selected = sessions.first { $0.id == scope.sessionID }
        let project = selected.map { scope.agent($0).project.id }
        return scope.state["permission_rules"].items.filter { rule in
            if !request.isNull {
                return rule["project_id"] == request["project_id"] && rule["actor"] == request["actor"]
                    && rule["provider"] == request["provider"]
                    && (rule["lifetime"] == "project" || rule["session_id"] == request["session_id"])
            }
            guard scope.projectID.isEmpty || rule["project_id"].text == scope.projectID else { return false }
            if !scope.sessionID.isEmpty {
                guard let selected, project == rule["project_id"].text, rule["actor"] == selected["role"],
                      rule["provider"] == selected["provider"] else { return false }
                return rule["lifetime"] == "project" || rule["session_id"].text == scope.sessionID
            }
            if scope.taskID.isEmpty || rule["lifetime"] == "project" { return true }
            return sessions.contains { $0["id"] == rule["session_id"] && $0["task_id"].text == scope.taskID }
                || scope.state["permission_requests"].items.contains {
                    $0["task_id"].text == scope.taskID && $0["session_id"] == rule["session_id"]
                }
        }
    }

    var body: some View {
        StudioDisclosure("Saved rules (\(rules.count))") {
            Text("Revoking a rule stops future matches. It can’t undo a command or change the provider’s own permissions.")
            if rules.isEmpty { Text("No rules shown for this selection. Choose All sessions to check other sessions and projects.") }
            ForEach(rules, id: \.id) { rule in ruleRow(rule) }
        }
    }

    private func ruleRow(_ rule: J) -> some View {
        let project = scope.state["projects"].items.first { $0["id"] == rule["project_id"] }
        let description = "\(project?["display_name"].text ?? rule["project_id"].text) · \(rule["actor"].label) · \(rule["provider"].text) · \(rule["lifetime"].label)"
        let boundary = permissionBoundary(rule["scope"])
        return VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text(verbatim: rule["display_family"].text).bold()
            Text(verbatim: description)
            Text(verbatim: boundary).textSelection(.enabled)
            Text(verbatim: "Used \(rule["use_count"].valueLabel) times · created \(rule["created_at"].localTime) · last used \(rule["last_used_at"].isNull ? "Never" : rule["last_used_at"].localTime)")
            StudioDisclosure("Rule details") {
                Text(verbatim: "Rule \(rule.id) · revision \(rule["revision"].valueLabel)").textSelection(.enabled)
            }.font(.caption)
            if rule["revoked_at"].isNull {
                Button("Revoke rule…") {
                    let input: J = ["kind": "revoke_permission_rule", "rule_id": rule["id"],
                                    "expected_revision": rule["revision"], "reason": ""]
                    let detail = "Stop future matches. This cannot undo a dispatched action or revoke native approvals.\n\(description)\n\(rule["display_family"].text)\n\(boundary)\nRule \(rule.id) · revision \(rule["revision"].valueLabel)"
                    scope.command(input, "Revoke rule", detail, entity: "permission_rule", id: rule.id) { result in
                        guard result["state"] == "revoked", result["version"].isNext(after: rule["revision"]),
                              result["detail"]["future_decisions_only"].flag else { return nil }
                        return "Rule revoked for future decisions. Earlier actions are unchanged."
                    }
                }.desktopAction(.destructive)
                .disabled(!rule.containsText("id", "project_id", "display_family") || !rule["revision"].revisionValid)
            } else {
                Text(verbatim: "Revoked \(rule["revoked_at"].localTime)")
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

extension J {
    func watchPermissions(for session: J) -> [J] {
        self["permission_requests"].items.filter {
            $0.belongsTo(session) && ($0["actionable"].flag || $0.permissionDeliveryPending)
        }.sorted { ($0["created_at"].text, $0.id) < ($1["created_at"].text, $1.id) }
    }

    // The snapshot lists recent requests only. Its per-run count also covers older ones.
    func hiddenDeliveries(for session: J) -> Int64 {
        guard let count = PermissionCoverage(session: session, in: self)?.deliveries else { return 0 }
        return max(0, count - Int64(watchPermissions(for: session).filter { $0.permissionDeliveryPending }.count))
    }
}

@MainActor
struct PermissionCard: View {
    @Environment(\.studio) private var studio
    @ObservedObject private var model: DesktopModel
    private let scope: SessionScope
    private let request: J
    private let openedSession: (() -> Void)?
    private let terminal: WatchTerminal?
    @State private var lifetime = ""
    @State private var showingRule = false
    @State private var sample = ""
    @State private var showingOutput = false

    init(scope: SessionScope, request: J, openedSession: (() -> Void)?, terminal: WatchTerminal? = nil) {
        model = scope.model
        self.scope = scope
        self.request = request
        self.openedSession = openedSession
        self.terminal = terminal
    }

    // The matching terminal hosts the only live controls while Watch shows it.
    private var shownInWatch: Bool {
        guard terminal == nil, agent.isSetup, scope.watchBinding(for: agent) != nil else { return false }
        return model.sessionTab == 0 || (model.sessionTab == nil && scope.sessionID.isEmpty && scope.target.isNull)
    }

    private var project: J {
        if agent.isSetup { return scope.state.setupAgent(for: request)?.project ?? .null }
        return scope.state.row("projects", request["project_id"].text)
    }
    private var task: J { scope.state["tasks"].items.first { $0["id"] == request["task_id"] } ?? .null }
    private var session: J { scope.state["active_sessions"].items.first { $0["id"] == request["session_id"] } ?? .null }
    private var agent: AgentSession { scope.agent(session) }
    private var folder: String { session["launch"]["cwd"].text }
    private var subject: String {
        let projectName = project.isNull ? "Project unavailable" : project["display_name"].text
        let taskName = task.isNull ? (agent.isSetup ? "Project setup" : "Task unavailable") : task["title"].text
        let provider = WorkspaceTicket.providerName(request["provider"].text)
        return "\(projectName) · \(taskName) · \(provider) · \(request["actor"].label)"
    }
    private var context: String {
        """
        Project \(request["project_id"].text) · ticket \(request["task_id"].text)
        Tool · \(request["tool_name"].text)
        Request \(request.id) · revision \(request["revision"].valueLabel)
        Session \(request["session_id"].text) · native \(request["native_session_id"].text)
        Attempt \(request["attempt_id"].text) · generation \(request["role_generation_id"].text)
        """
    }
    private var eligible: Bool {
        if let terminal, !terminal.offers(request, in: scope.state) { return false }
        if agent.isSetup { return scope.setupDecision(request) }
        return (terminal != nil || scope.model.page == .sessions) && scope.current && scope.model.terminalOwner.isEmpty
            && scope.model.state.row("permission_requests", request.id) == request
            && request["actionable"].flag && request["state"] == "pending" && request["native_resolution"].isNull
            && request["delivery_state"] == "not_reserved" && request["revision"].revisionValid
            && request.containsText("id", "project_id", "session_id", "task_id", "attempt_id", "role_generation_id", "native_session_id", "actor", "provider", "tool_name")
            && agent.live && agent.project.id == project.id && request.belongsTo(session)
            && ["cwd", "workdir"].allSatisfy({ key in
                request["input"].fields[key] == nil || request["input"][key].text == folder
            })
            && session["role"] == request["actor"] && session["provider"] == request["provider"]
            && session["native_session_id"] == request["native_session_id"]
            && (scope.sessionID.isEmpty || scope.sessionID == session.id)
            && scope.includes(project: project.id, task: request["task_id"].text)
    }
    private var workspaceAllowsApproval: Bool {
        let ownerID = agent.ownerTaskID
        if ownerID.isEmpty { return agent.isSetup }
        let owner = scope.state.row("tasks", ownerID)
        return owner.isolatedTask && !owner["workflow"]["checkout_authorized"].flag
    }
    private var scopes: [String] {
        guard !agent.isSetup else { return [] }
        return ["session", "project"].filter { key in
            let preview = request["family_preview"][key]
            guard preview["lifetime"].text == key, preview["arguments"] == "all",
                  preview["role"] == request["actor"], preview["provider"] == request["provider"],
                  preview.containsText("command_family", "coverage", "configuration_binding", "warning") else { return false }
            return key == "project" ? preview["registered_root"] == project["repository_path"] :
                preview["native_session"] == request["native_session_id"] && preview["worktree"].text == folder
        }
    }

    private var sensitive: Bool {
        ["input", "requested_access", "reason", "command_display"].contains {
            sensitivePermissionText(permissionFields(request[$0]))
        }
    }

    private var decisionLabel: String {
        if request["reserved_behavior"] == "deny", ["approved_once", "approved_rule"].contains(request["state"].text) {
            return "Approval recorded, but the service had to deny the command"
        }
        if !request["native_resolution"].isNull { return "Answered in the agent" }
        switch request["state"].text {
        case "approved_once": return "Allowed once"
        case "approved_rule": return "Allowed by rule"
        case "denied": return "Denied"
        case "expired": return "Request expired"
        default: return request["state"].label.capitalized
        }
    }

    private var matchesSession: Bool {
        request.containsText("project_id", "session_id", "task_id", "attempt_id", "role_generation_id", "native_session_id") &&
            request.belongsTo(session) && request["native_session_id"] == session["native_session_id"] &&
            request["provider"] == session["provider"] && request["actor"] == session["role"] && agent.project.id == project.id
    }

    var body: some View {
        if shownInWatch {
            Text("Answer this request under its terminal in Watch.")
        } else if terminal != nil {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                ScrollView {
                    details {
                        if eligible {
                            decisionNotes
                            ruleOptions
                        }
                    }
                }.frame(height: 10 * studio.codeLineHeight)
                if request["actionable"].flag, model.confirmation == nil {
                    pendingDecision { decisionButtons.disabled(model.busy) }
                }
            }
            .protectEdits(scope.model, name: "sample command", when: !sample.isEmpty)
        } else {
            details { pendingDecision { decisions } }
                .studioCard()
                .protectEdits(scope.model, name: "sample command", when: !sample.isEmpty)
        }
    }

    private func details<Choices: View>(@ViewBuilder _ choices: () -> Choices) -> some View {
        VStack(alignment: .leading, spacing: 9) {
            Text(verbatim: subject).font(.headline).accessibilityAddTraits(.isHeader)
            if request["actionable"].flag {
                StudioBadge("Command permission", .pending)
                Text(workspaceAllowsApproval ? "Allow this command?" : "Review this command").font(.title3.bold())
                if request["deadline_at"].timestampDate != nil {
                    Text(verbatim: "Answer by " + request["deadline_at"].localTime).font(.callout)
                }
                if eligible {
                    Text(verbatim: "Folder · " + folder).textSelection(.enabled)
                    if folder != project["repository_path"].text {
                        Text(verbatim: "Project · " + project["repository_path"].text).textSelection(.enabled)
                    }
                }
                commandPreview
                choices()
            } else {
                StudioBadge(decisionLabel, request.permissionDeliveryPending ? .pending : .neutral)
                StudioDisclosure("Review original request") { commandPreview }
            }
            audit
            if !request["actionable"].flag { receiptLinks }
        }
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var commandPreview: some View {
        if sensitive {
            Text(request["actionable"].flag
                 ? "The request may include a credential. Its contents are hidden. Deny it and ask for a command without credentials."
                 : "The request may include a credential. Its contents are hidden.")
        } else {
            if let command = permissionCommand(request) {
                Text(verbatim: "Command from " + request["tool_name"].text).bold()
                Text(verbatim: command).font(.body.monospaced()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(8)
                    .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: 8))
            } else {
                Text("The full command couldn’t be verified. You can’t allow it here.")
            }
            Text(verbatim: "Requested access · " + permissionFields(request["requested_access"])).textSelection(.enabled)
            if request.containsText("reason") { Text(verbatim: "Provider reason · " + request["reason"].text) }
            StudioDisclosure("Provider input") {
                Text(verbatim: permissionFields(request["input"])).font(.body.monospaced()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder private var receiptLinks: some View {
        if matchesSession {
            if let openedSession {
                Button("Open requesting session") {
                    guard matchesSession else { return }
                    if scope.open(.sessions, project: project.id, task: agent.ownerTaskID, session: session.id) {
                        openedSession()
                    }
                }.desktopAction(.navigation)
            }
            if !session.epoch.isEmpty {
                Button(showingOutput ? "Close saved output" : "Open saved output") {
                    showingOutput.toggle()
                }.desktopAction(.navigation)
                if showingOutput {
                    Text("Latest start of this session. Output may contain private text.").font(.callout)
                    OutputReader(scope: scope, sessionID: session.id, epoch: session.epoch, live: session["status"] == "running")
                        .id([session.id, session.epoch])
                }
            }
        } else if request.permissionDeliveryPending {
            Text("Argus Prime can’t confirm the original session. Check earlier recordings before continuing.")
            Text(verbatim: "Session " + request["session_id"].text).textSelection(.enabled)
            if let openedSession, session.isNull, !project.id.isEmpty, !task.id.isEmpty,
               task["project_id"].text == project.id, !request["session_id"].text.isEmpty {
                Button("Find saved output") {
                    if scope.open(.sessions, project: project.id, task: task.id, session: request["session_id"].text) {
                        openedSession()
                    }
                }.desktopAction(.navigation)
            }
        }
    }

    @ViewBuilder private func pendingDecision<Choices: View>(@ViewBuilder _ choices: @escaping () -> Choices) -> some View {
        if let deadline = request["deadline_at"].timestampDate {
            TimelineView(.explicit([Date.distantPast, deadline])) { _ in
                if Date() >= deadline {
                    StudioBadge("Request expired", .pending)
                    Text("Choose Check again to look for a new request.")
                } else if scope.model.pending != nil {
                    Text("Check request status before answering another request.")
                } else if terminal != nil, !model.terminalOwner.isEmpty {
                    Text("Choose Finish typing before answering.")
                } else if !eligible {
                    Text("The live session or request no longer matches. Choose Check again before deciding.")
                } else {
                    choices()
                }
            }
        } else {
            Text("The deadline is unavailable. Choose Check again before deciding.")
        }
    }

    @ViewBuilder private var audit: some View {
        let native = request["native_resolution"]
        if !native.isNull {
            Text(verbatim: "Answered in the agent · \(native["kind"].label) · \(native["observed_at"].localTime)")
        }
        if request.containsText("decision_kind") {
            let source = request["decision_actor"] == "authenticated_human" ? "You" : request["decision_actor"].label
            Text(verbatim: "\(source) · \(request["decided_at"].localTime)")
        }
        switch request["delivery_state"].text {
        case "not_reserved":
            if request.permissionDeliveryPending { Text("Response pending. Choose Check again before taking any further action.") }
        case "reserved": Text("Delivery is unconfirmed. Don’t answer again. Check saved output.")
        case "delivered": Text("Your reply reached the session. Check saved output for the outcome.")
        case "unknown": Text("We couldn’t confirm delivery. Don’t answer again. Check saved output.")
        case "expired": Text("The reply expired.")
        case "deny_required": Text("The service must deny the request. Delivery is unconfirmed. Don’t answer again.")
        case "not_delivered": Text("The response was not delivered.")
        default: Text("Response status unavailable.")
        }
        StudioDisclosure("Request and delivery details") {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: "\(context)\nRequested \(request["created_at"].localTime)")
                if request.containsText("decision_kind") {
                    Text(verbatim: "Decision · " + request["decision_kind"].label)
                }
                if !native.isNull { Text(verbatim: "Tool call \(native["tool_use_id"].text) · hook \(native["hook_event_id"].text)") }
                let reason = request["decision_reason"] == "matched active human-created command-family rule"
                    ? "Matched a user-created command-family rule" : request["decision_reason"].valueLabel
                Text(verbatim: "Decision reason · \(sessionDiagnostic(reason))\nMatching rule · \(request["matching_rule_id"].valueLabel)")
                Text(verbatim: "Reservation · \(request["reserved_behavior"].text) \(request["delivery_reserved_at"].localTime)\nDelivery · \(request["delivery_state"].label) \(request["delivered_at"].localTime)\(request["delivery_unknown_at"].localTime)\n\(sessionDiagnostic(request["delivery_reason"].text))")
            }.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        }.font(.callout)
    }

    private var reviewable: Bool { permissionCommand(request) != nil && !sensitive }

    @ViewBuilder private var decisions: some View {
        decisionNotes
        decisionButtons
        ruleOptions
    }

    @ViewBuilder private var decisionNotes: some View {
        Text(workspaceAllowsApproval ? "Allow once permits this command one time. Deny refuses it. Continuing may use credits." : retiredCheckoutNotice)
        if !request["native_correlation_available"].flag {
            Text("Argus Prime can’t confirm an answer given in the terminal. If you already answered, check the result before deciding here.")
        }
    }

    private var decisionButtons: some View {
        HStack {
            if workspaceAllowsApproval {
                Button("Allow once…") { decide("approve_once", "Allow once") }
                    .desktopAction(.primary).disabled(!reviewable)
            }
            Button("Deny…") { decide("deny", "Deny") }.desktopAction(.secondary)
            DesktopHelp("Command permission", "Review the command and all targets. A working folder doesn’t limit every effect. The provider can still refuse a command. This decision doesn’t approve a plan or accept changes.")
            if let openedSession {
                Button("Open requesting session") {
                    guard eligible, unexpired else { return }
                    if scope.open(.sessions, project: project.id, task: agent.ownerTaskID, session: session.id) {
                        openedSession()
                    }
                }.desktopAction(.navigation)
            }
        }
    }

    @ViewBuilder private var ruleOptions: some View {
        let canApprove = workspaceAllowsApproval
        if reviewable && !scopes.isEmpty {
            Divider()
            StudioDisclosure(canApprove ? "Allow matching commands in future…" : "Review matching commands", isExpanded: $showingRule) {
                rulePreview(canApprove: canApprove)
            }
        } else if reviewable && !agent.isSetup {
            Text("No lasting permission is available for this command.").foregroundColor(studio.muted)
            if request.containsText("family_unavailable_reason") {
                StudioDisclosure("Why a rule is unavailable") {
                    Text(verbatim: sessionDiagnostic(request["family_unavailable_reason"].text)).textSelection(.enabled)
                }
            }
        }
    }

    private func rulePreview(canApprove: Bool) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if canApprove {
                Text("A rule allows this command now and future matches without asking again. The executable can change. All arguments, flags and targets can change, including files outside this folder.")
            }
            Picker(canApprove ? "Allow for" : "Review scope", selection: $lifetime) {
                Text("Choose a scope").tag("")
                ForEach(scopes, id: \.self) { key in
                    Text(key == "project" ? "This project" : "This session").tag(key)
                }
            }
            if scopes.contains(lifetime) {
                let preview = request["family_preview"][lifetime]
                Text(verbatim: ruleEffect).bold()
                Text(verbatim: preview["command_family"].text).font(.body.monospaced()).textSelection(.enabled)
                Text("Only the same provider, role and compatible settings qualify. This can use account quota.")
                StudioDisclosure("Rule details") {
                    Text(verbatim: permissionBoundary(preview)).textSelection(.enabled)
                }
                Text(verbatim: ruleRevocation)
                if terminal == nil { SavedPermissionRules(scope: scope, request: request) }
                CoverageSample(scope: scope, request: request, lifetime: lifetime, sample: $sample)
                HStack {
                    Button("Cancel preview") {
                        guard sample.isEmpty || scope.model.canDiscardEdits() else { return }
                        sample = ""
                        lifetime = ""
                        showingRule = false
                    }.desktopAction(.secondary)
                    Spacer()
                    if canApprove {
                        Button(lifetime == "project" ? "Allow now and save project rule…" : "Allow now and save session rule…") {
                            decide("always_approve", lifetime == "project" ? "Allow and save project rule" : "Allow and save session rule")
                        }.desktopAction(.secondary)
                    }
                }
            }
        }.frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 6)
    }

    private var ruleEffect: String {
        lifetime == "project"
            ? "Applies across current and future managed checkouts of \(project["display_name"].text) until revoked."
            : "Applies only to this provider session in this checkout, including compatible resumes, until it ends or you revoke the rule."
    }

    private var unexpired: Bool {
        guard let deadline = request["deadline_at"].timestampDate, Date() < deadline else {
            scope.model.showError("This request expired or has no verified deadline. Choose Check again.")
            return false
        }
        return true
    }

    private func decide(_ decision: String, _ title: String) {
        guard eligible, unexpired,
              decision == "deny" || (workspaceAllowsApproval && reviewable) else { return }
        var pane: PermissionPane?
        if let terminal {
            guard PermissionPane.deliberateActivation else { return }
            pane = PermissionPane(terminal)
            guard pane?.admits(request, in: model.state) == true else {
                model.showError("Reconnect this terminal and bring it into view, then choose again. Nothing was sent.")
                return
            }
        }
        var input: J = ["kind": "decide_permission", "request_id": request["id"], "expected_revision": request["revision"],
                        "decision": .string(decision), "reason": ""]
        // The shared confirmation is journaled. Keep raw commands and provider input in the on-screen preview.
        let effect: String
        switch decision {
        case "always_approve":
            guard showingRule, scopes.contains(lifetime) else { return }
            input["lifetime"] = .string(lifetime)
            effect = [
                "Allow now and for future matches without asking again. The executable, flags and targets can change. This can use account quota.",
                ruleEffect, ruleRevocation, permissionBoundary(request["family_preview"][lifetime])
            ].joined(separator: "\n")
        case "approve_once":
            effect = "Allow the reviewed command once in this session. This can use account quota. No rule will be saved."
        case "deny":
            effect = "Refuse this command. The agent may need another way to continue. Saved rules stay unchanged."
        default: return
        }
        let detail = "\(subject)\nFolder · \(folder)\nAnswer by \(request["deadline_at"].localTime)\n\n\(effect)\n\n\(context)"
        scope.command(input, title, detail, entity: "permission_request", id: request.id, pane: pane,
                      onSuccess: { _ in lifetime = ""; sample = ""; showingRule = false }) { [input] result in
            guard let receipt = PermissionDecisionReceipt(command: input, result: result) else { return nil }
            let saved = receipt == .approvedRule ? " " + ruleRevocation : ""
            return "Decision recorded. Check delivery in Needs you. Execution is unconfirmed." + saved
        }
    }
}

@MainActor
private struct CoverageSample: View {
    let scope: SessionScope
    let request: J
    let lifetime: String
    @Binding var sample: String
    @State private var result: J = .null
    @State private var error = ""
    @State private var checking = false
    @State private var generation = 0

    var body: some View {
        HStack {
            TextField("Sample command without credentials", text: $sample)
                .onChange(of: [sample, lifetime, scope.state["revision"].text]) { _ in
                    generation += 1
                    result = .null
                    error = ""
                    checking = false
                }
            Button(checking ? "Checking…" : "Check sample") { preview() }
                .desktopAction(.secondary)
                .disabled(checking || sample.isEmpty || sample.utf8.count > 65536 || sensitivePermissionText(sample))
            DesktopHelp("Sample command", "Compare an example with the proposed rule. This sends it to the local service without running it or saving a rule.")
        }
        if sample.utf8.count > 65536 { Text("Shorten the sample to 64 KiB or less.") }
        if sensitivePermissionText(sample) { Text("Remove any credentials before checking this sample.") }
        if !error.isEmpty { Text(verbatim: error) }
        if !result.isNull {
            Text(verbatim: "\(result["status"].label.capitalized) · \(result["explanation"].text)\nRecorded request · \(result["recorded_state"].label)")
            let rules = result["saved_rules"].items
            ForEach(rules.indices, id: \.self) { index in
                let rule = rules[index]
                Text(verbatim: "\(rule["eligible"].flag ? "Eligible" : "Ineligible") rule \(rule["rule_id"].text) · \(rule["explanation"].text)")
            }
        }
    }

    private func preview() {
        guard scope.current, !sensitivePermissionText(sample), let deadline = request["deadline_at"].timestampDate,
              Date() < deadline else { error = "Check the request and sample again."; return }
        let input: J = ["request_id": request["id"], "expected_revision": request["revision"],
                        "command": .string(sample), "lifetime": .string(lifetime)]
        let origin = generation
        checking = true
        error = ""
        result = .null
        Task {
            defer { if generation == origin { checking = false } }
            do {
                let reply = try await scope.model.read("/api/permission-coverage", body: input)
                guard generation == origin, scope.current, input["command"].text == sample else { return }
                guard ["eligible", "ineligible", "unavailable"].contains(reply["status"].text),
                      reply.containsText("explanation", "recorded_state"), case .array(let rules) = reply["saved_rules"],
                      rules.allSatisfy({ $0.containsText("rule_id", "explanation") && ($0["eligible"] == true || $0["eligible"] == false) })
                else { throw DesktopError.invalid }
                result = reply
            } catch {
                if generation == origin { self.error = (error as? DesktopError ?? .stale).localizedDescription }
            }
        }
    }
}

@MainActor
private struct ServiceCheckPermission: View {
    let scope: SessionScope
    let task: J
    let check: J
    @State private var previewing = false
    private var authorization: J { check["authorization"] }
    private var preview: J { authorization["family_preview"] }
    private var project: J { scope.state["projects"].items.first { $0["id"] == task["project_id"] } ?? .null }
    private var sensitive: Bool { sensitivePermissionText(permissionFields(check["command"])) }
    private var workspaceAllowsApproval: Bool {
        check["attempt_id"].present && task.isolatedTask && !task["workflow"]["checkout_authorized"].flag
    }
    private var revocation: String {
        "In Sessions, clear any filters with All sessions. Open Needs you → Service checks. Choose Revoke service-check rule on a matching check."
    }
    private var reusable: Bool {
        !authorization["family"].flag && preview["source"] == "service_check" && preview["project_id"] == task["project_id"]
            && preview["lifetime"] == "project" && check["command"]["kind"] == "structured_argv"
            && preview["registered_root"] == project["repository_path"] && preview["repository_identity"] == project["repository_identity"]
            && preview.containsText("command_family", "arguments", "registered_root", "worktree", "coverage", "warning")
            && preview["current_arguments"] == check["command"]["arguments"]
    }
    private var subject: String {
        "\(project["display_name"].text) · \(task["title"].text)\nProject · \(project["repository_path"].text)"
    }
    private var bound: Bool {
        let attempt = task["active_attempt"]
        return scope.current && !project.isNull && authorization["source"] == "service_check"
            && attempt["phase"] == "checks" && attempt["id"] == check["attempt_id"]
            && attempt["selected_checks_revision"] == check["selected_revision"] && check["selected_revision"].revisionValid
            && attempt["candidate_hash"] == check["candidate_hash"] && check["required"].recordedTrue
            && check.containsText("check_id", "candidate_hash", "scope_hash", "exact_command_hash")
            && check["command"].containsText("cwd")
            && (check["command"].containsText("executable") || check["command"].containsText("shell"))
    }

    var body: some View {
        let rule = authorization["matching_rule"]
        VStack(alignment: .leading, spacing: 8) {
            Label("Project check", systemImage: "checklist").font(.headline)
            Text(verbatim: subject).font(.headline)
            if sensitive {
                Text("This check may include a credential. Review it in Needs you before continuing.")
            } else {
                if reusable { Text(verbatim: "Checkout · " + preview["worktree"].text).textSelection(.enabled) }
                Text(verbatim: permissionFields(check["command"])).font(.body.monospaced()).textSelection(.enabled)
            }
            StudioDisclosure("Check details") {
                Text(verbatim: "Candidate \(check["candidate_hash"].text) · selection \(check["selected_revision"].valueLabel)")
                    .font(.caption).textSelection(.enabled)
                Text(verbatim: authorization["coverage_explanation"].text)
                if authorization.containsText("family_unavailable_reason") {
                    Text(verbatim: sessionDiagnostic(authorization["family_unavailable_reason"].text))
                }
            }
            if bound && authorization["action_state"] == "actionable" && authorization["state"] == "pending" {
                let canApprove = workspaceAllowsApproval
                Text(canApprove
                     ? "Allow one check lets Argus Prime run this command once on this version. Deny blocks this check. Neither grants agent access."
                     : retiredCheckoutNotice)
                HStack {
                    if canApprove {
                        Button("Allow one check…") { decide("approved", "once", "Allow one check") }
                            .desktopAction(.primary).disabled(authorization["authorized"].flag || sensitive)
                    }
                    Button("Deny check…") { decide("denied", "once", "Deny check") }
                        .desktopAction(.secondary)
                }
                if reusable && !sensitive {
                    StudioDisclosure(canApprove ? "Allow future checks in this project…" : "Review check rule", isExpanded: $previewing) {
                        if canApprove {
                            Text("This covers future selected checks using this executable until revoked. Arguments and targets can change.")
                        }
                        Text(verbatim: permissionBoundary(preview)).textSelection(.enabled)
                        Text(verbatim: revocation)
                        if canApprove {
                            Button("Allow now and save project check rule…") { decide("approved", "family", "Allow and save project check rule") }
                                .desktopAction(.secondary)
                        }
                    }
                }
            } else if authorization["action_state"] == "actionable" && authorization["state"] == "pending" {
                Text("The check or task changed. Choose Check again before deciding.")
            }
            if rule["source"] == "service_check" && rule.containsText("display_family", "id") {
                Text(verbatim: "Saved service rule · \(rule["display_family"].text)")
                Button("Revoke service-check rule…") { revoke(rule) }.desktopAction(.destructive)
                    .disabled(!rule["revision"].revisionValid)
            }
            Button("Open checks in Needs you") { scope.open(.decisions, project: task["project_id"].text, task: task.id) }
                .desktopAction(.navigation)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .studioCard()
    }

    private func decide(_ decision: String, _ lifetime: String, _ title: String) {
        guard bound, authorization["action_state"] == "actionable", authorization["state"] == "pending",
              decision == "denied" || (workspaceAllowsApproval && !sensitive && !authorization["authorized"].flag),
              lifetime == "once" || (reusable && previewing) else { return }
        let input: J = ["kind": "trip", "action": "authorize_check", "attempt_id": check["attempt_id"],
                        "check_id": check["check_id"], "selected_revision": check["selected_revision"],
                        "exact_command_hash": check["exact_command_hash"], "scope_hash": check["scope_hash"],
                        "decision": .string(decision), "lifetime": .string(lifetime)]
        let boundary = lifetime == "family" ? "Future checks can change arguments and targets.\n" + revocation + "\n" + permissionBoundary(preview)
            : "Only this selected check on this candidate."
        let detail = "\(subject)\n\(boundary)\nCheck \(check["check_id"].text) · selection \(check["selected_revision"].valueLabel)\nCandidate \(check["candidate_hash"].text)\nFolder \(check["command"]["cwd"].text)"
        scope.command(input, title, detail, entity: "check_authorization", id: check["check_id"].text) { result in
            let receipt = result["detail"]
            guard result["state"].text == decision, receipt["attempt_id"] == check["attempt_id"],
                  receipt["exact_command_hash"] == check["exact_command_hash"], receipt["lifetime"].text == lifetime,
                  receipt["source"] == "service_check", (lifetime == "family") == receipt.containsText("matching_rule_id")
            else { return nil }
            return "Decision saved. Open Needs you to see whether the check ran and what it found."
        }
    }

    private func revoke(_ rule: J) {
        let input: J = ["kind": "trip", "action": "revoke_check_permission_rule",
                        "rule_id": rule["id"], "expected_revision": rule["revision"]]
        let detail = "\(subject)\nStop future matches for \(rule["display_family"].text). Previously reserved checks are unchanged.\nRule \(rule.id) · revision \(rule["revision"].valueLabel)"
        scope.command(input, "Revoke service-check rule", detail, entity: "check_permission_rule", id: rule.id) { result in
            guard result["version"].isNext(after: rule["revision"]), result["detail"]["source"] == "service_check",
                  result["state"] == "revoked", result["detail"]["future_reservations_only"].flag else { return nil }
            return "Service rule revoked for future reservations."
        }
    }
}
