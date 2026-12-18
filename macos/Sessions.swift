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
    var permissionDeliveryPending: Bool {
        !self["actionable"].flag && self["native_resolution"].isNull &&
            ["not_reserved", "reserved", "unknown", "deny_required"].contains(self["delivery_state"].text)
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

    func hasProbeReceipt(for role: J) -> Bool {
        self["probe_receipts"].items.contains {
            $0["role"] == role && $0["result"] == "success" && $0.containsText("capability_key", "adapter_hash")
        }
    }

    func probeConflict(role: J, attempt: J) -> Bool {
        let readers = ["explorer", "plan_reviewer", "code_reviewer", "final_verifier"]
        return self["sessions"].items.contains { row in
            row["attempt_id"] == attempt
                && ["launch_reserved", "running", "interrupt_requested", "recovery_required"].contains(row["status"].text)
                && ((role == "implementer" && readers.contains(row["role"].text))
                    || (readers.contains(role.text) && row["role"] == "implementer"))
        }
    }
}

private struct AgentSession: Identifiable {
    let session: J
    let task: J
    let setup: J
    let project: J
    var id: String { session.id }
    var isSetup: Bool { !session["setup_operation_id"].isNull }
    var ownerTaskID: String {
        guard isSetup else { return session["task_id"].text }
        return setup["runtime_admissions"].items.first {
            $0["id"] == session["runtime_admission_id"] && $0["project_id"] == project["id"]
        }?["task_id"].text ?? ""
    }
    var currentTask: Bool {
        !task.isNull && task["project_id"] == project["id"] && task["active_attempt"]["id"] == session["attempt_id"]
            && !task["archived"].flag && task["version"].revisionValid
            && !["done", "cancelled"].contains(task["lifecycle"].text)
    }
    var providerName: String {
        session["provider"] == "agy" ? "Antigravity (AGY)" : WorkspaceTicket.providerName(session["provider"].text)
    }
    var currentOwner: Bool {
        guard project.containsText("id", "repository_path") else { return false }
        if !isSetup { return currentTask }
        return setup.containsText("setup_operation_id", "validation_task_id")
            && setup["setup_operation_id"] == project["trip"]["setup_operation_id"]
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

    var promptMatches: Bool {
        let binding = session["native_prompt"]["dismissal"]
        return binding.isNull || (binding.identifiesRun(session)
            && binding["accepted_hook_event_id"] == session["native_turn"]["accepted_hook_event_id"])
    }

    func terminalFolder(_ identity: DesktopIdentity?) -> String? {
        let process = session["process_identity"]
        guard live, promptMatches,
              [id, session.epoch, session["role_generation_id"].text].allSatisfy({ UUID(uuidString: $0) != nil }),
              (process["pid"].number ?? 0) > 0, (process["process_group_id"].number ?? 0) > 0,
              process.containsText("native_start_marker", "observed_started_at") else { return nil }
        guard session["provider"] == "agy" else { return session["launch"]["cwd"].text }
        // AGY starts in the service's per-session folder. Its launch cwd is the separate checkout.
        guard let key = identity?.instanceKey, let root = UserDefaults.standard.string(forKey: "root.\(key)"),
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

@MainActor
private struct SessionScope {
    let model: DesktopModel
    let state: J
    let projectID: String
    let taskID: String
    let sessionID: String
    let target: J
    let identity: DesktopIdentity?

    init(_ model: DesktopModel) {
        self.model = model
        state = model.state
        projectID = model.projectID
        taskID = model.taskID
        sessionID = model.sessionID
        target = model.target
        identity = model.identity
    }

    var current: Bool {
        model.page == .sessions && !model.readOnly && model.identity == identity && identity != nil && !state.isNull
            && state["incarnation"].text == identity?.incarnation
            && state["revision"] == model.state["revision"] && model.target == target
            && model.projectID == projectID && model.taskID == taskID && model.sessionID == sessionID
    }

    func includes(project: String, task: String) -> Bool {
        (projectID.isEmpty || projectID == project) && (taskID.isEmpty || taskID == task)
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
        let setup = state["trip_setups"].items.first {
            !$0["setup_operation_id"].isNull && $0["setup_operation_id"] == session["setup_operation_id"]
        } ?? .null
        let owner = setup.isNull ? task["project_id"] : setup["project_id"]
        let project = state["projects"].items.first { $0["id"] == owner } ?? .null
        return AgentSession(session: session, task: task, setup: setup, project: project)
    }

    @discardableResult
    func open(_ page: DesktopPage, project: String, task: String = "", session: String = "") -> Bool {
        guard current, !model.busy, model.confirmation == nil, !model.ticketHasEdits,
              project.isEmpty || state["projects"].items.contains(where: { $0.id == project }),
              task.isEmpty || state["tasks"].items.contains(where: { $0.id == task && $0["project_id"].text == project })
        else { model.showError(DesktopError.stale.localizedDescription); return false }
        let active = state["active_sessions"].items.first { $0.id == session } ?? .null
        if page == .sessions && (session.isEmpty || (active["status"] == "running" && active["task_id"].text == task)) {
            if project == projectID && task == taskID && session == sessionID && target.isNull && !model.canDiscardEdits() {
                return false
            }
            model.openOverview(page, revision: state["revision"].text, project: project, task: task, session: session)
            return model.projectID == project && model.taskID == task && model.sessionID == session && model.target.isNull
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
                operationID: String = UUID().uuidString, onSuccess: ((J) -> Void)? = nil,
                receipt: @escaping (J) -> String?) {
        guard current, state == model.state else { model.showError(DesktopError.stale.localizedDescription); return }
        var body = input
        let id = J.string(operationID)
        if body["kind"] == "workflow" {
            body["command"]["operation_id"] = id
        } else if body["kind"] != "snapshot_freeze" {
            body["operation_id"] = id
        }
        model.submit(path, body: body, confirm: title, detail: detail, validate: { reply in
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
                 onSuccess: ((J) -> Void)? = nil, receipt: @escaping (J) -> String?) {
        submit("/api/command", input, title, detail, onSuccess: onSuccess) { result in
            guard result["entity_kind"].text == entity, result["entity_id"].text == id else { return nil }
            return receipt(result)
        }
    }
}

@MainActor
struct SessionsView: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        SessionBrowser(scope: SessionScope(model))
            .id(model.state["incarnation"].text)
    }
}

@MainActor
private struct SessionBrowser: View {
    let scope: SessionScope
    @State private var inbox = false
    @State private var search = ""
    @State private var otherRun = ""

    private var agents: [AgentSession] {
        scope.state["active_sessions"].items.map { scope.agent($0) }.filter { agent in
            let target = scope.target
            if target["kind"] == "session" && target["session_id"].text == agent.id {
                return target.belongsTo(agent.session) && target["project_id"].text == agent.project.id
                    && scope.includes(project: agent.project.id, task: agent.session["task_id"].text)
            }
            return scope.includes(project: agent.project.id, task: agent.ownerTaskID)
        }
    }

    private var requests: [J] {
        scope.state["permission_requests"].items.filter { request in
            guard scope.includes(project: request["project_id"].text, task: request["task_id"].text),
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
            PermissionCard(scope: scope, request: request, openedSession: inbox || focused || scope.sessionID.isEmpty ? { inbox = false } : nil)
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

    var body: some View {
        let selected = agents.first { $0.id == scope.sessionID }
        let focused = scope.target["kind"] == "permission_request"
        let waiting = requests.filter {
            $0["actionable"].flag && ($0["deadline_at"].timestampDate ?? .distantPast) > Date()
        }.count + checks.filter {
            $0["authorization"]["action_state"] == "actionable" && $0["authorization"]["state"] == "pending"
        }.count
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                if focused {
                    Text("Permission request").font(.headline)
                    Button("Approval inbox") {
                        scope.model.navigate(.sessions)
                        if scope.model.target.isNull { inbox = true }
                    }.desktopAction(.navigation)
                } else {
                    Picker("Sessions and approvals", selection: scope.model.guardedSelection($inbox)) {
                        Text("Agent sessions").tag(false)
                        Text("Approval inbox (\(waiting))").tag(true)
                    }.pickerStyle(.segmented).labelsHidden().frame(maxWidth: 370)
                }
                Spacer()
                if !scope.projectID.isEmpty || !scope.taskID.isEmpty || !scope.sessionID.isEmpty {
                    Button("All sessions") {
                        if scope.open(.sessions, project: ""), focused { inbox = true }
                    }.desktopAction(.navigation).help("Show all projects, agents and approvals")
                }
                Button(scope.model.refreshing ? "Checking…" : "Check again") { scope.model.refresh() }
                    .desktopAction(.secondary).disabled(scope.model.refreshing)
                    .help("Refresh session and permission status without sending a response")
                Button("Search history") {
                    if let selected, !selected.project.isNull, !selected.task.isNull, !selected.isSetup {
                        scope.open(.history, project: selected.project.id, task: selected.task.id, session: selected.id)
                    } else {
                        scope.model.navigate(.history)
                    }
                }.desktopAction(.navigation)
            }
            if !focused {
                selection(selected)
            }
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if scope.model.readOnly || scope.state.isNull {
                        Label("Session status unavailable", systemImage: "exclamationmark.triangle").font(.headline)
                        Text("Reconnect the service and choose Check again. Keep any edits here until it reconnects.")
                    } else if !scope.target.isNull, let item = scope.state["attention"].items.first(where: { $0["target"] == scope.target }) {
                        Text(verbatim: item["title"].text).font(.headline).accessibilityAddTraits(.isHeader)
                        Text(verbatim: item["reason"].text).fixedSize(horizontal: false, vertical: true)
                    }
                    receipts(requests, focused: focused)
                    if focused || inbox {
                        PermissionInbox(scope: scope, requests: requests, checks: checks, focused: focused) {
                            inbox = false
                        }
                    } else if let selected {
                        SessionDetail(scope: scope, agent: selected, requests: requests)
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
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.bottom)
            }
            .id([scope.projectID, scope.taskID, scope.sessionID, scope.target["kind"].text,
                 scope.target["request_id"].text, inbox ? "inbox" : "agent"])
        }
        .padding(14)
        .onChange(of: scope.target) { target in
            if target["kind"] == "session" { inbox = false }
        }
        .onChange(of: scope.sessionID) { _ in otherRun = "" }
    }

    @ViewBuilder private func selection(_ selected: AgentSession?) -> some View {
        HStack {
            Picker("Agent", selection: Binding(get: { scope.sessionID }, set: { scope.selectAgent($0) })) {
                Text("All agents in scope").tag("")
                if selected == nil && !scope.sessionID.isEmpty {
                    Text(verbatim: scope.sessionID).tag(scope.sessionID)
                }
                ForEach(agents) { item in Text(verbatim: item.name).tag(item.id) }
            }.lineLimit(1)
            if !scope.sessionID.isEmpty {
                Button("All agents") { scope.selectAgent("") }
            }
        }
    }

    private var sessionList: some View {
        let filtered = agents.filter { search.isEmpty || ($0.name + " " + $0.id + " " + $0.project["display_name"].text)
            .localizedCaseInsensitiveContains(search) }
        return VStack(alignment: .leading, spacing: 12) {
            TextField("Filter by agent, ticket, project or session", text: $search)
                .textFieldStyle(.roundedBorder)
            if search.isEmpty, !scope.model.task["active_attempt"].id.isEmpty {
                RunTimeline(state: scope.state, task: scope.model.task, selectedSessionID: "", onSelect: scope.selectAgent)
            }
            if let project = scope.state["projects"].items.first(where: { $0.id == scope.projectID }),
               let setup = scope.state["trip_setups"].items.first(where: {
                   $0["project_id"] == project["id"] && $0.containsText("setup_operation_id", "validation_task_id")
                       && $0["setup_operation_id"] == project["trip"]["setup_operation_id"]
               }) {
                SessionLaunches(scope: scope, project: project, setup: setup)
            }
            ForEach([true, false], id: \.self) { active in
                let rows = filtered.filter {
                    ["running", "launch_reserved", "interrupt_requested", "recovery_required"].contains($0.session["status"].text) == active
                }
                HStack {
                    Text(active ? "Current sessions" : "Earlier sessions").font(.headline)
                    Text("\(rows.count)").foregroundColor(.secondary)
                }
                if rows.isEmpty {
                    Text(search.isEmpty
                        ? (active ? "No sessions are active here. Open a ticket to review its next step." : "No earlier sessions in this selection.")
                        : "No matches. Clear the filter or choose All sessions.").foregroundColor(.secondary)
                }
                ForEach(rows) { item in
                    Button {
                        scope.selectAgent(item.id)
                    } label: {
                        HStack(spacing: 12) {
                            let role = item.session.roleKey
                            Image(systemName: RunRole.symbol(role)).foregroundColor(RunRole.color(role))
                                .frame(width: 34, height: 34)
                                .background(RunRole.color(role).opacity(0.12), in: RoundedRectangle(cornerRadius: 9))
                            VStack(alignment: .leading, spacing: 4) {
                                Text(verbatim: item.name).fontWeight(.medium)
                                Text(verbatim: "\(item.project["display_name"].text) · \(item.session["updated_at"].localTime)")
                                    .font(.caption).foregroundColor(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.right").foregroundColor(.secondary)
                        }.padding(10).background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 10))
                        .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.secondary.opacity(0.18)))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
            HStack {
                Button("Open Tickets") { scope.model.navigate(.tickets) }
                Button("Open project setup") { scope.model.navigate(.projects) }
                Button("Open Conversations") { scope.model.navigate(.conversations) }
            }
        }
    }
}

@MainActor
private struct SessionLaunches: View {
    let scope: SessionScope
    let project: J
    let setup: J

    private var profiles: [J] {
        setup["selected_profiles"].items.filter { $0["selection_state"] == "selected" }
    }

    private func compatible(_ role: J, profile: J) -> Bool {
        !profiles.contains {
            $0["role"] == role && $0["profile"].sameProfile(as: profile) &&
                ["unknown_version", "ambiguous_manifest", "manifest_invalid"]
                .contains($0["compatibility"]["status"].text)
        }
    }

    private var setupAttempt: J {
        guard scope.taskID.isEmpty else { return .null }
        if setup["state"] == "discovery" && setup["proposal_hash"].isNull && setup["manager_control"]["hold"].isNull {
            return setup["discovery_attempt_id"]
        }
        if setup["state"] == "probing" && setup.containsText("probe_authorized_at") {
            return setup["probe_attempt_id"]
        }
        return .null
    }

    private var admissions: [J] {
        setup["runtime_admissions"].items.filter {
            $0["project_id"] == project["id"] && $0.containsText("id", "scope_hash", "authorized_at")
                && (scope.taskID.isEmpty ? $0["task_id"].isNull : $0["task_id"].text == scope.taskID)
                && ["authorized", "running"].contains($0["state"].text)
        }
    }

    var body: some View {
        if !setupAttempt.text.isEmpty {
            ForEach(profiles, id: \.roleKey) { selection in
                let role = selection["role"]
                if (setup["state"] != "discovery" || role == "manager") && !setup.hasProbeReceipt(for: role)
                    && !setup["sessions"].items.contains(where: { $0["attempt_id"] == setupAttempt && $0["role"] == role }) {
                    launch(selection, attempt: setupAttempt)
                }
            }
        }
        ForEach(admissions, id: \.id) { admission in
            ForEach(admission["probes"].items, id: \.roleKey) { probe in
                if probe["state"] == "authorized" && probe["session_id"].isNull && probe.containsText("attempt_id") {
                    launch(probe, attempt: probe["attempt_id"], admission: admission)
                }
            }
        }
    }

    @ViewBuilder private func launch(_ selection: J, attempt: J, admission: J = .null) -> some View {
        let role = selection["role"]
        let profile = selection["profile"]
        let blocked = setup.probeConflict(role: role, attempt: attempt)
        let purpose = admission.isNull ? (setup["state"] == "discovery" ? "discovery" : "setup verification") : "runtime verification"
        let title = "Launch \(role.label) for \(purpose)"
        let config = "\(profile["provider"].text) · \(profile["model"].text) · \(profile["effort"].text)"
        let version = selection["executable_version"].text
        if !admission.isNull && version.isEmpty {
            Text("This verification has no recorded CLI version. Update the service and prepare the role again.")
        } else if compatible(role, profile: profile) && !role.text.isEmpty && profile.containsText("provider", "model", "effort") {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: "\(config) · attempt \(attempt.text)").font(.callout)
                Button(title + "…") {
                    var detail = "Start a fresh invocation using the approved profile. This can incur provider charges.\n\(project["display_name"].text) · \(config)\nAttempt \(attempt.text)"
                    let input: J
                    if admission.isNull {
                        input = ["kind": "trip_setup_dispatch", "attempt_id": attempt, "role": role]
                    } else {
                        input = ["kind": "runtime_probe_launch", "admission_id": admission["id"], "role": role]
                        detail += "\nPrepared CLI · \(version)\nAdmission \(admission.id) · scope \(admission["scope_hash"].text)"
                    }
                    preflightTripProbe(profile, model: scope.model, expectedVersion: version) {
                        scope.submit("/api/operation", input, title, detail) { result in
                            guard result["attempt_id"] == attempt, result["task_id"] == setup["validation_task_id"],
                                  result["launch"]["provider"] == profile["provider"], result["launch"]["model"] == profile["model"]
                            else { return nil }
                            return "Process started for session \(result["session_id"].text). Check readiness and turn acceptance separately."
                        }
                    }
                }.disabled(blocked)
                if blocked { Text("Wait for the conflicting reader or implementer to stop.") }
            }
        }
    }
}

@MainActor
private struct SessionDetail: View {
    let scope: SessionScope
    let agent: AgentSession
    let requests: [J]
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
                if !earlier && !agent.isSetup && !agent.task.isNull {
                    Button("Open ticket") {
                        let page: DesktopPage = agent.task["archived"].flag ? .tickets : .inbox
                        scope.model.openOverview(page, revision: scope.state["revision"].text,
                                                 project: agent.project.id, task: agent.task.id)
                    }
                    Button(agent.currentTask ? "Pause or recover…" : "Task controls…") {
                        scope.open(.decisions, project: agent.project.id, task: agent.task.id, session: session.id)
                    }.desktopAction(.navigation).help("Review pause, cancellation and recovery options in Decisions")
                }
            }
            if !earlier {
                ForEach(pending, id: \.id) { request in
                    PermissionCard(scope: scope, request: request, openedSession: nil)
                        .id([request.id, request["revision"].valueLabel])
                }
                let prompt = session["native_prompt"]
                if running && !prompt.isNull && (pending.isEmpty || prompt["kind"] != "permission_prompt") {
                    if awaitingDelivery {
                        Text("A terminal question is also visible. An earlier answer is unconfirmed. Check saved output first and don’t repeat an earlier decision.")
                    } else {
                        promptNotice(prompt)
                    }
                }
                SessionFailures(scope: scope, agent: agent)
                restartNotice
                ForEach(recoveryRecords, id: \.id) { record in recoveryRow(record) }
                if running || session["provider"] == "agy" {
                    SessionAccess(scope: scope, agent: agent, reviewingPermission: !pending.isEmpty || awaitingDelivery)
                } else if session["status"] == "exited" {
                    Text("This session ended. Check the saved output before deciding whether to resume. Resuming can use account quota.")
                } else if session["status"] == "recovery_required" {
                    Text("This session needs recovery. Check Diagnostics before starting more work.")
                }
                if latestAttempt {
                    RunTimeline(state: scope.state, task: agent.task, selectedSessionID: session.id, onSelect: scope.selectAgent)
                    RecentSessionActivity(state: scope.state, task: agent.task)
                }
                inspector
                status
            }
            GroupBox {
                VStack(alignment: .leading, spacing: 10) {
                    Text(earlier ? "Earlier start · Read only" : "Saved output").font(.headline)
                    Text(earlier ? "Select Latest to return to the session controls."
                         : "Recordings may contain private text. You can’t answer prompts here.").foregroundColor(.secondary)
                    RecordedOutput(scope: scope, sessionID: session.id, latest: session.epoch, running: running,
                                   selected: scope.model.guardedSelection($run))
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            if !earlier {
                if latestAttempt && agent.currentTask && agent.task["workflow"]["family"] != "single_agent" {
                    if scope.taskID == agent.task.id && scope.projectID == agent.project.id {
                        SessionGuidance(model: scope.model)
                    } else {
                        Button("Open ticket for manager guidance") {
                            scope.open(.sessions, project: agent.project.id, task: agent.task.id, session: session.id)
                        }
                    }
                }
                ownerControls
                SessionContinuation(scope: scope, agent: agent)
                if agent.currentTask && !agent.isSetup && agent.task["workflow"]["family"] != "single_agent" {
                    CheckpointSwitch(scope: scope, agent: agent)
                }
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
        DisclosureGroup("Launch permissions") {
            Text(verbatim: launch["permission_policy"].valueLabel).textSelection(.enabled)
                .font(.callout).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private var status: some View {
        let turn = session["native_turn"]
        let report = session["latest_invocation_report"]
        Text(verbatim: "Launch · \(session["launch_state"].label)     Readiness · \(session["readiness"].label)     Capture · \(session["capture_state"].label)")
        if session["launch"].containsText("executable_version") {
            Text(verbatim: "CLI used for this session · " + session["launch"]["executable_version"].text)
        }
        if turn.containsText("accepted_hook_event_id", "accepted_at") {
            Text(verbatim: "Latest confirmed turn accepted at \(turn["accepted_at"].localTime)")
        } else if session["provider"] != "agy" {
            Text("No turn acceptance is confirmed for this run. Output alone does not confirm delivery.")
        }
        if !report.isNull {
            Text(verbatim: "Report · \(report["outcome"].label) · \(report["created_at"].localTime). Verification and acceptance are separate.")
        } else if session["status"] == "exited" {
            Text("This run stopped without a recorded report. Inspect its output and the current recovery options.")
        }
        DisclosureGroup("Session details and observed usage") {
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

    @ViewBuilder private var restartNotice: some View {
        if let restart = scope.state["restart_candidates"].items.first(where: {
            $0["session_id"] == session["id"] && $0["attempt_id"] == session["attempt_id"]
                && $0["task_id"] == session["task_id"]
        }) {
            Text(verbatim: "After restart · " + restart["state"].label).font(.headline)
            Text(verbatim: restart["reason"].text)
            if !running {
                Text("Review this session in Diagnostics. Resuming can use account quota. An old terminal can’t reconnect it.")
                Button("Review restart in Diagnostics") { scope.model.navigate(.diagnostics) }.desktopAction(.navigation)
            }
        }
    }

    @ViewBuilder private func promptNotice(_ prompt: J) -> some View {
        let binding = prompt["dismissal"]
        let dismissed = prompt["dismissed"].flag
        if !agent.promptMatches {
            Text("This notice belongs to a different start of the session. Don’t answer it. Choose Check again.")
        } else if dismissed {
            Text("Notice dismissed. The provider may still be waiting for an answer.")
        } else {
            Text(verbatim: agent.providerName + " is waiting in its terminal.").font(.headline)
            Text("This question is in the terminal, separate from the Approval inbox.")
            switch prompt["kind"].text {
            case "permission_prompt":
                Text("Check the command, folder and duration there before deciding.")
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
            Text("Use Projects to stop or replace this setup session.")
            Button("Open project setup controls") {
                scope.open(.projects, project: project, session: session.id)
            }.disabled(project.isEmpty || agent.setup.isNull)
        } else if !agent.task.isNull {
            if agent.task["workflow"]["family"] == "single_agent" {
                Button("Review writer in Providers") { scope.model.openProviders(.writers) }.desktopAction(.navigation)
            } else {
                Button("Review role in Tickets") {
                    scope.open(.tickets, project: project, task: agent.task.id)
                }
            }
            if agent.currentTask && agent.task["workflow"]["family"] != "single_agent" && session["validation_cell"].isNull {
                Text(verbatim: "After a CLI update, open Workflow in Tickets and show role preparation. Check \(session.roleKey.replacingOccurrences(of: "_", with: " ")) and activate the verified override if requested. A replacement starts a new session.")
            }
            if session["role"] == "manager" {
                Text("Use the manager change controls in Decisions after verifying the requested profile.")
            } else if session["role"] == "final_verifier" {
                Text("Final verification always starts fresh.")
            }
        } else {
            Text("The ticket for this session is unavailable. Choose Check again or return to All sessions.")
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
        case .tools: return "Waiting for you in Antigravity · Role tools aren’t listed yet."
        case .reconnect: return "The role tools disconnected. Reconnect them in this session."
        case .handBack: return "The role tools are connected. Antigravity is waiting for keyboard control."
        case .conversation: return "Waiting for Antigravity to confirm the conversation. Check AGY session status again shortly."
        case .released: return "Antigravity received the task. It hasn’t confirmed a model request yet."
        case .accepted: return "Antigravity started a model request for this task."
        case .turnError: return "Antigravity reported an error. Review the saved output and any changes before continuing."
        case .mismatch: return "The conversation, folder or model didn’t match. Don’t answer that prompt. Review recovery for this session."
        case .earlyExit: return "Antigravity stopped before the service released the task."
        case .exited: return "Antigravity stopped after the service released the task. Check the saved output for results."
        case .unattached: return "The service can’t confirm a live connection. Review saved output and check again."
        case .stopping: return "Antigravity is stopping. Wait for it to finish before reviewing recovery."
        case .recovery: return "This session needs recovery. Review Diagnostics before continuing."
        case .failed: return "Antigravity couldn’t start. Check launch details and the installed version in Providers."
        case .unavailable: return "Session status is unavailable. Choose Check again, then check AGY session status."
        }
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
                if let folder = agent.terminalFolder(scope.identity), scope.current, scope.sessionID == agent.id {
                    if agy { startup }
                    if !agy || (checked == key && stage.canAttach) {
                        instructions(folder)
                        TerminalAccess(scope: scope, agent: agent, folder: folder,
                                       needsInput: waiting && !reviewingPermission && session.acceptsTerminalInput)
                    }
                } else {
                    Label("Terminal unavailable", systemImage: "exclamationmark.triangle").font(.headline)
                    Text("The service can’t verify this session or its folder. Don’t answer a prompt in another window. Choose Check again.")
                }
            } else if agy {
                startup
                Text("Use LLMRelay for recovery. Starting AGY yourself can’t reconnect this session. Resuming can use account quota.")
            }
            if (waiting || (agy && stage == .turnError)) && session["native_turn"]["failure"].isNull {
                DisclosureGroup("Sign-in or usage limits") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("If asked to sign in, use your provider’s usual CLI on this Mac. Keep credentials out of the agent session.")
                        Button("Review sign-in in Providers") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
                        Text("If you reached a limit, check the provider’s reset time. A new request can use quota.")
                        Button("Review usage in Providers") { scope.model.openProviders(.usage) }.desktopAction(.navigation)
                        Text("Go back to Sessions and choose Check again.")
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var startup: some View {
        if session.epoch.isEmpty || scope.sessionID != agent.id || (running && !agent.live) {
            Text("AGY session details are incomplete. Choose Check again before continuing.")
        } else {
            let checking = checked != key
            if !checking { Text(verbatim: stage.guidance).font(.headline) }
            HStack {
                Button(checking ? "Checking AGY…" : "Check AGY session status") { check += 1 }
                    .desktopAction(.secondary).disabled(checking)
                DesktopHelp("AGY session status", "This reads the local service’s report for this start of Antigravity. It sends no input and makes no model request.")
                if !checking && stage == .failed {
                    Button("Open Providers") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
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
        }
        let terminal = SurfaceStatus(session["cmux_surface"])
        if reviewingPermission {
            Text("Check the permission details above. Don’t repeat a decision in the terminal.")
        } else if waiting && session.acceptsTerminalInput {
            Text("Check the folder and what the agent wants to do before answering. Stop if the folder differs. Continuing can use account quota.")
            if agy && stage == .handBack && terminal != .controlling {
                Text("If you’ve already released the keyboard, choose Check AGY session status.")
            } else if terminal == .controlling {
                if agy && (stage == .tools || stage == .reconnect) {
                    Text("In AGY, press Esc to close the welcome card if shown. Enter /mcp. Once the role tools appear, press Esc to close the panel.")
                } else if agy && stage == .handBack {
                    Text("Close the /mcp panel with Esc if it’s still open.")
                } else {
                    Text("Review the prompt in cmux. Type only if that terminal confirms keyboard control.")
                }
                Text(agy
                     ? "Keep cmux open. Choose Release keyboard control here, then Check AGY session status."
                     : "When finished, choose Release keyboard control here, then Check again.")
            } else if terminal == .viewing && session["input_control"].isNull {
                Text("Check the prompt in cmux. To answer, choose Take keyboard control.")
            } else if terminal == .absent || terminal == .closed {
                Text("Choose Open in cmux to review the prompt. If no window appears, check that cmux is open and paired with the service.")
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
        case .absent: return "Opening the terminal starts in view-only mode."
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

@MainActor
private struct TerminalAccess: View {
    let scope: SessionScope
    let agent: AgentSession
    let folder: String
    let needsInput: Bool
    private var session: J { agent.session }
    private var surface: J { session["cmux_surface"] }
    private var status: SurfaceStatus { SurfaceStatus(surface) }

    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                if !session.acceptsTerminalInput {
                    Text("This session is view only. You can answer only the requests listed in the Approval inbox.")
                }
                if session.acceptsTerminalInput || status != .viewing {
                    Text(verbatim: status.explanation)
                }
                if !session["input_control"].isNull && status != .controlling {
                    Text("The service reports a keyboard owner. Release control there and choose Check again.").bold()
                }
                HStack {
                    if status == .unknown {
                        Button("Discard unknown reservation…") { request("cmux_discard_unknown", "Discard unknown reservation") }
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
                DisclosureGroup("Terminal details") {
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
        } label: { Label("Terminal access", systemImage: "terminal") }
    }

    private func request(_ kind: String, _ title: String, _ action: String = "") {
        guard scope.current, scope.sessionID == agent.id, agent.terminalFolder(scope.identity) == folder else {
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
        scope.submit("/api/operation", input, title, effect + "\nTerminal folder · " + folder + "\n" + agent.details) { result in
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
            case "recorded_output": return "No live connection was confirmed. Choose Read recorded output under Saved output."
            case "failed", "lost": return "No terminal was confirmed. Check cmux access and service pairing, then choose Check again."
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
                Label(showing ? "Close recorded output" : "Read recorded output", systemImage: "terminal")
                    .frame(maxWidth: .infinity, alignment: .leading).padding(10)
                    .foregroundColor(.white)
                    .background(Color(white: 0.12), in: RoundedRectangle(cornerRadius: 8))
            }
            .buttonStyle(.plain).disabled(selected.isEmpty && latest.isEmpty)
            Button(discovery ? "Looking for saved output…" : "Find earlier starts of this session") { discovery = true }
                .disabled(discovery).controlSize(.small)
            if runs.isEmpty { Text("Choose a saved start before reading output.").font(.callout) }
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
            DisclosureGroup("Output details") {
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
            if live { Toggle("Follow new recordings", isOn: $following) }
            if !error.isEmpty { Text(verbatim: error).foregroundColor(.orange) }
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
    let scope: SessionScope
    let agent: AgentSession
    private var session: J { agent.session }

    var body: some View {
        let failure = session["native_turn"]["failure"]
        let stop = session["failed_session_stop"]
        let pause = session["failure_stop_pause"]
        if !failure.isNull {
            remedy(failure["kind"])
            Text("Check the saved output and any changes before continuing. Nothing was retried here.")
            DisclosureGroup("Provider details") {
                Text(verbatim: sessionDiagnostic("\(failure["provider_error"].text)\n\(failure["details"].text)\n\(failure["observed_at"].localTime) · \(failure["hook_event_id"].text)"))
                    .textSelection(.enabled)
            }
        }
        if !session["exit_code"].isNull || session.containsText("exit_status") || session.containsText("launch_error") || session.containsText("exit_reason") {
            DisclosureGroup("Launch and exit details") {
                Text(verbatim: sessionDiagnostic("Exit code \(session["exit_code"].valueLabel) · \(session["exit_status"].text)\n\(session["launch_error"].text)\n\(session["exit_reason"].text)"))
                    .textSelection(.enabled)
            }
        }
        if !pause.isNull {
            Text(pause["state"] == "finished"
                 ? "The failed session stopped. Review Continue or Run next in Decisions. Provider holds still apply."
                 : "Task advancement is paused while the service checks the stop. Use Decisions for recovery.")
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
            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    if !hold.identifiesRun(session) {
                        Text("This hold doesn’t match the current session start. Choose Check again to review it.")
                    } else if hold["kind"] != failure["kind"] {
                        remedy(hold["kind"])
                    }
                    Text(verbatim: "Provider hold · \(hold["cause"].text)").bold()
                    Text(verbatim: hold["remedy"].text)
                    if hold.containsText("expires_at") {
                        Text(verbatim: "LLMRelay cooldown until \(hold["expires_at"].localTime). The provider may use a different reset time.")
                    }
                    Text("Existing work stays saved. After release, previously approved work may continue and use account quota.")
                    if session.stopped && hold.identifiesRun(session) && hold.containsText("id")
                        && hold["task_version"].revisionValid && (agent.task.isNull || hold["task_version"] == agent.task["version"]) {
                        Button("Release provider hold…") { release(hold) }
                    } else {
                        Text("Wait for the session to stop and choose Check again. The hold must still match this ticket.")
                    }
                    DisclosureGroup("Hold details") {
                        Text(verbatim: "\(hold.id) · \(hold["created_at"].localTime) · \(hold["attribution"].label)\n\(hold["source"].label) \(hold["failure_hook_event_id"].text)\(hold["history_observation_id"].text)")
                            .textSelection(.enabled)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder private func remedy(_ kind: J) -> some View {
        switch kind.text {
        case "authentication_failed", "cloud_credential_error", "verification_required":
            Text(verbatim: "\(agent.providerName) could not verify your account.").font(.headline)
            Text("Check sign-in in the provider’s usual CLI on this Mac. Don’t enter credentials in the session. Verify the account in Providers, then go back and choose Check again.")
            Button("Review sign-in in Providers") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
        case "billing_error", "account_on_hold", "oauth_org_not_allowed":
            Text(verbatim: "\(agent.providerName) restricted this account · \(kind.label)").font(.headline)
            Text("Check billing or organization access with the provider. Signing in again may not remove the restriction.")
            Button("Review account in Providers") { scope.model.openProviders(.overview) }.desktopAction(.navigation)
        case "rate_limit", "usage_limit_exceeded":
            Text(verbatim: "\(agent.providerName) reported a usage limit.").font(.headline)
            Text("Check quota and reset times with the provider. Wait for capacity before resuming. A new request can use quota.")
            Button("Review usage in Providers") { scope.model.openProviders(.usage) }.desktopAction(.navigation)
        case "overloaded", "server_error":
            Text(verbatim: "\(agent.providerName) is unavailable or busy. Wait and choose Check again before continuing.").font(.headline)
        default:
            Text(verbatim: "\(agent.providerName) reported an error · \(kind.label)").font(.headline)
        }
    }

    private func release(_ hold: J) {
        let command: J = ["kind": "release_provider_failure_hold", "task_id": hold["task_id"],
                          "attempt_id": hold["attempt_id"], "session_id": hold["session_id"],
                          "hold_id": hold["id"], "expected_task_version": hold["task_version"]]
        scope.command(command, "Release provider hold", "Remove only this hold. Previously approved work can continue and use account quota.\n\(agent.details)\nHold \(hold.id)",
                      entity: "provider_failure_hold", id: hold.id) { result in
            let version = result["version"]
            guard result["state"] == "released" ? version.isNext(after: hold["task_version"]) : version == hold["task_version"]
            else { return nil }
            switch result["state"].text {
            case "released": return "Hold released. Review available continuation controls separately."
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
    private var setup: J { agent.setup }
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
        } else {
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
            if setupResumeAvailable && !actions.contains(where: { $0["kind"] == "exact_resume" || $0["binding"].containsText("rejection_event_id") }) {
                Button("Resume setup session…") { launch(roleResume, "Resume setup session") }.disabled(held)
            }
        }
    }

    private var roleResume: J {
        ["kind": "role_resume", "session_id": session["id"], "expected_epoch": session["transcript_epoch"], "prompt": ""]
    }

    private var setupResumeAvailable: Bool {
        guard agent.isSetup, !setup.isNull, session.stopped, session.containsText("native_session_id", "transcript_epoch"),
              session["role"] != "final_verifier", session["resume_count"] == 0,
              setup["setup_operation_id"] == agent.project["trip"]["setup_operation_id"],
              setup["validation_task_id"] == session["task_id"],
              !setup["recoveries"].items.contains(where: { $0["session_id"] == session["id"] }),
              !setup.probeConflict(role: session["role"], attempt: session["attempt_id"]),
              !setup.hasProbeReceipt(for: session["role"]) else { return false }
        let discovery = session["validation_cell"] == "trip_setup_discovery" && setup["state"] == "discovery"
            && setup["discovery_attempt_id"] == session["attempt_id"] && setup["manager_control"]["hold"].isNull
        let probe = session["validation_cell"] == "trip_setup_probe" && setup["state"] == "probing"
            && setup["probe_attempt_id"] == session["attempt_id"]
        guard discovery || probe, let latest = setup["sessions"].items.last(where: {
            $0["role"] == session["role"] && $0["attempt_id"] == session["attempt_id"]
        }), latest.id == session.id, latest["has_native_session"].recordedTrue else { return false }
        let compatibility = setup["selected_profiles"].items.first { $0["role"] == session["role"] }?["compatibility"] ?? .null
        if compatibility["status"] == "evidence_stale" {
            return compatibility["observed_version"].isNull && compatibility["missing_evidence"] == ["exact_selected_profile_observation"]
        }
        return !["unknown_version", "ambiguous_manifest", "manifest_invalid", "contract_changed"].contains(compatibility["status"].text)
    }

    private func launchInput(_ action: J) -> J? {
        let binding = action["binding"]
        guard action["enabled"].flag, action["owner"] == "human", binding.belongsTo(session),
              session.containsText("transcript_epoch"), session["role"] != "final_verifier",
              (agent.currentTask || (agent.isSetup && !setup.isNull)) else { return nil }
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
        case ("exact_resume", "runtime_probe_resume"):
            guard session.stopped, binding.identifiesRun(session), binding.containsText("runtime_admission_id", "role"),
                  !setup.probeConflict(role: binding["role"], attempt: binding["attempt_id"]),
                  binding["runtime_admission_id"] == session["runtime_admission_id"], binding["role"] == session["role"]
            else { return nil }
            return ["kind": "runtime_probe_resume", "admission_id": binding["runtime_admission_id"], "role": binding["role"]]
        case ("fresh_accounted_retry", "trip_setup_dispatch"):
            guard agent.isSetup, binding.identifiesRun(session), binding["role"] == session["role"],
                  setup["setup_operation_id"] == agent.project["trip"]["setup_operation_id"],
                  setup["validation_task_id"] == session["task_id"], binding["config_revision"] == session["config_revision"],
                  !setup.probeConflict(role: binding["role"], attempt: binding["attempt_id"]),
                  binding["resume_count"] == session["resume_count"], binding.containsText("rejection_event_id") else { return nil }
            return ["kind": "trip_setup_dispatch", "attempt_id": binding["attempt_id"], "role": binding["role"],
                    "fresh_resume_rejection": binding]
        default: return nil
        }
    }

    private func launchTitle(_ kind: String) -> String {
        switch kind {
        case "restart_resume": return "Resume after restart"
        case "runtime_probe_resume": return "Resume verification"
        case "trip_setup_dispatch": return "Start a fresh setup session"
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
        if input["kind"] == "runtime_probe_resume" {
            let version = profile["executable_version"].text
            guard !version.isEmpty else { return scope.model.showError(DesktopError.stale.localizedDescription) }
            preflightTripProbe(profile, model: scope.model, expectedVersion: version) { submitLaunch(input, title, warning: "") }
        } else if input["kind"] == "trip_setup_dispatch" {
            preflightTripProbe(profile, model: scope.model) { submitLaunch(input, title, warning: "") }
        } else {
            preflightTripResume(profile, model: scope.model, expectedVersion: profile["executable_version"].text) {
                submitLaunch(input, title, warning: $0)
            }
        }
    }

    private func submitLaunch(_ input: J, _ title: String, warning: String) {
        let fresh = input["kind"] == "trip_setup_dispatch"
        let detail = fresh ? "Start a new paid invocation with the reviewed profile. This uses another call." :
            "Request this retained session under its existing permissions. The service checks eligibility before launch. This can use provider quota."
        scope.submit("/api/operation", input, title, [detail, warning, agent.details].filter { !$0.isEmpty }.joined(separator: "\n")) { result in
            if input["kind"] == "restart_resume" {
                guard result["selected_ids"] == [session["id"]] else { return nil }
                if result["queued_ids"] == [session["id"]] && result["outcomes"].items.isEmpty {
                    return "The restart is queued. Check admission and readiness separately."
                }
                guard let outcome = result["outcomes"].items.first(where: { $0["session_id"] == session["id"] })
                else { return nil }
                switch outcome["state"].text {
                case "resumed": return "The session resumed. Check readiness and turn acceptance separately."
                case "queued_capacity", "queued", "admitting": return "Waiting for admission or capacity. A running process is unconfirmed."
                default: return "Restart outcome · " + outcome["state"].label + ". " + outcome["reason"].text
                }
            }
            guard result["attempt_id"] == session["attempt_id"], result["task_id"] == session["task_id"],
                  result["launch"]["role"] == session["role"],
                  fresh || (result["session_id"] == session["id"] && result["role_generation_id"] == session["role_generation_id"])
            else { return nil }
            return "Process started for session \(result["session_id"].text). Check startup, turn acceptance and verification separately."
        }
    }

    @ViewBuilder private var writerResume: some View {
        let workflow = task["workflow"]
        let run = workflow["run"]
        let resume = run["resume"]
        if resume["session_id"] == session["id"] && run["attempt_id"] == session["attempt_id"] {
            if session["role"] == "single_agent" && session.stopped && session["generation_status"] == "exited"
                && session.containsText("native_session_id", "transcript_epoch") && resume["resume_count"] == session["resume_count"]
                && resume.epoch == session.epoch && resume["available"].flag && run["available_actions"].items.contains("resume_run")
                && ["", "single_agent"].contains(workflow["preset"].text) && ["", "single_agent"].contains(run["preset"].text) {
                Text("Resuming this agent can use account quota. Add a message if needed.")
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
                        return "The resume was reserved. Check the new run for startup and turn acceptance."
                    }
                }.disabled(held || message.utf8.count > 16384)
            } else if resume.containsText("reason") {
                Text(verbatim: resume["reason"].text)
                Text("If the CLI changed, review the writer and configuration in Providers. Replacing the proof requires a new task. This run keeps its recorded work.")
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

private func isEffectiveGeneration(_ session: J, task: J, state: J) -> Bool {
    if hasEffectiveRoleSetting(session, task: task) { return true }
    return session["role"] == "implementer" && state["trip_lanes"].items.contains {
        $0["id"] == session["lane_id"] && $0["attempt_id"] == task["active_attempt"]["id"]
            && $0["effective_generation_id"] == session["role_generation_id"]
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

enum CheckpointHandoff {
    static func draft(task: J, session: J, snapshot: J, checks: [J]) -> String {
        let attempt = task["active_attempt"]
        let hash = snapshot["manifest_hash"]
        guard !attempt.id.isEmpty, attempt["id"] == session["attempt_id"],
              attempt["id"] == snapshot["attempt_id"], !hash.text.isEmpty else { return "" }
        let role = desktopWords(session["role"].text).capitalized
        let goal = String(task["title"].text.prefix(512))
        let outcome = session["latest_invocation_report"]["outcome"].text
        var lines = ["Task · \(goal)", "Continue as \(role) · \(desktopWords(attempt["phase"].text))",
                     "Verified checkpoint · \(hash.text)"]
        if !outcome.isEmpty { lines.append("Latest reported outcome · \(desktopWords(outcome))") }
        let required = checks.filter {
            $0["attempt_id"] == attempt["id"] && $0["required"].flag &&
                $0["selected_revision"].number != nil && $0["selected_revision"] == attempt["selected_checks_revision"]
        }
        if !required.isEmpty {
            let outstanding = required.filter {
                $0["candidate_hash"] != hash || !passedCheck($0["latest_run"], hash)
            }
            lines.append("Required checks without a current pass on this snapshot · \(outstanding.count) of \(required.count)")
        }
        lines.append("Next step · Review the saved checkpoint and continue the assigned phase within its approved scope.")
        return lines.joined(separator: "\n")
    }
}

@MainActor
private struct CheckpointSwitch: View {
    let scope: SessionScope
    let agent: AgentSession
    @State private var handoff = ""
    @State private var initialHandoff = ""
    @State private var snapshotID = ""
    @State private var checkedRevision = ""
    @State private var verifiedSnapshot = ""
    @State private var checking = false
    @State private var notice = ""
    private var session: J { agent.session }
    private var task: J { agent.task }
    private var role: String { session["role"].text }
    private var attempt: J { task["active_attempt"] }
    private var revision: String { scope.state["revision"].text }
    private var settings: [J] { task["role_settings"].items.filter { $0["role"].text == role } }
    private var requested: J {
        settings.max { ($0["revision"].number ?? -1) < ($1["revision"].number ?? -1) } ?? .null
    }
    private var intents: [J] {
        scope.state["switches"].items.filter {
            $0["attempt_id"] == attempt["id"] && ($0["old_generation_id"] == session["role_generation_id"]
                || $0["new_generation_id"] == session["role_generation_id"])
        }
    }

    private var kind: String? {
        guard session["has_newer_generation"].recordedFalse, session["generation_status"] == session["status"],
              session["status"] == "running" || session.stopped,
              ["running", "held", "needs_input"].contains(attempt["status"].text),
              ["in_progress", "validation", "awaiting_review"].contains(task["lifecycle"].text),
              !intents.contains(where: { !["dispatched", "completed", "cancelled", "rejected", "superseded", "recovery_required"].contains($0["state"].text) }),
              let requestedRevision = requested["revision"].number, let current = session["config_revision"].number,
              requestedRevision > current else { return nil }
        guard isEffectiveGeneration(session, task: task, state: scope.state) else { return nil }
        switch (role, attempt["phase"].text) {
        case ("implementer", "implementation"): return "checkpoint"
        case ("plan_reviewer", "plan_review"): return "plan"
        case ("code_reviewer", "code_review"), ("code_reviewer", "checks"),
             ("final_verifier", "final_review"), ("final_verifier", "manager_handoff"): return "candidate"
        default: return nil
        }
    }

    private func snapshots(_ kind: String) -> [J] {
        task["snapshots"].items.filter { row in
            guard row["complete"].recordedTrue, row["attempt_id"] == attempt["id"], row["kind"].text == kind,
                  row.containsText("id", "manifest_hash"), row["workspace_hash"] == row["manifest_hash"] else { return false }
            if role == "implementer" {
                return row["source_role_generation_id"] == session["role_generation_id"]
                    && row["source_settings_revision"] == session["config_revision"]
            }
            let review = role == "final_verifier" ? "final" : (kind == "plan" ? "plan" : "code")
            return task["reviews"].items.contains {
                $0["role_generation_id"] == session["role_generation_id"] && $0["kind"].text == review
                    && $0["candidate_hash"] == row["manifest_hash"]
                    && ["delivered", "ambiguous", "finished"].contains($0["delivery_state"].text)
            }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            controls
            if handoff != initialHandoff && (kind == nil || checkedRevision != revision || verifiedSnapshot.isEmpty) {
                Text("The checkpoint needs review. Copy your edits before choosing a different checkpoint.")
                Text(verbatim: handoff).textSelection(.enabled)
            }
        }.protectEdits(scope.model, name: "checkpoint handoff", when: handoff != initialHandoff)
    }

    @ViewBuilder private var controls: some View {
        ForEach(intents, id: \.id) { intent in
            Text(verbatim: "Checkpoint switch · \(intent["state"].label) · settings revision \(intent["requested_settings_revision"].valueLabel) · \(intent["updated_at"].localTime)")
        }
        if let kind {
            let config = requested["config"]
            let rows = snapshots(kind)
            let selected = rows.first { $0.id == snapshotID }
            DisclosureGroup("Switch at a checkpoint") {
                VStack(alignment: .leading, spacing: 8) {
                    Text(verbatim: "Requested revision \(requested["revision"].valueLabel) · \(config["provider"].text) · \(config["model"].text) · \(config["effort"].text)")
                    Button(checking ? "Checking…" : "Check replacement eligibility") { checkProfile() }.disabled(checking)
                    if checkedRevision == revision {
                        if kind == "checkpoint" && canFreezeCheckpoint(session: session, task: task, state: scope.state) {
                            Button("Freeze checkpoint…") { freezeCheckpoint() }
                        }
                        Picker("Checkpoint", selection: scope.model.guardedSelection($snapshotID)) {
                            Text("Choose a checkpoint").tag("")
                            ForEach(rows, id: \.id) { row in
                                Text(verbatim: "\(row["created_at"].localTime) · \(row["manifest_hash"].text)").tag(row.id)
                            }
                        }
                        if let selected {
                            Button("Verify checkpoint") { verify(selected) }.disabled(checking)
                            if verifiedSnapshot == selected.id {
                                Text("Review the handoff before switching agents. Add any missing steps.")
                                Text("The draft uses the ticket title and recorded status. It omits transcript text, file contents and tool output.")
                                    .font(.caption).foregroundColor(.secondary)
                                TextEditor(text: $handoff).frame(height: 140).accessibilityLabel("Checkpoint handoff")
                                Button("Request checkpoint switch…") { requestSwitch(selected) }
                                    .disabled(handoff.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || checking)
                            }
                        }
                    } else if !checkedRevision.isEmpty {
                        Text("The workspace changed. Check the replacement again.")
                    }
                    if !notice.isEmpty { Text(verbatim: notice) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .onChange(of: snapshotID) { _ in
                verifiedSnapshot = ""
                handoff = ""
                initialHandoff = ""
            }
            .onChange(of: requested["revision"]) { _ in
                checkedRevision = ""
                verifiedSnapshot = ""
                if handoff == initialHandoff { snapshotID = "" }
                notice = ""
            }
        }
    }

    private func checkProfile() {
        checkedRevision = ""
        verifiedSnapshot = ""
        checking = true
        notice = ""
        Task {
            defer { checking = false }
            do {
                let path = "/api/tasks/\(desktopSegment(task.id))/role-preparations"
                let rows = try await scope.model.read(path)
                let config = requested["config"]
                guard scope.current, let row = rows.items.first(where: {
                    $0["task_id"] == task["id"] && $0["role"].text == role && $0["requested_revision"] == requested["revision"]
                        && $0["config"].sameProfile(as: config)
                }) else { throw DesktopError.stale }
                let proof = scope.state["capabilities"].items.contains {
                    $0["provider"] == config["provider"] && $0["role"].text == role && $0["mode"] == "interactive_pty"
                        && $0["status"] == "supported" && $0["config_hash"] == row["capability_key"]
                        && $0["proof"]["qualification_contract"] == "functional-v2"
                }
                guard proof, row["status"] == "supported", row["exact_runtime_authority"].flag,
                      row.containsText("capability_key"), row["qualification_contract"] == "functional-v2",
                      (row["task_profile_activated"].flag && row["task_profile_source"] == "task_override")
                        || agent.project["settings"]["roles"][role].sameProfile(as: config)
                else {
                    let version = row["compatibility"]["observed_version"].text
                    let reason = row["compatibility"]["message"].text
                    let action = row["status"] == "unsupported" ? "Check CLI compatibility in Providers." :
                        "Verify this role in Tickets and activate it if requested."
                    notice = [version.isEmpty ? "" : "CLI at preparation · " + version, action,
                              reason.isEmpty ? row["reason"].text : reason].filter { !$0.isEmpty }.joined(separator: "\n")
                    return
                }
                checkedRevision = revision
            } catch { notice = (error as? DesktopError ?? .stale).localizedDescription }
        }
    }

    private func freezeCheckpoint() {
        guard scope.current, scope.sessionID == session.id, checkedRevision == revision, kind == "checkpoint",
              canFreezeCheckpoint(session: session, task: task, state: scope.model.state) else {
            notice = DesktopError.stale.localizedDescription
            return
        }
        guard handoff == initialHandoff || scope.model.canDiscardEdits() else { return }
        let input: J = ["kind": "snapshot_freeze", "attempt_id": attempt["id"], "snapshot_kind": "checkpoint",
                        "expected_generation_id": session["role_generation_id"]]
        let detail = "Capture an immutable checkpoint for this attempt.\n\(agent.details)"
        scope.submit("/api/operation", input, "Freeze checkpoint", detail, onSuccess: { result in
            snapshotID = result["snapshot_id"].text
            verifiedSnapshot = ""
        }) { result in
            guard result.containsText("snapshot_id", "manifest_hash"), result["kind"] == input["snapshot_kind"],
                  result["attempt_id"] == input["attempt_id"],
                  result["source_role_generation_id"] == input["expected_generation_id"] else { return nil }
            return "Checkpoint saved. Verify it before requesting a switch."
        }
    }

    private func verify(_ row: J) {
        verifiedSnapshot = ""
        checking = true
        notice = ""
        Task {
            defer { checking = false }
            do {
                let input: J = ["kind": "snapshot_verify", "snapshot_id": row["id"]]
                let reply = try await scope.model.read("/api/operation", body: input)
                guard scope.current, snapshotID == row.id else { throw DesktopError.stale }
                if reply["result"]["verified"].flag {
                    if handoff.isEmpty && initialHandoff.isEmpty {
                        handoff = CheckpointHandoff.draft(task: task, session: session, snapshot: row,
                                                          checks: scope.state["trip_task_verification"].items)
                        initialHandoff = handoff
                    }
                    verifiedSnapshot = row.id
                }
                else { notice = "Checkpoint verification failed. Choose another checkpoint." }
            } catch { notice = (error as? DesktopError ?? .stale).localizedDescription }
        }
    }

    private func requestSwitch(_ row: J) {
        guard checkedRevision == revision, row.id == verifiedSnapshot, snapshotID == row.id else { return }
        let summary: J = ["summary": .string(handoff)]
        do {
            guard try JSONEncoder().encode(summary).count <= 256 * 1024 else {
                notice = "Shorten the checkpoint handoff to fit within 256 KiB."
                return
            }
        } catch {
            notice = "The checkpoint handoff could not be encoded."
            return
        }
        let input: J = ["kind": "switch_role_request", "attempt_id": attempt["id"], "role": session["role"],
                        "old_generation_id": session["role_generation_id"], "settings_revision": requested["revision"],
                        "snapshot_id": row["id"], "handoff": summary,
                        "expected_task_version": task["version"]]
        let config = requested["config"]
        let detail = "Retire the current agent and request \(config["provider"].text) · \(config["model"].text) · \(config["effort"].text) with the reviewed handoff. A new session can use account quota.\n\(agent.details)\nSettings revision \(requested["revision"].valueLabel) · checkpoint \(row["manifest_hash"].text)"
        let operationID = UUID().uuidString
        preflightTripProbe(config, model: scope.model) {
            guard checkedRevision == revision, snapshotID == row.id, verifiedSnapshot == row.id,
                  summary["summary"].text == handoff else { notice = DesktopError.stale.localizedDescription; return }
            scope.submit("/api/operation", input, "Request checkpoint switch", detail, operationID: operationID,
                         onSuccess: { _ in initialHandoff = handoff }) { result in
                guard result["operation_id"].text == operationID, result.containsText("intent_id"),
                      result["state"] == "stopping_old" else { return nil }
                return "Switch requested. The previous agent is stopping. Check the replacement separately."
            }
        }
    }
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

private func sensitivePermissionText(_ text: String) -> Bool {
    let pattern = #"(?i)(?:\bbearer\s+\S+|(?:password|passwd|api[_-]?key|token|secret|authorization|cookie|credential)["']?\s*[:=·]\s*\S|--(?:password|token|api-key|secret)\s+\S|://[^/\s:]+:[^/\s]+@|-----BEGIN [^\n]*PRIVATE KEY-----|\b(?:sk-|gh[pousr]_)[a-z0-9_-]{20,})"#
    return text.range(of: pattern, options: .regularExpression) != nil
}

private func sessionDiagnostic(_ text: String) -> String {
    sensitivePermissionText(text) ? "Details hidden because they may contain credentials." : text
}

private let ruleRevocation = "To stop future matches, open Sessions → Approval inbox → Saved rules → Revoke rule. Earlier actions and provider permissions stay unchanged."

@MainActor
private struct PermissionInbox: View {
    let scope: SessionScope
    let requests: [J]
    let checks: [J]
    let focused: Bool
    let openedSession: () -> Void

    var body: some View {
        let waiting = requests.filter { $0["actionable"].flag }
        let answered = requests.filter { !$0["actionable"].flag && !$0["native_resolution"].isNull }
        let decisions = requests.filter { !$0["actionable"].flag && $0["native_resolution"].isNull }
        let service = checks.filter {
            ($0["authorization"]["state"] == "pending" && $0["authorization"]["action_state"] == "actionable")
                || !$0["authorization"]["matching_rule"].isNull
        }
        if requests.isEmpty && focused {
            Text("This request changed. Choose Check again and review the Approval inbox.")
        } else if waiting.isEmpty && !focused && !service.contains(where: { $0["authorization"]["action_state"] == "actionable" }) {
            Text("No approvals to answer here. Questions in the agent’s terminal appear under Agent sessions.")
        }
        ForEach(waiting, id: \.id) { request in
            PermissionCard(scope: scope, request: request, openedSession: openedSession)
                .id([request.id, request["revision"].valueLabel, request["session_id"].text])
        }
        if !focused {
            if !scope.sessionID.isEmpty {
                Text("Rules include this session and project rules for its role and provider. Choose All agents to see task checks and other sessions.").font(.callout)
            }
            if !service.isEmpty {
                Text("Service checks").font(.headline)
                Text("LLMRelay runs these checks. Agent permissions stay separate.")
                ForEach(service.indices, id: \.self) { index in
                    let check = service[index]
                    if let task = scope.state["tasks"].items.first(where: { $0["active_attempt"]["id"] == check["attempt_id"] }) {
                        ServiceCheckPermission(scope: scope, task: task, check: check)
                            .id([task.id, check["check_id"].text, check["scope_hash"].text, check["exact_command_hash"].text])
                    }
                }
            }
            SavedPermissionRules(scope: scope)
            history("Answered in the agent", answered)
            history("Recent decisions", decisions.filter { !$0.permissionDeliveryPending })
        }
    }

    private func history(_ title: String, _ rows: [J]) -> some View {
        DisclosureGroup("\(title) (\(rows.count))") {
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
        DisclosureGroup("Saved rules (\(rules.count))") {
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
            DisclosureGroup("Rule details") {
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

@MainActor
private struct PermissionCard: View {
    let scope: SessionScope
    let request: J
    let openedSession: (() -> Void)?
    @State private var lifetime = ""
    @State private var showingRule = false
    @State private var sample = ""
    @State private var showingOutput = false

    private var project: J { scope.state["projects"].items.first { $0["id"] == request["project_id"] } ?? .null }
    private var task: J { scope.state["tasks"].items.first { $0["id"] == request["task_id"] } ?? .null }
    private var session: J { scope.state["active_sessions"].items.first { $0["id"] == request["session_id"] } ?? .null }
    private var agent: AgentSession { scope.agent(session) }
    private var folder: String { session["launch"]["cwd"].text }
    private var subject: String {
        let projectName = project.isNull ? "Project unavailable" : project["display_name"].text
        let taskName = task.isNull ? (agent.isSetup ? "Project setup" : "Ticket unavailable") : task["title"].text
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
        scope.current && request["actionable"].flag && request["state"] == "pending" && request["native_resolution"].isNull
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
    private var scopes: [String] {
        ["session", "project"].filter { key in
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
        GroupBox {
            VStack(alignment: .leading, spacing: 9) {
                Text(verbatim: subject).font(.headline).accessibilityAddTraits(.isHeader)
                if request["actionable"].flag {
                    Text("Permission requested").font(.title3.bold())
                    if request["deadline_at"].timestampDate != nil {
                        Text(verbatim: "Deadline · " + request["deadline_at"].localTime).font(.callout)
                    }
                    if eligible {
                        Text(verbatim: "Folder · " + folder).textSelection(.enabled)
                        if folder != project["repository_path"].text {
                            Text(verbatim: "Project · " + project["repository_path"].text).textSelection(.enabled)
                        }
                    }
                    commandPreview
                    pendingDecision
                } else {
                    Text(verbatim: decisionLabel).font(.headline)
                    DisclosureGroup("Review original request") { commandPreview }
                }
                audit
                if !request["actionable"].flag { receiptLinks }
            }
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(6)
        }
        .protectEdits(scope.model, name: "sample command", when: !sample.isEmpty)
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
                    .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 6))
            } else {
                Text("The full command couldn’t be verified. You can’t allow it here.")
            }
            Text(verbatim: "Requested access · " + permissionFields(request["requested_access"])).textSelection(.enabled)
            if request.containsText("reason") { Text(verbatim: "Provider reason · " + request["reason"].text) }
            DisclosureGroup("Provider input") {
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
            Text("LLMRelay can’t confirm the original session. Check earlier recordings before continuing.")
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

    @ViewBuilder private var pendingDecision: some View {
        if let deadline = request["deadline_at"].timestampDate {
            TimelineView(.explicit([Date.distantPast, deadline])) { _ in
                if Date() >= deadline {
                    Text("This request expired. Choose Check again and look for a new request.")
                } else if !eligible {
                    Text("The live session or request no longer matches. Choose Check again before deciding.")
                } else {
                    decisions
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
        case "delivered": Text("The response reached the session connection. Check saved output to see what happened.")
        case "unknown": Text("We couldn’t confirm delivery. Don’t answer again. Check saved output.")
        case "expired": Text("The response expired.")
        case "deny_required": Text("The service must deny the request. Delivery is unconfirmed. Don’t answer again.")
        case "not_delivered": Text("The response was not delivered.")
        default: Text("Response status unavailable.")
        }
        DisclosureGroup("Request and delivery details") {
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

    @ViewBuilder private var decisions: some View {
        let reviewable = permissionCommand(request) != nil && !sensitive
        Text("Allow once lets this command run one time. Deny refuses this request. Continuing can use account quota.")
        if !request["native_correlation_available"].flag {
            Text("LLMRelay can’t confirm an answer given in the terminal. If you already answered, check the result before deciding here.")
        }
        HStack {
            Button("Allow once…") { decide("approve_once", "Allow once") }
                .desktopAction(.primary).disabled(!reviewable)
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
        if reviewable && !scopes.isEmpty {
            Divider()
            DisclosureGroup("Allow future commands…", isExpanded: $showingRule) {
                rulePreview
            }
        } else if reviewable {
            Text("No lasting permission is available for this command.").foregroundColor(.secondary)
            if request.containsText("family_unavailable_reason") {
                DisclosureGroup("Why a rule is unavailable") {
                    Text(verbatim: sessionDiagnostic(request["family_unavailable_reason"].text)).textSelection(.enabled)
                }
            }
        }
    }

    private var rulePreview: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("A rule allows this command now and future matches without asking again. The executable can change. All arguments, flags and targets can change, including files outside this folder.")
            Picker("Allow for", selection: $lifetime) {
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
                DisclosureGroup("Rule details") {
                    Text(verbatim: permissionBoundary(preview)).textSelection(.enabled)
                }
                Text(verbatim: ruleRevocation)
                SavedPermissionRules(scope: scope, request: request)
                CoverageSample(scope: scope, request: request, lifetime: lifetime, sample: $sample)
                HStack {
                    Button("Cancel preview") {
                        guard sample.isEmpty || scope.model.canDiscardEdits() else { return }
                        sample = ""
                        lifetime = ""
                        showingRule = false
                    }.desktopAction(.secondary)
                    Spacer()
                    Button(lifetime == "project" ? "Allow and save project rule…" : "Allow and save session rule…") {
                        decide("always_approve", lifetime == "project" ? "Allow and save project rule" : "Allow and save session rule")
                    }.desktopAction(.secondary)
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
        guard eligible, unexpired, decision == "deny" || (permissionCommand(request) != nil && !sensitive) else { return }
        var input: J = ["kind": "decide_permission", "request_id": request["id"], "expected_revision": request["revision"],
                        "decision": .string(decision), "reason": ""]
        // The shared confirmation is journaled. Keep raw commands and provider input in the on-screen preview.
        let effect: String
        let expected: String
        switch decision {
        case "always_approve":
            guard showingRule, scopes.contains(lifetime) else { return }
            input["lifetime"] = .string(lifetime)
            effect = [
                "Allow now and for future matches without asking again. The executable, flags and targets can change. This can use account quota.",
                ruleEffect, ruleRevocation, permissionBoundary(request["family_preview"][lifetime])
            ].joined(separator: "\n")
            expected = "approved_rule"
        case "approve_once":
            effect = "Allow the reviewed command once in this session. This can use account quota. No rule will be saved."
            expected = "approved_once"
        case "deny":
            effect = "Refuse this command. The agent may need another way to continue. Saved rules stay unchanged."
            expected = "denied"
        default: return
        }
        let detail = "\(subject)\nFolder · \(folder)\nAnswer by \(request["deadline_at"].localTime)\n\n\(effect)\n\n\(context)"
        scope.command(input, title, detail, entity: "permission_request", id: request.id,
                      onSuccess: { _ in lifetime = ""; sample = ""; showingRule = false }) { result in
            guard result["state"].text == expected, result["version"].isNext(after: request["revision"]),
                  result["detail"]["human_only"].flag,
                  (decision == "always_approve") == result["detail"].containsText("matching_rule_id") else { return nil }
            let saved = decision == "always_approve" ? " " + ruleRevocation : ""
            return "Decision recorded. Check delivery in the Approval inbox. Execution is unconfirmed." + saved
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
    private var revocation: String {
        "In Sessions, clear any filters with All sessions. Open Approval inbox → Service checks. Choose Revoke service-check rule on a matching check."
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
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: subject).font(.headline)
                if sensitive {
                    Text("This check may include a credential. Review it in Decisions before continuing.")
                } else {
                    if reusable { Text(verbatim: "Checkout · " + preview["worktree"].text).textSelection(.enabled) }
                    Text(verbatim: permissionFields(check["command"])).font(.body.monospaced()).textSelection(.enabled)
                }
                DisclosureGroup("Check details") {
                    Text(verbatim: "Candidate \(check["candidate_hash"].text) · selection \(check["selected_revision"].valueLabel)")
                        .font(.caption).textSelection(.enabled)
                    Text(verbatim: authorization["coverage_explanation"].text)
                    if authorization.containsText("family_unavailable_reason") {
                        Text(verbatim: sessionDiagnostic(authorization["family_unavailable_reason"].text))
                    }
                }
                if bound && authorization["action_state"] == "actionable" && authorization["state"] == "pending" {
                    Text("Allow one check lets the service run this command once on this version. Deny blocks this check. Neither grants agent access.")
                    HStack {
                        Button("Allow one check…") { decide("approved", "once", "Allow one check") }
                            .desktopAction(.primary).disabled(authorization["authorized"].flag || sensitive)
                        Button("Deny check…") { decide("denied", "once", "Deny check") }
                            .desktopAction(.secondary)
                    }
                    if reusable && !sensitive {
                        DisclosureGroup("Allow future checks in this project…", isExpanded: $previewing) {
                            Text("This covers future selected checks using this executable until revoked. Arguments and targets can change.")
                            Text(verbatim: permissionBoundary(preview)).textSelection(.enabled)
                            Text(verbatim: revocation)
                            Button("Allow and save project check rule…") { decide("approved", "family", "Allow and save project check rule") }
                                .desktopAction(.secondary)
                        }
                    }
                } else if authorization["action_state"] == "actionable" && authorization["state"] == "pending" {
                    Text("The check or ticket changed. Choose Check again before deciding.")
                }
                if rule["source"] == "service_check" && rule.containsText("display_family", "id") {
                    Text(verbatim: "Saved service rule · \(rule["display_family"].text)")
                    Button("Revoke service-check rule…") { revoke(rule) }.desktopAction(.destructive)
                        .disabled(!rule["revision"].revisionValid)
                }
                Button("Open checks in Decisions") { scope.open(.decisions, project: task["project_id"].text, task: task.id) }
                    .desktopAction(.navigation)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func decide(_ decision: String, _ lifetime: String, _ title: String) {
        guard bound, authorization["action_state"] == "actionable", authorization["state"] == "pending",
              decision == "denied" || (!sensitive && !authorization["authorized"].flag),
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
            return "Check decision recorded. Check execution and results separately in Decisions."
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
