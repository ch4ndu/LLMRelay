import Foundation
import SwiftUI

private extension J {
    var yes: Bool { flag || number == 1 }
    var no: Bool { self == false || number == 0 }
    var list: Bool { if case .array = self { return true }; return false }
    var filled: Bool { !text.trimmed.isEmpty }
    var words: String { desktopWords(text) }
    var decisionOwner: String { self == "human" ? "you" : words }
    var digits: String { number.map { String($0) } ?? "unknown" }
    var checkInProgress: Bool {
        ["launch_reserved", "running", "recovery_required", "launch_ambiguous"].contains(self["status"].text)
    }
    var digest: Bool {
        text.utf8.count == 64 && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    func includes(_ value: String) -> Bool { items.contains(.string(value)) }
    func permits(_ key: String, _ value: J) -> Bool { fields[key] == nil || self[key] == value }
}

struct StopRecovery: Equatable {
    let action, record, command, end: J
}

extension J {
    fileprivate func matchesDecisionState(_ reviewed: J) -> Bool {
        if self == reviewed { return true }
        guard matches(reviewed, "revision", "incarnation"), !self["chat"].isNull, !reviewed["chat"].isNull else { return false }
        func withoutCounters(_ state: J) -> J {
            var copy = state
            copy["chat"]["used_bytes"] = .null
            copy["chat"]["rows"] = .array(state["chat"]["rows"].items.map { row in
                var item = row
                for key in ["used_bytes", "dropped_bytes", "gaps"] { item[key] = .null }
                return item
            })
            return copy
        }
        return withoutCounters(self) == withoutCounters(reviewed)
    }

    func stopRecoveries(for task: J, target: J = .null) -> [StopRecovery] {
        let latest = task["active_attempt"]["id"]
        guard latest.present, task.has("id", "project_id"), task["archived"] == false,
              !task["lifecycle"].oneOf("done", "cancelled", "ended"),
              task["version"].number != nil, task == row("tasks", task.id) else { return [] }
        let end = taskEnd(for: task)
        let held = end?.phase == .held
        if endBlocksWork(task) {
            guard held, end?.row["attempt_id"] == latest else { return [] }
        }
        // A replan can select a child while its parent's Manager is still stopping.
        // Only the service's deadline action joins that session to the held task.
        return self["continuation_actions"].items.compactMap { action -> StopRecovery? in
            let binding = action["binding"]
            guard action["kind"].oneOf("retry_graceful_stop", "force_stop_exact_process"),
                  action["operation"] == action["kind"], action["enabled"].flag, action["owner"] == "human",
                  binding.has("recovery_id", "session_id", "role_generation_id", "transcript_epoch"),
                  binding.permits("expected_task_version", task["version"]), binding.permits("task_version", task["version"]),
                  binding.permits("project_id", task["project_id"]), binding.permits("task_id", task["id"]) else { return nil }
            let session = row("active_sessions", binding["session_id"].text)
            let attempt = session["attempt_id"], process = binding["process_identity"]
            guard session["task_id"] == task["id"], session["setup_operation_id"].isNull, attempt.present,
                  held || attempt == latest, binding.permits("attempt_id", attempt),
                  session["status"].oneOf("interrupt_requested", "recovery_required"),
                  session.matches(binding, "role_generation_id", "transcript_epoch", "process_identity"),
                  (process["pid"].number ?? 0) > 0,
                  process.fields["process_group_id"] == nil || (process["process_group_id"].number ?? 0) > 0,
                  process.has("native_start_marker", "observed_started_at") else { return nil }
            let records = self["recovery"].items.filter { $0["id"] == binding["recovery_id"] }
            guard records.count == 1, let record = records.first,
                  record["state"] == "attention_required", record["detail"]["kind"] == "graceful_stop_deadline",
                  record["session_id"] == session["id"], record["attempt_id"] == attempt,
                  record["task_id"].isNull || record["task_id"] == task["id"],
                  record.fields["actionable"] == nil || record["actionable"].yes,
                  action.permits("since", record["updated_at"]) else { return nil }
            let detail = record["detail"]
            let interrupts = [session, binding, detail].compactMap { $0.fields["interrupt_requested_at"] }
            guard detail.permits("session_id", session["id"]), detail.permits("attempt_id", attempt),
                  detail.permits("role_generation_id", session["role_generation_id"]),
                  detail.permits("transcript_epoch", session["transcript_epoch"]),
                  detail.permits("process_identity", process),
                  interrupts.allSatisfy({ $0.present && $0 == interrupts.first }) else { return nil }
            if target["kind"] == "recovery_record" {
                guard target["project_id"] == task["project_id"], target["task_id"] == task["id"],
                      target["attempt_id"] == attempt, target["recovery_id"] == record["id"],
                      target["session_id"].isNull || target["session_id"] == session["id"],
                      target["role_generation_id"].isNull || target["role_generation_id"] == session["role_generation_id"],
                      target["transcript_epoch"].isNull || target["transcript_epoch"] == session["transcript_epoch"] else { return nil }
            }
            let command: J = ["kind": action["kind"], "task_id": task["id"], "expected_version": task["version"],
                              "session_id": session["id"], "role_generation_id": session["role_generation_id"],
                              "transcript_epoch": session["transcript_epoch"], "process_identity": process]
            return StopRecovery(action: action, record: record, command: command, end: held ? (end?.row ?? .null) : .null)
        }
    }

    func stopRecovery(matching command: J, target: J = .null) -> StopRecovery? {
        var fields = command.fields
        fields["operation_id"] = nil
        let task = row("tasks", command["task_id"].text)
        let matches = stopRecoveries(for: task, target: target).filter { $0.command == .object(fields) }
        return matches.count == 1 ? matches.first : nil
    }

    func matchesStopProcess(_ command: J) -> Bool { stopRecovery(matching: command) != nil }
}

private extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}

private func evidenceLines(_ value: J, depth: Int = 0) -> String {
    let indent = String(repeating: "  ", count: depth)
    switch value {
    case .string(let text): return text
    case .int(let number): return String(number)
    case .double(let number): return String(number)
    case .bool(let flag): return flag ? "Yes" : "No"
    case .null: return "Not recorded"
    case .array(let items):
        if items.isEmpty { return "None" }
        return items.map { indent + "• " + evidenceLines($0, depth: depth + 1) }.joined(separator: "\n")
    case .object(let fields):
        if fields.isEmpty { return "None" }
        return fields.keys.sorted().map { key in
            let item = value[key]
            let separator = item.fields.isEmpty && item.items.isEmpty ? " · " : "\n"
            let display = item.displayField(key) ?? evidenceLines(item, depth: depth + 1)
            return indent + desktopWords(key) + separator + display
        }.joined(separator: "\n")
    }
}

@MainActor private func prose(_ text: String) -> some View {
    Text(verbatim: text).fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
}

@MainActor private func facts(_ text: String) -> some View {
    prose(text).font(.callout.monospaced()).foregroundColor(.secondary)
}

@MainActor @ViewBuilder private func evidence(_ title: String, _ value: J) -> some View {
    if !value.isNull && value != .object([:]) && value != .array([]) {
        StudioDisclosure(title) {
            facts(evidenceLines(value)).padding(.vertical, 4)
        }
    }
}

private struct DecisionPanel<Content: View>: View {
    @Environment(\.studio) private var studio
    let title: String
    let symbol: String
    let content: Content

    init(_ title: String, _ symbol: String, @ViewBuilder content: () -> Content) {
        self.title = title
        self.symbol = symbol
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack(spacing: 10) {
                Image(systemName: symbol).foregroundColor(studio.colors.accent)
                    .frame(width: studio.row, height: studio.row)
                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 10))
                Text(verbatim: title).font(.title3.bold()).accessibilityAddTraits(.isHeader)
            }
            content
        }
        .foregroundColor(studio.colors.text)
        .buttonStyle(StudioAction(style: .secondary))
        .studioCard()
    }
}

@MainActor private func rows<Content: View>(_ items: [J], @ViewBuilder content: @escaping (J) -> Content) -> some View {
    ForEach(Array(items.enumerated()), id: \.offset) { item in content(item.element) }
}

@MainActor private func entry(_ title: String, _ text: Binding<String>, limit: Int? = nil) -> some View {
    VStack(alignment: .leading, spacing: 5) {
        Text(verbatim: title).font(.headline)
        TextEditor(text: text).font(.body).frame(minHeight: 68, idealHeight: 78, maxHeight: 130)
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(Color.secondary.opacity(0.35)))
            .accessibilityLabel(Text(verbatim: title))
        if let limit, text.wrappedValue.utf8.count > limit {
            StudioBadge("Shorten this message · \(text.wrappedValue.utf8.count) of \(limit) bytes", .error)
        }
    }
}

private enum DecisionRoute { case command, workflow, operation }

@MainActor
struct DecisionContext {
    let model: DesktopModel
    let page: DesktopPage
    let state, task, project, attempt, target: J
    let identity: DesktopIdentity?
    private let sessionID: String
    private let queueFocus: QueueFocus?
    let attentionID: String?

    init(_ model: DesktopModel, page: DesktopPage = .decisions) {
        self.model = model
        self.page = page
        sessionID = model.sessionID
        queueFocus = model.queueFocus
        attentionID = model.targetAttentionID
        state = model.state
        task = model.task
        project = model.project
        attempt = model.task["active_attempt"]
        target = model.target
        identity = model.identity
    }

    var key: [String] {
        [identity?.instanceKey ?? "", identity?.incarnation ?? "", project.id, task.id, attempt.id]
    }
    var phase: String { attempt["phase"].text }
    var version: J { task["version"] }
    var single: Bool { task["workflow"]["family"] == "single_agent" }
    var run: J { task["workflow"]["run"] }
    var queuedWriterTest: Bool {
        single && task["lifecycle"] == "ready" && !task.id.isEmpty && state["workflow_execution"].items.contains {
            $0["project_id"] == task["project_id"] && $0["admissions"].items.contains {
                $0["state"] == "pending" && $0["probe_task_id"] == task["id"]
            }
        }
    }
    var teamAccess: TeamAccess { model.teamAccess(project, ticket: task) }
    var needsTeamSetup: Bool {
        guard !main, task["lifecycle"] == "backlog", !project.id.isEmpty else { return false }
        return teamAccess.applies(to: task, project: project) ||
            unfinishedTeamSetup(task: task, project: project, decision: decision)
    }
    var setupHint: String {
        if !teamAccess.folderChanged, !single, !main, project.hasLocalTeamChecks {
            return "The project has local checks on file. Choose Queue task in Task settings to check this task’s roles."
        }
        return teamAccess.blocked ? teamAccess.hint : teamSetupHint
    }
    var beforeStart: Bool { attempt.id.isEmpty && ["backlog", "ready"].contains(task["lifecycle"].text) }

    var openTask: some View {
        Button("Open task") {
            model.openOverview(.inbox, revision: state["revision"].text, project: project.id, task: task.id)
        }.desktopAction(.navigation)
    }

    var reviewProject: some View {
        if teamAccess.folderChanged {
            return projectPanel("Repository", title: "Review project folder")
        }
        return projectPanel("Setup", title: "Project setup")
    }

    func projectPanel(_ panel: String, title: String) -> some View {
        Button(title) {
            model.openOverview(.projects, revision: state["revision"].text, project: project.id, task: task.id)
            if model.page == .projects && model.projectID == project.id { model.projectSetupPanel = panel }
        }.desktopAction(.navigation)
    }

    var failedProbe: Bool {
        run["probe_admission_id"].filled && run["stage_reason"].text.hasPrefix("The probe did not prove the profile:")
    }
    var terminal: Bool { task["archived"].flag || task["lifecycle"].oneOf("done", "cancelled", "ended") }
    var live: Bool {
        !terminal && !attempt.id.isEmpty && !["done", "cancelled", "failed"].contains(attempt["status"].text) &&
            !state.endBlocksWork(task)
    }
    var reviewingResult: Bool {
        guard live, task["lifecycle"] == "awaiting_review" else { return false }
        if single {
            return currentRun && !retired && run["probe_admission_id"].isNull && run["stage"] == "awaiting_human"
        }
        return phase == "awaiting_human_review" && !actions.contains { $0["kind"] == "migrate_attempt" }
    }
    var decidingLocally: Bool { live && task["task_access"]["status"]["state"] == "deciding" }
    var showsResultDecision: Bool {
        if page == .inbox && queueFocus != nil { return false }
        guard live else { return false }
        if !single {
            return phase == "awaiting_human_review" && !actions.contains { $0["kind"] == "migrate_attempt" }
        }
        guard currentRun, !retired, run["probe_admission_id"].isNull else { return false }
        if page == .inbox {
            return boundResult && run["guidance_changes"] == .array([]) && offersRun("accept_result")
        }
        return reviewingResult || offersRun("accept_result") || offersRun("request_rework") || (boundResult && inactiveWriter)
    }

    func queueReviewTarget(_ row: QueueEntry) -> ChangeTarget? {
        guard page == .inbox, row.group == .needsYou, row.identity == identity, row.focus == queueFocus,
              row.ticket?.task == task, row.project == project, task["project_id"] == project["id"],
              current, targetMatches, live, !state.agentCheckTaskIDs.contains(task.id) else { return nil }
        switch row.focus {
        case .request(let id, let destination):
            guard row.item["action"]["kind"] == "review_result", row.item["target"] == destination,
                  destination["kind"].oneOf("attempt", "task"), state.row("attention", id) == row.item,
                  destination["task_id"] == task["id"], destination["project_id"] == project["id"],
                  state.resolves(destination) else { return nil }
        case .task(let id):
            guard id == task.id else { return nil }
        default: return nil
        }
        if single {
            guard !retired, run["probe_admission_id"].isNull, decidingResult, boundResult,
                  attempt["phase"].oneOf("awaiting_checks", "awaiting_human") else { return nil }
        } else {
            guard reviewingResult, attempt["accepted_snapshot_id"] == snapshot["id"] else { return nil }
        }
        guard let result = ChangeTarget(self), result.isCurrent(model) else { return nil }
        return result
    }

    var retired: Bool {
        single && [task["workflow"]["preset"], run["preset"]].contains { !$0.isNull && $0 != "single_agent" }
    }
    var main: Bool { task.mainCheckout }
    var workspace: String {
        if !main {
            let plan = state.workspacePlan(for: task)
            var lines = ["Separate workspace", task.taskConcurrency]
            if plan["branch"].present { lines.append("Starting branch · " + plan["branch"].text) }
            else if attempt["base_revision"].present { lines.append("Starting commit · " + attempt["base_revision"].text) }
            if !plan.editSummary.isEmpty { lines.append(plan.editSummary) }
            return lines.joined(separator: "\n")
        }
        let scope = task["workflow"]["checkout_scope"]
        let root = scope["task_id"] == task["id"] && scope["project_id"] == project["id"] &&
            scope["workspace_mode"] == "main_checkout" ? scope["checkout_root"].text : ""
        return "Original folder · Legacy" + (root.isEmpty ? "" : "\n" + root)
    }
    var current: Bool {
        model.page == page && model.sessionID == sessionID && model.targetAttentionID == attentionID &&
            model.queueFocus == queueFocus && identity != nil && model.identity == identity && model.target == target &&
            model.taskID == task.id && model.projectID == project.id && model.state.matchesDecisionState(state)
    }

    func matching(_ list: String) -> [J] {
        guard !attempt.id.isEmpty else { return [] }
        return state[list].items.filter { $0["attempt_id"] == attempt["id"] && $0.permits("task_id", task["id"]) }
    }

    func selectedRun(_ selection: J) -> J {
        selection["latest_run"]
    }

    func currentPass(_ selection: J) -> Bool {
        let run = selectedRun(selection)
        return selection["check_id"].filled && selection["selected_revision"].number != nil &&
            selection["selected_revision"] == attempt["selected_checks_revision"] &&
            selection["candidate_hash"] == attempt["candidate_hash"] &&
            run.permits("check_id", selection["check_id"]) && run.permits("attempt_id", attempt["id"]) &&
            run.permits("selected_check_revision", selection["selected_revision"]) &&
            passedCheck(run, attempt["candidate_hash"])
    }

    func singlePass(_ check: J) -> Bool {
        boundResult && check["check_id"].filled && check["latest_run_passed"].flag &&
            check["latest_run_status"] == "finished"
    }

    var sessions: [J] { matching("active_sessions").filter { $0["task_id"] == task["id"] } }
    var attention: [J] {
        state["attention"].items.filter { item in
            let destination = item["target"]
            return destination["project_id"] == project["id"] && destination["task_id"] == task["id"] &&
                (destination["attempt_id"].isNull || destination["attempt_id"] == attempt["id"])
        }
    }
    var sessionRequests: [J] {
        attention.filter { ["session", "permission_request"].contains($0["target"]["kind"].text) }
    }
    var waitingSessions: [J] {
        sessions.filter { session in
            session["setup_operation_id"].isNull && session["status"] == "running" &&
                session.promptMatchesCurrentRun && !session["native_prompt"].isNull && !session["native_prompt"]["dismissed"].flag &&
                !sessionRequests.contains { $0["target"]["session_id"] == session["id"] }
        }
    }

    func openAttention(_ item: J) {
        guard current, targetMatches, attention.contains(item) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        model.openAttention(item["target"], id: item.id)
    }

    func openSession(_ id: String) {
        guard current, targetMatches, let session = sessions.first(where: {
            $0.id == id && $0["setup_operation_id"].isNull
        }) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let requests = sessionRequests.filter { $0["target"]["session_id"].text == id }
        if requests.count == 1 {
            openAttention(requests[0])
        } else if session["status"] == "running" {
            model.openOverview(.sessions, revision: state["revision"].text, project: project.id, task: task.id, session: id)
        } else {
            // The overview's session route accepts only running sessions. Keep recorded sessions inspectable.
            model.openOverview(.sessions, revision: state["revision"].text, project: project.id, task: task.id)
            guard model.page == .sessions, model.identity == identity, model.state.matchesDecisionState(state),
                  model.taskID == task.id, model.projectID == project.id else { return }
            model.sessionID = id
        }
    }

    func readReports() async throws -> J {
        let page = try await model.read("/api/tasks/\(desktopSegment(task.id))/content")
        try Task.checkCancellation()
        guard current, page["task_id"] == task["id"], page["attempt_id"] == attempt["id"],
              page["content_revision"] == attempt["content_revision"] else { throw DesktopError.stale }
        guard page["records"].items.allSatisfy(validReport), validInput(page["current_input"], attempt: attempt)
        else { throw DesktopError.invalid }
        return page
    }

    // Reviews span all attempts of a task. Identical content can recur in rework.
    func currentReview(_ kind: String) -> J? {
        let hash = kind == "plan" ? attempt["plan_hash"] : attempt["candidate_hash"]
        guard hash.digest, let review = task["reviews"].items.last(where: {
            $0["kind"].text == kind && $0["candidate_hash"] == hash
        }), review.permits("attempt_id", attempt["id"]), review["session_id"].filled,
           review["role_generation_id"].filled else { return nil }
        // Decisions also exposes the full history when older sessions have fallen
        // outside the bounded list. Never use that fallback for a known mismatch.
        guard let session = state["active_sessions"].items.first(where: { $0["id"] == review["session_id"] }) else {
            return page == .decisions ? review : nil
        }
        guard session["task_id"] == task["id"], session["attempt_id"] == attempt["id"],
              session["role_generation_id"] == review["role_generation_id"], session["setup_operation_id"].isNull else { return nil }
        return review
    }

    var controls: [J] { matching("controls") }
    var recoveries: [J] { matching("recovery").filter { $0["state"] == "attention_required" } }
    var heldStops: [StopRecovery] {
        guard state.taskEnd(for: task)?.phase == .held else { return [] }
        return state.stopRecoveries(for: task, target: target)
    }

    func reviewStop(_ stop: StopRecovery) {
        guard page == .decisions || page == .diagnostics, current, targetMatches, !terminal,
              task["project_id"] == project["id"], stop.command["task_id"] == task["id"],
              model.terminalOwner.isEmpty, !stop.end.isNull,
              state.stopRecovery(matching: stop.command, target: target) == stop else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        var command = stop.command
        command["operation_id"] = .string(UUID().uuidString)
        let force = command["kind"] == "force_stop_exact_process"
        let effect = force ? "Force stopping this process can interrupt writes and lose unsaved work." : "Ask this process to stop again."
        let detail = """
        \(project["display_name"].text) · \(task["title"].text)
        \(effect) The task stays on hold until exit is verified.

        Task \(task.id) · version \(version.digits)
        Affected attempt \(stop.record["attempt_id"].text)
        Recovery record \(stop.record.id)
        Session \(command["session_id"].text) · generation \(command["role_generation_id"].text)
        Epoch \(command["transcript_epoch"].text)
        \(evidenceLines(command["process_identity"]))
        """
        model.submit("/api/command", body: command, confirm: force ? "Force stop this process" : "Ask it to stop again", detail: detail)
    }

    func stopControls(_ stops: [StopRecovery]) -> some View {
        ForEach(Array(stops.enumerated()), id: \.offset) { item in
            let stop = item.element
            let force = stop.command["kind"] == "force_stop_exact_process"
            let session = state.row("active_sessions", stop.command["session_id"].text)
            Divider()
            prose(stop.action["reason"].text)
            facts("\(session["role"].words) · run \(stop.record["attempt_id"].text)\nSession \(session.id) · PID \(stop.command["process_identity"]["pid"].digits)")
            Button(force ? "Force stop this process…" : "Ask it to stop again…", role: force ? .destructive : nil) {
                reviewStop(stop)
            }.desktopAction(force ? .destructive : .secondary)
                .disabled(!model.terminalOwner.isEmpty || model.pending != nil || model.busy || model.confirmation != nil)
        }
    }

    var decisions: [J] {
        state["decisions"].items.filter {
            let subject = $0["subject"]
            return subject["task_id"] == task["id"] && subject.permits("project_id", project["id"]) &&
                subject.permits("attempt_id", attempt["id"])
        }
    }
    var decision: J {
        decisions.first { !$0["reason_code"].text.hasPrefix("restart.") || $0["reason_code"] == "restart.hold_active" } ?? .null
    }
    var actions: [J] {
        state["continuation_actions"].items.filter {
            let binding = $0["binding"]
            return (binding["task_id"] == task["id"] || (!attempt.id.isEmpty && binding["attempt_id"] == attempt["id"])) &&
                binding.permits("project_id", project["id"]) && binding.permits("task_id", task["id"]) &&
                binding.permits("attempt_id", attempt["id"])
        }
    }
    var providerHeld: Bool { !heldSessions.isEmpty }
    var heldSessions: [J] {
        sessions.filter { session in
            let pause = session["failure_stop_pause"]
            return (!pause.isNull && pause["state"] != "finished") || session["provider_failure_holds"].items.contains {
                $0["task_id"] == task["id"] && $0["attempt_id"] == attempt["id"]
            }
        }
    }
    var manager: J {
        let generation = task.setting("manager", effective: true)["effective_generation_id"]
        guard generation.filled else { return .null }
        return sessions.first { $0["role"] == "manager" && $0["role_generation_id"] == generation } ?? .null
    }
    var runningManager: Bool {
        let current = manager
        return live && !single && current["id"].filled && current["status"] == "running" &&
            current["generation_status"] == "running" && current["has_newer_generation"].no
    }
    // The built-in Codex Manager takes live keyboard input only.
    var managerKeyboardOnly: Bool {
        !main && runningManager && manager["terminal_input_supported"] == true &&
            manager["launch"]["argv"].items.first == "internal-codex-trip"
    }
    var managerAcceptsMessages: Bool {
        !main && runningManager && manager["terminal_input_supported"] == true && !managerKeyboardOnly
    }
    @ViewBuilder var managerKeyboardHelp: some View {
        Text("In Watch, choose Take keyboard on the Manager’s terminal. Choose Finish typing to release it.")
        if page != .sessions {
            Button("Open Watch") {
                guard current, targetMatches else { model.showError(DesktopError.stale.localizedDescription); return }
                model.openOverview(.sessions, revision: state["revision"].text, project: project.id, task: task.id)
            }.desktopAction(.navigation)
        }
    }
    var canGuideManager: Bool {
        managerAcceptsMessages && !state["attention"].items.contains {
            $0["action"]["kind"] == "answer_question" && $0["target"]["attempt_id"] == attempt["id"]
        }
    }
    var snapshot: J {
        let id = single ? run["result"]["snapshot_id"] : attempt["accepted_snapshot_id"]
        let records = task["snapshots"].items.filter { $0["attempt_id"] == attempt["id"] }
        if id.filled { return records.first { $0["id"] == id } ?? .null }
        return records.last { $0["kind"] == "candidate" && $0["manifest_hash"] == attempt["candidate_hash"] } ?? .null
    }
    var progressionSnapshot: J {
        let view = attempt["progression"], candidate = view["candidate"]
        let accepted = attempt["accepted_snapshot_id"]
        guard !single, live, view["live"].yes, view["revision"].digest,
              view["task_id"] == task["id"], view["attempt_id"] == attempt["id"],
              version.number != nil, view["expected_version"] == version, view["candidate_hash"] == attempt["candidate_hash"],
              view["accepted_snapshot_id"] == accepted,
              candidate["snapshot_id"].filled, candidate["manifest_hash"].digest,
              (accepted.isNull && attempt["candidate_hash"].isNull) ||
                attempt["candidate_hash"] == candidate["manifest_hash"] else { return .null }
        if !accepted.isNull {
            let saved = snapshot
            guard accepted.filled, saved["id"] == accepted, saved["kind"] == "accepted",
                  saved["complete"].yes, saved["manifest_hash"] == candidate["manifest_hash"] else { return .null }
            return saved
        }
        return task["snapshots"].items.first {
            $0["attempt_id"] == attempt["id"] && $0["kind"] == "candidate" && $0["complete"].yes &&
                $0["id"] == candidate["snapshot_id"] && $0["manifest_hash"] == candidate["manifest_hash"]
        } ?? .null
    }

    var exactSnapshot: Bool {
        let saved = snapshot
        return !saved.id.isEmpty && saved["complete"].yes && attempt["candidate_hash"].digest &&
            saved["manifest_hash"] == attempt["candidate_hash"]
    }
    var acceptedResult: Bool {
        let mode = task["workflow"].isNull ? J.string("isolated_worktree") : task["workflow"]["workspace_mode"]
        guard task["lifecycle"] == "done", attempt["status"] == "done", attempt["human_acceptance_at"].filled || task.acceptedByService,
              mode == task["workspace_mode"], mode == "main_checkout" || mode == "isolated_worktree",
              exactSnapshot, attempt["accepted_snapshot_id"] == snapshot["id"] else { return false }
        if single {
            return boundResult && run["stage"] == "accepted" && run["result"]["state"] == "accepted" &&
                snapshot["kind"] == "candidate"
        }
        return snapshot["kind"] == "accepted"
    }
    var targetMatches: Bool {
        guard !target.isNull else { return true }
        guard target["task_id"] == task["id"], target["project_id"] == project["id"],
              state.offers(target, attentionID: attentionID) else { return false }
        if target["kind"] == "task" {
            return page == .decisions && attentionID != nil && state.resolves(target)
        }
        if target["kind"] == "recovery_record" { return state.resolves(target) }
        guard !attempt.id.isEmpty, target["attempt_id"] == attempt["id"] else { return false }
        switch target["kind"].text {
        case "session":
            guard page == .decisions, let attentionID else { return false }
            return state.row("attention", attentionID)["action"]["kind"] == "answer_question" && state.resolves(target)
        case "attempt":
            return target["phase"] == attempt["phase"] && target["plan_hash"] == attempt["plan_hash"] &&
                target["candidate_hash"] == attempt["candidate_hash"]
        default: return false
        }
    }

    func matches(_ binding: J, reviewedPlan: J? = nil) -> Bool {
        binding.permits("task_id", task["id"]) && binding.permits("attempt_id", attempt["id"]) &&
            binding.permits("project_id", project["id"]) && binding.permits("expected_task_version", version) &&
            binding.permits("expected_project_version", project["version"]) && binding.permits("task_version", version) &&
            binding.permits("attempt_phase", attempt["phase"]) && binding.permits("plan_hash", reviewedPlan ?? attempt["plan_hash"]) &&
            binding.permits("candidate_hash", attempt["candidate_hash"]) &&
            binding.permits("selected_checks_revision", attempt["selected_checks_revision"])
    }

    func allows(_ name: String) -> Bool {
        let policy = decision
        guard !terminal, !policy.isNull, matches(policy["observed_revision"]),
              policy["control_policy"]["allowed_controls"].includes(name) else { return false }
        if main && !J.string(name).stopsTaskWork { return false }
        if (retired || failedProbe) && !["pause_now", "pause_after_role", "cancel"].contains(name) { return false }
        if name == "run_next" && task["lifecycle"] == "ready" && !state.startRequest(for: task.id).isNull { return false }
        if providerHeld && ["continue", "run_next", "retry"].contains(name) { return false }
        return true
    }

    func offered(_ action: J) -> Bool {
        guard !terminal, action["enabled"].flag, action["owner"] == "human" else { return false }
        if main && !action["kind"].oneOf("retry_graceful_stop", "force_stop_exact_process",
                                         "recover_workspace_reservation", "refresh_and_reconcile") { return false }
        let binding = action["binding"]
        if action["kind"] == "migrate_attempt" && action["operation"] == "migrate_attempt" && attempt["plan_hash"].isNull {
            // An interrupted migration clears the active plan but retains its authorized hash in the recovery action.
            return phase == "planning" && attempt["legacy_migration_required"].no && attempt["structured_plan_id"].isNull &&
                binding["plan_hash"].filled && matches(binding, reviewedPlan: binding["plan_hash"])
        }
        return matches(binding)
    }

    private func restartStatus(_ result: J, session: J) -> String? {
        guard session.filled else { return nil }
        if let outcome = result["outcomes"].items.first(where: { $0["session_id"] == session }) {
            return outcome["state"].words
        }
        if result["selected_ids"].items.contains(session) || result["queued_ids"].items.contains(session) {
            return result["state"].words
        }
        return result["omitted_ids"].items.contains(session) ? "omitted" : nil
    }

    private func matchesOutcome(_ result: J, for request: J) -> Bool {
        let state = result["state"], entity = result["entity_id"], type = result["entity_kind"], detail = result["detail"]
        let taskResult = type == "task" && entity == task["id"]
        let advanced = version.number.map { $0 < Int64.max && result["version"].number == $0 + 1 } ?? false
        let operation = request["kind"] == "trip" ? request["action"] : request["kind"]
        switch operation.text {
        case "check_run":
            return result["candidate_hash"] == request["expected_candidate_hash"] &&
                result["selected_check_id"] == request["check_id"] && result["attempt_id"] == request["attempt_id"] &&
                (!request["prior_run_id"].filled || (result["prior_run_id"] == request["prior_run_id"] &&
                    result["selected_revision"] == request["selected_revision"] && result["check_id"] != request["prior_run_id"]))
        case "restart_resume":
            guard let session = request["session_ids"].items.first else { return false }
            return restartStatus(result, session: session) != nil
        case "approve_plan": return taskResult && advanced && state == "plan_approved"
        case "request_plan_changes":
            return taskResult && advanced && state == "plan_changes_requested" &&
                ["project_id", "attempt_id", "plan_hash", "feedback", "authorize_extra_review"].allSatisfy {
                    detail[$0] == request[$0]
                }
        case "authorize_implementation":
            return taskResult && advanced && state == "implementation_authorized" &&
                detail["attempt_id"] == attempt["id"] && detail["plan_hash"] == attempt["plan_hash"] && detail["structured_plan_id"].filled
        case "migrate_attempt":
            return type == "attempt" && entity == attempt["id"] && state == "migration_review_required" &&
                detail["policy_materialized"].flag && (advanced || result["version"] == version)
        case "authorize_additional_explorer":
            return taskResult && advanced && state == "additional_explorer_authorized" &&
                detail["attempt_id"] == attempt["id"] && detail["stage"] == "rescue" && detail["allowance"] == 1
        case "revoke_check_permission_rule":
            return type == "check_permission_rule" && entity == request["rule_id"] && state == "revoked" &&
                detail["source"] == "service_check" && detail["future_reservations_only"].flag
        case "authorize_check":
            guard type == "check_authorization", state == request["decision"], detail["attempt_id"] == attempt["id"] else { return false }
            if single { return detail["check_id"] == request["check_id"] }
            return entity == request["check_id"] && detail["source"] == "service_check" &&
                detail["exact_command_hash"] == request["exact_command_hash"] && detail["lifetime"] == request["lifetime"]
        case "replace_reviewer":
            guard let offer = ReviewReplacement(task: task, in: self.state) else { return false }
            return taskResult && advanced && state == "reviewer_replacement_reserved" &&
                detail["decision"]["revision"] == request["revision"] && detail["effect"]["replacement"] == offer.binding
        case "progression":
            return taskResult && advanced && detail["decision"]["revision"] == request["revision"] &&
                (request["action"] != "accept" || state == attempt["progression"]["prospective_acceptance_outcome"]) &&
                detail["decision"]["action"] == request["action"] && detail["decision"]["gate"] == request["gate"]
        case "human_review", "accept_result", "request_rework", "replan_missing_checks":
            if operation == "accept_result" || request["decision"] == "accept" {
                return taskResult && advanced && state == "accepted"
            }
            if state == "knowledge_hold" {
                return type == "attempt" && entity == attempt["id"] && result["version"] == version
            }
            let created: J = operation == "replan_missing_checks" ? "replan_created_pending_quiescence" : "rework_created"
            return type == "attempt" && entity != attempt["id"] && advanced && state == created &&
                detail.permits("parent_attempt_id", attempt["id"]) && detail.permits("child_attempt_id", entity)
        case "resume_run":
            return state == "resume_reserved" && type == "session" && entity == request["session_id"] &&
                detail["attempt_id"] == attempt["id"] && detail["prior_transcript_epoch"] == request["transcript_epoch"] &&
                detail["transcript_epoch"].filled && detail["automatic"] == false
        case "add_task_comment": return type == "comment" && state == "comment_added"
        case "guidance": return taskResult && advanced && state == "guidance_queued"
        case "edit_guidance", "cancel_guidance":
            let expected: J = operation == "edit_guidance" ? "guidance_edited" : "guidance_cancelled"
            guard let revision = request["expected_revision"].number, revision < Int64.max else { return false }
            return type == "guidance" && entity == request["guidance_id"] && advanced && state == expected &&
                detail["message_revision"].number == revision + 1
        default: return true
        }
    }

    fileprivate func submit(_ title: String, _ request: J, _ effect: String, route: DecisionRoute = .command,
                feedbackFor reviewTarget: ChangeTarget? = nil,
                success: (() -> Void)? = nil) {
        let access = task["task_access"]
        let accessControl = access.revocableGrant.present &&
            ((request["kind"] == "control" && request["action"] == "pause_now" && allows("pause_now")) ||
             (request["kind"] == "revoke_task_access" && request["grant_id"] == access.revocableGrant))
        let permitted = page == .decisions || (page == .sessions && request["kind"] == "guidance") ||
            (page == .inbox && queueFocus == nil &&
                (accessControl || request["kind"].oneOf("human_review", "accept_result", "request_rework", "add_task_comment")))
        guard permitted, !main || request.permittedOnOriginal,
              current, targetMatches, !task.id.isEmpty, !project.id.isEmpty, project["id"] == task["project_id"],
              version.number != nil, matches(request), request.permits("expected_version", version),
              !terminal || request["kind"] == "add_task_comment" else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        if request["kind"] == "check_run" {
            let candidate = request["expected_candidate_hash"]
            guard candidate.digest, candidate == attempt["candidate_hash"] else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
        }
        var payload = request
        payload["operation_id"] = .string(UUID().uuidString)
        if route == .workflow { payload = ["kind": "workflow", "command": payload] }
        let path = route == .command ? "/api/command" : "/api/operation"
        var detail = "\(project["display_name"].text) · \(task["title"].text)\n\(effect)"
        if !request["kind"].oneOf("add_task_comment", "replace_reviewer") { detail += "\n\n\(workspace)" }
        var technical = "Task \(task.id) · version \(version.digits)"
        if !attempt.id.isEmpty { technical += "\nRun \(attempt.id) · \(attempt["phase"].words)" }
        if attempt["plan_hash"].filled { technical += "\nPlan \(attempt["plan_hash"].text)" }
        if attempt["candidate_hash"].filled { technical += "\nCandidate \(attempt["candidate_hash"].text)" }
        if ["human_review", "accept_result", "request_rework"].contains(request["kind"].text) {
            technical += "\nSnapshot \(snapshot.id)"
            if single { technical += "\nResult \(run["result"].id)" }
            if request["guidance_change_hash"].filled { technical += "\nChange hash " + request["guidance_change_hash"].text }
        } else if !accessControl && !queuedWriterTest && !request["kind"].oneOf("add_task_comment", "request_plan_changes") {
            detail += "\n" + technical
            technical = ""
        }
        model.submit(path, body: payload, confirm: title, detail: detail, technicalDetail: technical,
                     feedbackFor: reviewTarget, validate: { reply in
            matchesOutcome(reply["result"], for: request)
        }) { reply in
            let result = reply["result"]
            if result["state"] == "knowledge_hold" {
                model.showError("The next run is on hold. Review the task’s knowledge in Automation before continuing.")
                return
            }
            if request["kind"] == "resume_run" {
                model.showError("Resume requested. Open Sessions to check whether the agent started.")
            } else if request["kind"] == "restart_resume", let session = request["session_ids"].items.first,
                      let status = restartStatus(result, session: session) {
                model.showError("Restart request recorded · \(status). Check Sessions for the agent’s current state.")
            }
            success?()
        }
    }

    func control(_ action: String, _ title: String, _ effect: String, payload: J = [:]) {
        submit(title, ["kind": "control", "task_id": task["id"], "expected_version": version,
                       "action": .string(action), "payload": payload], effect)
    }

    func revokeTaskAccess() {
        let access = task["task_access"]
        let command = task.taskCommand("revoke_task_access", ["grant_id": access.revocableGrant])
        if access.pendingLocalDecision && !access["state"].oneOf("active", "blocked") {
            submit("Withdraw local acceptance", command,
                   "Stop Argus Prime from accepting this result. The result stays on this Mac and waits for your review.")
            return
        }
        let effect = beforeStart
            ? "Revoke this task’s permission, remove this task from the queue and return it to Drafts."
            : "Stop automatic approvals and ask running agents to pause. Changes already made stay in the workspace."
        submit("Revoke access", command, effect)
    }
}

@MainActor
struct WaitingRequests: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext

    var body: some View {
        ForEach(context.sessionRequests, id: \.id) { item in
            let target = item["target"]
            let session = context.sessions.first { $0["id"] == target["session_id"] }
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: item["title"].text).font(.headline)
                if let session { sessionLabel(session) }
                if item["reason"].filled { prose(item["reason"].text).font(.callout) }
                Button(target["kind"] == "permission_request" ? "Review permission" : "Open waiting session") {
                    context.openAttention(item)
                }.desktopAction(.navigation)
            }
        }
        ForEach(context.waitingSessions, id: \.id) { session in
            VStack(alignment: .leading, spacing: 4) {
                Text(session["provider"] == "agy" ? "Waiting for you in Antigravity" : "Check the agent’s terminal")
                    .font(.headline)
                sessionLabel(session)
                Button("Open waiting session") { context.openSession(session.id) }.desktopAction(.navigation)
            }
        }
        if context.task["permission_waiting"].flag &&
            !context.sessionRequests.contains(where: { $0["target"]["kind"] == "permission_request" }) {
            Text("The permission request is unavailable. Refresh to find the current request.").foregroundColor(studio.colors.warning)
        }
    }

    private func sessionLabel(_ session: J) -> some View {
        let provider = WorkspaceTicket.providerName(session["provider"].text)
        return Text(verbatim: "\(session["role"].words.capitalized) · \(provider) · \(session.id.suffix(8))")
            .font(.callout).foregroundColor(studio.muted).textSelection(.enabled)
    }
}

@MainActor
struct DecisionsView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @State private var search = ""

    var body: some View {
        let context = DecisionContext(model)
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Image(systemName: "magnifyingglass").foregroundColor(studio.muted)
                TextField("Find a task, request or decision ID", text: $search).desktopFind(priority: 1)
                    .textFieldStyle(.roundedBorder).accessibilityLabel("Find tasks and decisions")
                if !search.isEmpty { Button("Clear") { search = "" }.desktopAction(.navigation) }
                UnsentReviewDrafts(model: model, excluding: context.showsResultDecision ? ChangeTarget(context)?.reviewScope : nil)
                Button("Refresh") { model.refresh() }.desktopAction(.secondary).disabled(model.refreshing)
            }.padding(.horizontal, 16).padding(.top, 12)
            if context.task.isNull || (!search.trimmed.isEmpty && context.target["kind"] == "recovery_record") {
                taskList
            } else if !context.targetMatches || context.task["project_id"] != context.project["id"] {
                Text("This decision changed. Refresh and choose it again.").padding()
                if context.task["project_id"] == context.project["id"] {
                    TargetReviewEntry(model: model, task: context.task)
                }
            } else if context.target["kind"] == "recovery_record" {
                TargetReviewEntry(model: model, task: context.task)
                recoveryLink(context)
            } else {
                ZStack {
                    TaskDecisions(context: context).id(context.key)
                        .opacity(search.trimmed.isEmpty ? 1 : 0)
                        .disabled(!search.trimmed.isEmpty)
                        .accessibilityHidden(!search.trimmed.isEmpty)
                    if !search.trimmed.isEmpty { taskList }
                }
            }
        }
        .reviewTicketFolder(model, project: model.project)
        .onChange(of: model.taskID) { _ in search = "" }
        .onChange(of: model.target) { _ in search = "" }
        .onChange(of: model.targetAttentionID) { _ in search = "" }
    }

    private var taskList: some View {
        let revision = model.state["revision"].text
        let query = search.trimmed
        let pending = model.state["attention"].items.filter { item in
            let target = item["target"]
            return !query.isEmpty && (model.projectID.isEmpty || target["project_id"].text == model.projectID) &&
                [item.id, target["request_id"].text, target["recovery_id"].text].contains {
                    $0.localizedCaseInsensitiveContains(query)
                }
        }
        let explorer = Dictionary(grouping: model.state["trip_explorer"].items, by: { $0["attempt_id"].text })
        let tasks = model.state["tasks"].items.filter { task in
            guard model.projectID.isEmpty || task["project_id"].text == model.projectID else { return false }
            if query.isEmpty || task["title"].text.localizedCaseInsensitiveContains(query) ||
                task.id.localizedCaseInsensitiveContains(query) { return true }
            let attempt = task["active_attempt"]
            let reviews = task["reviews"].items.map(\.id)
            let choices = attempt["progression"]["decisions"].items.map { $0["decision"]["operation_id"].text }
            let decisions = (explorer[attempt.id] ?? []).map(\.id)
            return (reviews + choices + decisions).contains { $0.localizedCaseInsensitiveContains(query) }
        }
        return VStack(alignment: .leading, spacing: studio.gap) {
            Text(verbatim: model.projectID.isEmpty ? "All projects" : model.project["display_name"].text)
                .font(studio.title).padding(.horizontal, studio.inset)
            Text(tasks.isEmpty && pending.isEmpty ? "No matching tasks. Clear search or choose another project." : "Select a request or task to review its decisions.")
                .padding(.horizontal, 16)
            List {
                ForEach(pending, id: \.id) { item in
                    Button {
                        guard revision == model.state["revision"].text else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        model.openAttention(item["target"], id: item.id)
                        if model.targetAttentionID == item.id { search = "" }
                    } label: {
                        VStack(alignment: .leading, spacing: 5) {
                            Text(verbatim: item["title"].text).font(.headline)
                            Text(verbatim: item.id).font(.caption.monospaced()).foregroundColor(studio.muted)
                        }
                    }.buttonStyle(.plain).disabled(item["target"].isNull)
                }
                ForEach(tasks, id: \.id) { task in
                    taskRow(task, revision: revision)
                }
            }
        }
    }

    private func taskRow(_ task: J, revision: String) -> some View {
        Button {
            model.openOverview(.decisions, revision: revision, project: task["project_id"].text, task: task.id)
            if model.taskID == task.id && model.target.isNull { search = "" }
        } label: {
            HStack {
                Text(verbatim: task["title"].text).font(.headline).fixedSize(horizontal: false, vertical: true)
                Spacer()
                let status = task["lifecycle"] == "backlog" ? "Draft" : task["lifecycle"].words.capitalized
                VStack(alignment: .trailing) {
                    if let end = model.state.taskEnd(for: task), end.hasIntent {
                        StudioBadge(end.phase.label)
                    } else {
                        let attempt = task["active_attempt"]
                        let notice = model.state.targetNotice(for: task)
                        if task.mainCheckout && !task["archived"].flag && !task["lifecycle"].oneOf("done", "cancelled", "ended") {
                            StudioBadge("Original folder · Legacy", .pending)
                        } else if attempt["phase"] == "awaiting_plan_approval" && task.automaticTaskStep == nil {
                            StudioBadge(task.targetPlanLabel(notice), .pending)
                        } else if attempt["phase"] == "planning" && task["workflow"]["family"] != "single_agent" && task["lifecycle"] == "in_progress" {
                            StudioBadge(task.targetPlanLabel(notice, waiting: true))
                        } else {
                            StudioBadge(task.serviceAcceptanceLabel ?? attempt["progression"].acceptanceLabel ?? status)
                        }
                    }
                    Text(verbatim: task.id).font(.caption.monospaced()).foregroundColor(studio.muted)
                }
                Image(systemName: "chevron.right").foregroundColor(studio.muted)
            }.padding(.vertical, 6).contentShape(Rectangle())
        }.buttonStyle(.plain)
    }

    private func recoveryLink(_ context: DecisionContext) -> some View {
        let target = context.target
        let item = context.state["attention"].items.first {
            $0["target"] == target && (context.attentionID == nil || $0.id == context.attentionID)
        } ?? .null
        return ScrollView {
            DecisionPanel("Recovery required", "arrow.counterclockwise") {
                prose(context.task["title"].text).font(.title3)
                prose(item["reason"].text)
                facts("Run \(target["attempt_id"].text)\nRecovery record \(target["recovery_id"].text)")
                TaskControls(context: context).endRecovery
                Text("In Diagnostics, match this record and run before deciding how to recover.")
                Button("Open Diagnostics") {
                    guard context.current, context.targetMatches else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.navigate(.diagnostics)
                }
                Button("Review all task decisions") { model.navigate(.decisions) }
            }.padding(16)
        }
    }
}

private func validReport(_ record: J) -> Bool {
    guard ["report", "rework_request"].contains(record["kind"].text), !record.id.isEmpty,
          record["created_at"].filled, case .string = record["summary"] else { return false }
    return ["role", "outcome", "plan", "review_kind"].allSatisfy {
        if case .string = record[$0] { return true }
        return record[$0].isNull
    }
}

private func validInput(_ source: J, attempt: J) -> Bool {
    if source.isNull { return true }
    guard source["attempt_id"] == attempt["id"], ["question", "blocked"].contains(source["kind"].text) else { return false }
    if source["state"] == "unavailable" {
        return source["report"].isNull && source["unavailable_reason"].filled
    }
    let report = source["report"]
    let outcome: J = source["kind"] == "question" ? "needs_input" : "blocked"
    return source["state"] == "available" && source["role_generation_id"].filled && source["role"].filled &&
        validReport(report) && report["kind"] == "report" && report["id"] == source["result_id"] &&
        report["role"] == source["role"] && report["outcome"] == outcome && report["superseded_by_native_turn"].isNull
}

private struct OpenPlan: Identifiable {
    let key: [String]
    let attempt: J
    var id: String { attempt.id }
}

@MainActor
private struct TaskDecisions: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @State private var content: J = .null
    @State private var readError = ""
    @State private var reload = 0
    @State private var openedPlan: OpenPlan?

    private var task: J { context.task }
    private var attempt: J { context.attempt }
    private var reports: J {
        content["task_id"] == task["id"] && content["attempt_id"] == attempt["id"] &&
            content["content_revision"] == attempt["content_revision"] ? content : .null
    }
    private var checksFirst: Bool {
        context.live && (context.model.selectedServiceCheck != nil || ["checks", "awaiting_checks"].contains(context.phase) ||
            (context.currentRun && context.run["stage"] == "awaiting_selected_checks"))
    }
    private var decisionFirst: Bool {
        context.showsResultDecision || context.planDecision || (!context.main && ReviewReplacement(task: task, in: context.state) != nil)
    }
    private var sections: [String] {
        if context.state.endBlocksWork(task) {
            return attempt.isNull ? ["Controls", "Task notes"] : ["Controls", "Saved files", "Reports", "Task notes"]
        }
        if context.beforeStart { return ["Controls", "Task notes"] }
        let end = ["Saved files", "Reports", "Task notes"]
        if context.acceptedResult { return ["Accepted changes", "Controls", "Decision", "Checks"] + end }
        if checksFirst { return ["Checks", "Decision", "Controls"] + end }
        if decisionFirst { return ["Decision", "Checks", "Saved files", "Controls", "Reports", "Task notes"] }
        return ["Controls", "Decision", "Checks"] + end
    }

    var body: some View {
        ScrollViewReader { scroll in
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(verbatim: context.project["display_name"].text)
                            .font(.caption.bold()).foregroundColor(studio.colors.accent)
                        Text(verbatim: task["title"].text).font(studio.title).lineLimit(2).help(task["title"].text)
                    }
                    Spacer()
                    if !context.single && attempt["plan"].filled {
                        Button("Open full plan") {
                            openedPlan = OpenPlan(key: context.key, attempt: attempt)
                        }.desktopAction(.secondary)
                    }
                    Menu("Jump to") {
                        ForEach(sections, id: \.self) { name in
                            Button(name) { scroll.scrollTo(name, anchor: .top) }
                        }
                    }.fixedSize()
                    Button("History") { context.model.navigate(.history) }.desktopAction(.navigation)
                }.padding(.horizontal, 16)
                TargetReviewEntry(model: context.model, task: task).padding(.horizontal, 16)
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        AcceptedChanges(context: context).id("Accepted changes")
                        if let id = context.attentionID {
                            let selected = context.state.row("attention", id)
                            Text(verbatim: selected["title"].text).font(.headline)
                            facts("Request " + id)
                        }
                        status.studioCard()
                        TaskPlaces(state: context.state, task: task)
                        LocalReviewCommits(model: context.model, task: task)
                        EndTaskControls(model: context.model, task: context.task, project: context.project)
                        if context.state.endBlocksWork(context.task) {
                            VStack(alignment: .leading) {
                                context.openTask
                                TaskControls(context: context).endRecovery
                            }.id("Controls")
                            if !context.attempt.isNull {
                                if !attempt["progression"].isNull {
                                    ProgressionSummary(view: attempt["progression"], historyOnly: true)
                                }
                                let runs = context.matching("checks")
                                if !runs.isEmpty {
                                    StudioDisclosure("Recorded checks for this run") {
                                        rows(runs) { CheckEvidence(run: $0, candidate: attempt["candidate_hash"]) }
                                    }
                                }
                                CandidateFiles(context: context).id("Saved files")
                                reportList.id("Reports")
                            }
                        } else if context.beforeStart {
                            controls.id("Controls")
                            if !context.main {
                                StudioDisclosure("What happens next") {
                                    Text("Once work starts, you can review reports, checks and saved files here.")
                                }
                            }
                        } else {
                            if checksFirst { checks.id("Checks") }
                            if !decisionFirst && !checksFirst { controls.id("Controls") }
                            decisions.id("Decision")
                            if !checksFirst { checks.id("Checks") }
                            if checksFirst { controls.id("Controls") }
                            Group { CandidateFiles(context: context).id(context.snapshot.id) }.id("Saved files")
                            if decisionFirst && !checksFirst { controls.id("Controls") }
                            reportList.id("Reports")
                        }
                        TaskComments(context: context).id("Task notes")
                    }
                    .padding(.horizontal, studio.inset).padding(.vertical, 2)
                }
                .onChange(of: context.target) { _ in
                    scroll.scrollTo(sections[0], anchor: .top)
                }
                .onChange(of: context.phase) { _ in
                    if checksFirst || decisionFirst { scroll.scrollTo(sections[0], anchor: .top) }
                }
                .onChange(of: context.acceptedResult) { accepted in
                    if accepted { scroll.scrollTo("Accepted changes", anchor: .top) }
                }
                if context.showsResultDecision || context.planDecision {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        Divider()
                        if context.showsResultDecision {
                            ResultDecision(context: context).padding(.horizontal, studio.inset)
                        } else {
                            PlanConsent(context: context).padding(.horizontal, studio.inset)
                        }
                    }
                    .padding(.bottom, studio.gap)
                    .background(studio.colors.paper)
                }
            }
        }
        .sheet(item: $openedPlan) { plan in
            PlanReader(model: context.model, key: plan.key, original: plan.attempt).desktopDialog()
        }
        .task(id: [context.state["revision"].text, attempt["content_revision"].text, String(reload)]) {
            guard !attempt.id.isEmpty, reports.isNull else { return }
            await readContent()
        }
    }

    private var controls: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if context.reviewingResult && !context.providerHeld && context.recoveries.isEmpty {
                StudioDisclosure("Task controls and earlier requests") { TaskControls(context: context) }
            } else {
                TaskControls(context: context)
            }
            if !attempt.id.isEmpty {
                questions
                if !context.single {
                    GuidancePanel(context: context)
                        .id([context.manager.id, context.manager["role_generation_id"].text, context.manager["transcript_epoch"].text])
                    if instructionConflict { InstructionReview(context: context) }
                }
            }
        }
    }

    private var status: some View {
        let progress = task["progress"]
        let family = context.single ? "Single agent" : "TRIP"
        let status: String
        if let end = context.state.taskEnd(for: task), end.hasIntent {
            status = end.phase.label
        } else if context.terminal {
            status = task.serviceAcceptanceLabel ?? attempt["progression"].acceptanceLabel ?? (task["archived"].flag ? "Archived" : task["lifecycle"].words.capitalized)
        } else if context.main && !context.reviewingResult { status = "Original folder · Legacy" }
        else if task["lifecycle"] == "backlog" { status = "Draft" }
        else if context.queuedWriterTest { status = "Agent check" }
        else if task["lifecycle"] == "ready" { status = "Queued" }
        else if checksFirst { status = "Selected checks" }
        else if context.decidingLocally { status = "Checking the result for local acceptance" }
        else if context.reviewingResult { status = "Ready for your review" }
        else if task["task_access"]["state"] == "blocked" { status = task["task_access"].accessTitle + " needs attention" }
        else if let step = task.automaticTaskStep { status = step }
        else if !context.single && context.phase == "planning" { status = task.targetPlanLabel(context.state.targetNotice(for: task), waiting: true) }
        else if context.phase == "awaiting_plan_approval" { status = task.targetPlanLabel(context.state.targetNotice(for: task)) }
        else if context.phase == "awaiting_implementation_authorization" { status = "Review permission to change files" }
        else { status = attempt["phase"].filled ? attempt["phase"].words.capitalized : task["lifecycle"].words.capitalized }
        return VStack(alignment: .leading, spacing: 7) {
            HStack {
                Text(verbatim: status).font(.title3.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                StudioBadge(family)
            }
            if task["lifecycle"] == "ending" {
                Text("Review the End request before taking further action.")
            } else if context.terminal {
                Text("This task is read-only. You can still save a note.")
            } else if context.main {
                Text(context.beforeStart ? "Review the workspace in Task settings or create a new draft." : retiredCheckoutNotice)
            } else if context.needsTeamSetup {
                Text(verbatim: context.setupHint + " Your draft is saved.")
            } else if context.queuedWriterTest {
                Text(verbatim: writerTestStatus(task, project: context.project, state: context.state))
            } else if context.run["probe_admission_id"].filled && context.run["stage"] == "waiting_to_start" {
                Text("Continue this agent check in Project setup.")
            } else if !checksFirst && !decisionFirst && progress["waiting_reason"].filled {
                prose(progress["waiting_reason"].text)
            }
            if context.retired { Text("This preset is retired. Its recorded work remains available for review.") }
            ForEach(context.sessions.filter { $0["first_use_id"].present }, id: \.id) { session in
                if let observation = session.firstUseObservation {
                    HStack {
                        facts(session["role"].text.roleTitle + " · " + observation)
                        Spacer()
                        Button("Open session") { context.openSession(session.id) }.desktopAction(.navigation)
                    }
                }
            }
            WaitingRequests(context: context)
            StudioDisclosure("Task and expected results") {
                VStack(alignment: .leading, spacing: 6) {
                    prose(task["title"].text).font(.headline)
                    prose(task["description"].text)
                    rows(task["acceptance_criteria"].items) { prose("• " + $0.text) }
                    prose(context.workspace)
                    if progress["waiting_reason"].filled { prose(progress["waiting_reason"].text) }
                    facts([progress["responsible"].words, progress["responsible_role"].words, progress["activity"].words]
                        .filter { !$0.isEmpty }.joined(separator: " · "))
                    facts("Task \(task.id) · version \(context.version.digits)\nRun \(attempt.id.isEmpty ? "not started" : attempt.id) · \(attempt["status"].words)")
                    if attempt["parent_attempt_id"].filled { facts("Rework of \(attempt["parent_attempt_id"].text)") }
                    if attempt["human_acceptance_at"].filled { facts("Accepted \(attempt["human_acceptance_at"].localTime)") }
                    if let label = task.serviceAcceptanceLabel {
                        facts(label + " " + task["task_access"]["status"]["decided_at"].localTime + ". Not published or merged by this decision.")
                    }
                }
            }
            if context.model.pending != nil {
                Text("Check request status before sending another decision.").foregroundColor(studio.colors.warning)
            }
        }
    }

    private var instructionConflict: Bool {
        context.live && (task["progress"]["reason_code"] == "workflow.attempt_readiness_stale" ||
            context.recoveries.contains { item in
                item["retry_prerequisite"].filled ||
                    item["detail"]["cause"].text.contains("worktree policy file changed after verified materialization:")
            })
    }

    @ViewBuilder private var decisions: some View {
        if context.single {
            SingleRun(context: context)
                .id([attempt.id, context.run["result"].id, context.run["result"]["candidate_hash"].text,
                     context.run["guidance_change_hash"].text, context.run["resume"]["session_id"].text,
                     context.run["resume"]["transcript_epoch"].text, attempt["content_revision"].text])
        } else if !attempt.id.isEmpty {
            if !attempt["progression"].isNull { ProgressionPanel(context: context) }
            TripDecisions(context: context)
        } else {
            Text("Plan and result decisions appear after work starts.")
        }
    }

    private var checks: some View {
        DecisionPanel("Selected checks", "checkmark.square") {
            if !context.main && context.project.checksHeld {
                Label("New checks are on hold. Open Queue preview → Run limits on the board to release them. Running checks continue.",
                      systemImage: "pause.circle")
            }
            if context.live && context.attempt["status"] == "needs_input" {
                let reason = context.single ? context.run["stage_reason"] : context.task["progress"]["waiting_reason"]
                if reason.filled { prose(reason.text) }
            }
            if context.single {
                SingleChecks(context: context)
            } else {
                TripChecks(context: context)
            }
            let runs = context.matching("checks")
            if !runs.isEmpty {
                StudioDisclosure("Recent checks for this run (\(runs.count))") {
                    rows(runs) { run in
                        Divider()
                        CheckEvidence(run: run, candidate: attempt["candidate_hash"])
                    }
                }
            }
        }
    }

    private func readContent() async {
        readError = ""
        do {
            content = try await context.readReports()
        } catch {
            if !Task.isCancelled { readError = error is CancellationError ? DesktopError.stale.localizedDescription : error.localizedDescription }
        }
    }

    private var questionTarget: J {
        if context.target["kind"] == "session" { return context.target }
        return context.state["attention"].items.first {
            let target = $0["target"]
            return $0["action"]["kind"] == "answer_question" && target["kind"] == "session" &&
                target["project_id"] == task["project_id"] && target["task_id"] == task["id"] &&
                target["attempt_id"] == attempt["id"]
        }?["target"] ?? .null
    }

    @ViewBuilder private var questions: some View {
        let source = reports["current_input"]
        let target = questionTarget
        if context.live && !context.failedProbe && (!source.isNull || !target.isNull ||
            (task["attention"] == "needs_input" && !context.decidingResult && !checksFirst && !decisionFirst)) {
            DecisionPanel("What the agent needs", "questionmark.bubble") {
                if reports.isNull {
                    loadingReports
                } else if source["state"] == "available" {
                    let report = source["report"]
                    prose("\(source["role"].words) · \(source["kind"].words) · \(report["created_at"].localTime)").font(.headline)
                    prose(report["summary"].text)
                    context.recordLinks(report)
                    facts("Report \(report.id) · generation \(source["role_generation_id"].text)")
                    if context.main {
                        Text("This saved request is available for inspection only.")
                    } else if context.single {
                        Text("Choose Resume agent to send your answer when available.")
                    } else if source["kind"] == "question" && !target.isNull {
                        let manager = context.manager
                        if context.runningManager && manager["id"] == target["session_id"] &&
                            manager["role_generation_id"] == target["role_generation_id"] &&
                            (source["role"] != "manager" || source["role_generation_id"] == manager["role_generation_id"]) {
                            if context.managerAcceptsMessages {
                                ManagerMessage(context: context, session: manager, question: report.id)
                                    .id([report.id, manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
                            } else if context.managerKeyboardOnly {
                                context.managerKeyboardHelp
                            } else {
                                Text("This Manager can’t receive a live reply. Review the task controls before continuing.")
                            }
                        } else {
                            Text("The Manager for this question is no longer available. Refresh to check the current session.")
                        }
                    } else {
                        Text("This pause doesn’t need a reply. Resolve the issue, then review Task controls.")
                    }
                } else if source["state"] == "unavailable" {
                    Text("The exact report for this request is unavailable. Refresh or inspect History.")
                    facts("Reason · \(source["unavailable_reason"].words) · report \(source["result_id"].text)")
                } else {
                    Text("No agent question is linked to this wait. Review the run controls and selected checks.")
                }
            }
        }
    }

    @ViewBuilder private var loadingReports: some View {
        if readError.isEmpty {
            ProgressView("Loading reports…").controlSize(.small)
        } else {
            prose(readError)
            Button("Reload reports") { reload += 1 }
        }
    }

    private var reportList: some View {
        DecisionPanel("Agent reports and feedback", "doc.text") {
            if attempt.id.isEmpty {
                Text("Work has not started.")
            } else if reports.isNull {
                loadingReports
            } else {
                if reports["truncated"].flag { Text("Only the most recent reports are available here. Open History for earlier work.") }
                if reports["records"].items.isEmpty { Text("No reports are recorded for this run.") }
                rows(Array(reports["records"].items.reversed())) { record in
                    let title = record["kind"] == "rework_request" ? "Your change request" :
                        record["role"].words + " · " + record["outcome"].words
                    StudioDisclosure(title + " · " + record["created_at"].localTime) {
                        VStack(alignment: .leading, spacing: 6) {
                            if !record["superseded_by_native_turn"].isNull {
                                prose("A later response replaced this report at \(record["superseded_by_native_turn"]["superseded_at"].localTime).")
                            }
                            prose(record["summary"].text)
                            context.recordLinks(record)
                            if record["plan"].filled && record["plan"] != record["summary"] {
                                StudioDisclosure("Plan in this report") { prose(record["plan"].text) }
                            }
                            facts("Record \(record.id)")
                        }
                    }
                }
            }
        }
    }
}

@MainActor
private struct PlanReader: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let key: [String]
    @State private var original: J
    @Environment(\.dismiss) private var dismiss

    init(model: DesktopModel, key: [String], original: J) {
        self.model = model
        self.key = key
        _original = State(initialValue: original)
    }

    var body: some View {
        let current = DecisionContext(model)
        let attempt = current.attempt
        let sameTask = key == current.key && model.page == .decisions && current.targetMatches && !current.single
        let samePlan = sameTask && original["plan_hash"] == attempt["plan_hash"] &&
            original["content_revision"] == attempt["content_revision"] &&
            original["plan"].text.utf8.elementsEqual(attempt["plan"].text.utf8)
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Full plan").font(studio.title)
                StudioBadge("Read only")
                Spacer()
                Button("Close") { dismiss() }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }
            if samePlan {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        prose(current.task["title"].text).font(.headline)
                        if original["phase"] != attempt["phase"] || current.terminal {
                            Text("The earlier decision has ended. This plan is shown for context.")
                        } else {
                            Text("Reading this plan grants no approval. Close it to review the available decisions.")
                        }
                        StudioDisclosure("Plan details") {
                            facts("Plan \(attempt["plan_hash"].text)\nRun \(attempt.id) · content \(attempt["content_revision"].text)")
                        }
                        prose(attempt["plan"].text)
                        current.planLinks
                    }.studioCard().padding(2)
                }
            } else {
                Text("The task or plan changed. Open the current plan before deciding.")
                if sameTask && attempt["plan"].filled {
                    Button("Open current plan") { original = attempt }.desktopAction(.primary)
                }
            }
        }.padding(20).frame(minWidth: 620, idealWidth: 740, minHeight: 420, idealHeight: 610)
    }
}

@MainActor
private struct TaskControls: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    private var task: J { context.task }
    private var attempt: J { context.attempt }
    private var verification: J {
        context.state["controls"].items.first {
            $0["kind"] == "main_checkout_verify" &&
                ($0["payload"]["task_id"] == task["id"] || (!attempt.id.isEmpty && $0["attempt_id"] == attempt["id"])) &&
                ($0["attempt_id"].isNull || $0["attempt_id"] == attempt["id"]) &&
                !["finished", "cancelled", "rejected", "failed", "expired", "superseded"].contains($0["state"].text)
        } ?? .null
    }
    private var restart: [J] { context.matching("restart_candidates") }

    var body: some View {
        DecisionPanel("Task controls", "slider.horizontal.3") {
            if context.decisions.isEmpty && !context.terminal {
                Text("Task controls are unavailable. Refresh before continuing.")
            }
            if !context.main, !context.needsTeamSetup, !context.queuedWriterTest,
               let blocker = context.decision.fields["primary_blocker"], blocker["message"].filled,
               blocker["message"] != task["progress"]["waiting_reason"] || context.terminal {
                prose(blocker["message"].text)
                let owner = blocker["owner"].decisionOwner
                if !owner.isEmpty { Text("Waiting on \(owner)").foregroundColor(studio.muted) }
            }
            if context.providerHeld {
                Text("Work is on hold. Review the session and the provider’s instructions before continuing.")
                ForEach(context.heldSessions, id: \.id) { session in
                    Button("Review \(session["role"].words) session") {
                        context.openSession(session.id)
                    }.desktopAction(.navigation)
                }
            }
            if !context.terminal {
                ordinary
                if !context.main && !context.single && context.live { managerRecovery }
                continuations
                if !context.recoveries.isEmpty || !restart.isEmpty {
                    recovery
                }
            }
            if !context.controls.isEmpty {
                StudioDisclosure("Earlier requests (\(context.controls.count))") {
                    rows(context.controls) { control in
                        prose("\(control["kind"].words) · \(control["state"].words) · \(control["updated_at"].localTime)")
                        if control["payload"]["next_action"].filled { prose(control["payload"]["next_action"].text) }
                        if control["payload"]["failure"].filled { prose(control["payload"]["failure"].text) }
                        if control["payload"]["actor"].filled { prose("Actor · " + control["payload"]["actor"].words) }
                        facts("Request \(control.id)")
                    }
                }
            }
            if !context.decisions.isEmpty {
                StudioDisclosure(context.main ? "Recorded decision policy" : "What needs to happen next") {
                    rows(context.decisions) { decision in
                        Divider()
                        prose("\(decision["disposition"].words) · \(decision["ownership"]["owner"].decisionOwner)")
                        facts(decision["reason_code"].words)
                        if decision["primary_blocker"]["message"].filled { prose(decision["primary_blocker"]["message"].text) }
                        rows(decision["prerequisites"].items) { item in
                            let reason = item["message"].filled ? item["message"].text : item["code"].words
                            prose("\(item["state"].words) · \(item["owner"].decisionOwner) · \(reason)")
                        }
                        if decision["next_action"]["operation"].filled {
                            facts("Next · \(decision["next_action"]["operation"].words) · \(decision["next_action"]["enabled"].flag ? "available" : "waiting")")
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder private var ordinary: some View {
        if task["lifecycle"] == "backlog" && !context.main {
            if context.teamAccess.folderChanged || context.needsTeamSetup && !context.state.workflowForProject(context.project.id).tripReady {
                context.reviewProject
            }
            else { context.openTask }
        } else {
            let pending = verification
            let specialPause = pending["state"] == "awaiting_native_evidence"
            let fresh = context.actions.contains { $0["kind"] == "continue_fresh_dispatch" || $0["kind"] == "fresh_accounted_retry" }
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 175), alignment: .leading)], alignment: .leading) {
                if context.allows("continue") && pending.isNull && !fresh && !context.queuedWriterTest && !context.run["probe_admission_id"].filled {
                    Button("Continue automatically") { context.control("continue", "Continue automatically", "Resume automatic work on this task. Agents can use provider quota.") }
                }
                if context.allows("run_next") && pending.isNull && !context.queuedWriterTest && !context.run["probe_admission_id"].filled {
                    let prepare = task["lifecycle"] == "ready"
                    let title = prepare ? "Prepare only" : "Run one step"
                    Button(title) {
                        context.control("run_next", title, prepare ? "Prepare the workspace and pause before agent work." :
                            "Run one step and pause again. This can use provider quota.")
                    }
                }
                if context.allows("pause_after_role") {
                    Button("Pause after this step") {
                        context.control("pause_after_role", "Pause after this step", "Let this step finish before pausing the task.")
                    }
                }
                if context.allows("pause_now") && !specialPause {
                    Button("Pause now") {
                        context.control("pause_now", "Pause now", "Ask all work on this task to stop. Check the recorded stops to confirm exit.")
                    }
                }
                if context.allows("retry") {
                    Button("Retry") { context.control("retry", "Retry", "Request another attempt at the blocked work. This can use provider quota.") }
                }
            }
            if context.allows("cancel") || (context.single && context.live && context.run["attempt_id"] == attempt["id"] &&
                context.run["available_actions"].includes("cancel")) {
                Button("Cancel task…", role: .destructive) {
                    context.control("cancel", "Cancel task", "Request a stop for all work on this task and keep the history.")
                }.desktopAction(.destructive)
            }
            if !pending.isNull {
                prose("Original folder verification · \(pending["state"].words)")
                if specialPause && context.allows("pause_now") && !pending.id.isEmpty {
                    Button("Stop verification and keep task paused") {
                        context.control("pause_now", "Stop verification", "Stop verification \(pending.id) without granting proof.",
                                        payload: ["verification_control_id": pending["id"]])
                    }
                }
            }
            if specialPause {
                Text("Inspect the earlier check in Sessions. Stopping it grants no permission.")
                Button("Review sessions") { context.model.navigate(.sessions) }
            } else if context.main && context.beforeStart {
                context.openTask
            }
        }
    }

    @ViewBuilder private var managerRecovery: some View {
        let session = context.manager
        if context.controls.contains(where: {
            $0["kind"] == "manager_stop" && $0["state"] == "held" &&
                !session.id.isEmpty && $0["payload"]["manager_session_id"] == session["id"]
        }), session["has_newer_generation"].no {
            Text("The Manager is paused. Other agents may still be working.")
            Button("Continue Manager") {
                context.control("continue_manager", "Continue Manager", "Release the Manager hold for this task. Work can use provider quota.")
            }
        }
    }

    @ViewBuilder var endRecovery: some View {
        if context.state.taskEnd(for: task)?.phase == .held {
            let stops = context.heldStops
            let showRecords = context.target["kind"] != "recovery_record" && !context.recoveries.isEmpty
            if !stops.isEmpty || showRecords {
                DecisionPanel("Finish stopping this task", "stop.circle") {
                    Text("A stop request does not prove exit. After recovery, retry End to verify the task and its workspace.")
                    context.stopControls(stops)
                    if showRecords { recovery }
                }
            }
        }
    }

    private var continuations: some View { continuationRows(context.actions) }

    private func continuationRows(_ actions: [J]) -> some View {
        rows(actions) { action in
            let binding = action["binding"]
            Divider()
            prose("\(action["kind"].words.capitalized) · \(action["owner"].decisionOwner)").font(.headline)
            prose(action["reason"].text)
            if binding["session_id"].filled { facts("\(binding["role"].words) · session \(binding["session_id"].text)") }
            if action["waiting_for"].filled { prose("Waiting for " + action["waiting_for"].text) }
            if action["deadline_at"].filled { facts("Deadline " + action["deadline_at"].localTime) }
            if action["accounting_note"].filled { prose(action["accounting_note"].text) }
            if context.main && !context.offered(action) {
                Text("Unavailable for this original folder task.").foregroundColor(studio.muted)
            } else if action["kind"] == "replace_stale_authority" && context.matches(binding) && !context.terminal {
                if context.beforeStart {
                    context.openTask
                } else {
                    Text("Check the AI tool’s version and sign-in. If this run can’t resume, start a new task with a supported agent.")
                    Button("Check AI tools") { context.model.openProviders(.overview) }
                }
            } else if action["kind"] == "exact_resume",
                      let issue = task.reviewerResumeLimit(for: context.sessions.first { $0["id"] == binding["session_id"] } ?? .null) {
                prose(issue).foregroundColor(studio.colors.warning)
            } else if context.offered(action) {
                continuation(action, binding)
            } else if !action["enabled"].flag {
                Text("This action is unavailable.").foregroundColor(studio.muted)
            } else if !context.matches(binding) {
                Text("The request no longer matches this task. Refresh to see the current decision.").foregroundColor(studio.colors.warning)
            }
        }
    }

    private func confirmResume(_ session: J, _ title: String, _ input: J, _ detail: String) {
        if context.single {
            context.submit(title, input, detail, route: .operation)
            return
        }
        let launch = session["launch"]
        guard !session.isNull, launch["provider"] == session["provider"], launch["provider"].filled,
              launch["model"].filled, launch["effort"].filled else {
            context.model.showError("The previous agent settings are unavailable. Refresh and review restart options in Diagnostics.")
            return
        }
        preflightTripResume(launch, model: context.model, expectedVersion: launch["executable_version"].text) { warning in
            let effect = [detail, warning, "The service checks whether this session can resume. A successful launch can use provider quota."]
                .filter { !$0.isEmpty }.joined(separator: "\n")
            context.submit(title, input, effect, route: .operation)
        }
    }

    @ViewBuilder private func continuation(_ action: J, _ binding: J) -> some View {
        let session = context.sessions.first { $0["id"] == binding["session_id"] } ?? .null
        let generation = binding["role_generation_id"].filled && session["role_generation_id"] == binding["role_generation_id"]
        let exact = generation && session["transcript_epoch"].filled && session["transcript_epoch"] == binding["transcript_epoch"]
        let restartMember = restart.contains {
            $0["session_id"] == binding["session_id"] && $0["state"] == binding["candidate_state"] && $0["task_id"] == task["id"]
        }
        let detail = "\(action["reason"].text)\nSession \(binding["session_id"].text) · generation \(binding["role_generation_id"].text)"
        switch (action["kind"].text, action["operation"].text) {
        case ("exact_resume", "role_resume"):
            if exact && !context.single && context.live && !context.providerHeld && session["status"] == "exited" &&
                session["process_group_quiescent"].yes && session["has_newer_generation"].no && session["validation_cell"].isNull {
                Button("Resume the stopped session") {
                    confirmResume(session, "Resume the stopped session", ["kind": "role_resume", "session_id": session["id"],
                        "expected_epoch": session["transcript_epoch"], "prompt": ""], detail + "\nEpoch \(session["transcript_epoch"].text)")
                }
            }
        case ("exact_resume", "restart_resume"), ("continue_fresh_dispatch", "continue"):
            if context.live && !context.retired && !context.failedProbe && !context.providerHeld && restartMember &&
                binding["task_id"] == task["id"] && binding["attempt_id"] == attempt["id"] &&
                binding["expected_task_version"] == context.version && binding["session_id"].filled &&
                binding["role_generation_id"].filled && (session.isNull || (generation && session["has_newer_generation"].no &&
                    binding["settings_revision"] == session["config_revision"])) {
                if action["operation"] == "restart_resume" {
                    Button("Resume after restart") {
                        confirmResume(session, "Resume after restart", ["kind": "restart_resume", "session_ids": [binding["session_id"]]],
                                      "Resume only this session. It may need to wait for a slot.\n" + detail)
                    }
                } else {
                    Button("Continue with a new session") { context.control("continue", "Continue with a new session", detail) }
                }
            }
        case ("fresh_accounted_retry", "fresh_accounted_retry"):
            if exact && context.live && !context.single && !context.providerHeld && binding["rejection_event_id"].filled &&
                binding["resume_count"] == session["resume_count"] && binding["config_revision"] == session["config_revision"] &&
                binding["role"] == session["role"] && session["has_newer_generation"].no {
                Button("Start a fresh session") {
                    preflightTripProbe(TripSessionProbe(retrying: session, task: task), model: context.model) {
                        context.control("continue", "Start a fresh session", "Use one of the remaining paid calls or reviews. The earlier session stays in history.\n" + detail,
                                        payload: ["resume_rejection": binding])
                    }
                }
            }
        case ("retry_graceful_stop", "retry_graceful_stop"), ("force_stop_exact_process", "force_stop_exact_process"):
            if exact && !binding["process_identity"].fields.isEmpty && binding["process_identity"] == session["process_identity"] &&
                context.recoveries.contains(where: { $0["id"] == binding["recovery_id"] && $0["session_id"] == session["id"] }) {
                let force = action["kind"] == "force_stop_exact_process"
                let title = force ? "Force stop this process" : "Ask it to stop again"
                let request: J = ["kind": action["kind"], "task_id": task["id"], "expected_version": context.version,
                    "session_id": session["id"], "role_generation_id": session["role_generation_id"],
                    "transcript_epoch": session["transcript_epoch"], "process_identity": binding["process_identity"]]
                Button(title, role: force ? .destructive : nil) {
                    context.submit(title, request, (force ? "Force stopping can interrupt writes.\n" : "") +
                        detail + "\nEpoch \(session["transcript_epoch"].text)\n" + evidenceLines(binding["process_identity"]))
                }.desktopAction(force ? .destructive : .secondary)
                    .disabled(!context.state.matchesStopProcess(request) || !context.model.terminalOwner.isEmpty ||
                              context.model.pending != nil || context.model.busy || context.model.confirmation != nil)
            }
        case ("recover_workspace_reservation", "recover_workspace_reservation"):
            if binding["workspace_id"].filled && context.recoveries.contains(where: {
                $0["id"] == binding["recovery_id"] && $0["actionable"].yes && $0["detail"]["workspace_id"] == binding["workspace_id"]
            }) {
                workspaceActions(binding)
            }
        case ("start_managed_legacy_attempt", "normalize_legacy_task"):
            if attempt.isNull && binding["expected_task_version"] == context.version && !context.retired {
                Button("Prepare imported task…") {
                    context.submit("Prepare imported task", ["kind": "normalize_legacy_task", "task_id": task["id"],
                        "expected_version": context.version], "Prepare this imported task for queue checks. This does not launch an agent.")
                }
            }
        case ("recover_setup_apply", _):
            context.reviewProject
        case ("prepare_corrected_runtime", _), ("exact_resume", "runtime_probe_resume"):
            context.openTask
        case ("refresh_and_reconcile", _):
            Button("Refresh task") { context.model.refresh() }
        default: EmptyView()
        }
    }

    private func workspaceActions(_ binding: J) -> some View {
        HStack {
            ForEach(context.main ? ["cancel"] : ["retry", "cancel"], id: \.self) { action in
                let title = action == "retry" ? "Check workspace and retry" : "Check workspace and cancel reservation"
                Button(title) {
                    context.submit(title, ["kind": .string(action + "_workspace_reservation"), "task_id": task["id"],
                        "attempt_id": attempt["id"], "expected_version": context.version, "workspace_id": binding["workspace_id"]],
                        "Workspace \(binding["workspace_id"].text)\nRecord \(binding["recovery_id"].text)\nThis does not delete workspace files.")
                }
            }
        }
    }

    private var recovery: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            rows(context.recoveries) { record in
                prose("Recovery · \(record["detail"]["kind"].words)")
                facts("Record \(record.id) · run \(attempt.id)")
                if record["retry_prerequisite"].filled { prose(record["retry_prerequisite"].text) }
            }
            rows(restart) { member in
                prose("Restart · \(member["state"].words) · \(member["reason"].text)")
                facts("Session \(member["session_id"].text)")
            }
            Button("Review recovery and restart options in Diagnostics") { context.model.navigate(.diagnostics) }
        }
    }
}

@MainActor
struct InboxReviewBar: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if context.showsResultDecision {
                ResultDecision(context: context)
            } else {
                HStack {
                    if context.single && context.run["probe_admission_id"].filled {
                        Text("This check is part of setting up an agent.")
                        Spacer()
                        context.reviewProject
                    } else if context.terminal {
                        Text("This task is read-only.")
                        Spacer()
                        Button("Open History") { context.model.navigate(.history) }
                    } else if context.main && context.beforeStart {
                        Text("Review the workspace in Task settings or create a new draft.")
                        Spacer()
                        Button("Task settings") { context.model.navigate(.tickets) }
                    } else if !context.main, let replacement = ReviewReplacement(task: context.task, in: context.state) {
                        Label(replacement.failure, systemImage: "exclamationmark.triangle")
                        Spacer()
                        Button("Review replacement in Decisions") {
                            guard context.current else { context.model.showError(DesktopError.stale.localizedDescription); return }
                            context.model.openOverview(.decisions, revision: context.state["revision"].text,
                                                       project: context.project.id, task: context.task.id)
                        }.desktopAction(.navigation)
                    } else if context.needsTeamSetup {
                        Text(verbatim: context.setupHint)
                        Spacer()
                        if context.teamAccess.folderChanged || !context.state.workflowForProject(context.project.id).tripReady {
                            context.reviewProject
                        }
                        else { Button("Task settings") { context.model.navigate(.tickets) } }
                    } else if context.queuedWriterTest {
                        Text("Agent check queued. Continue in Project setup.")
                        Spacer()
                        context.reviewProject
                    } else if context.attempt.id.isEmpty {
                        let active = context.state.startRequest(for: context.task.id)
                        if !active.isNull {
                            Text(verbatim: "Start requested · " + active["reason"].text)
                        } else if context.task["lifecycle"] == "ready" {
                            Text(context.project["queue_paused"].flag && !context.task["task_access"].startsInManual
                                 ? "Queued. This project uses manual starts."
                                 : "Queued. Eligible tasks can start automatically.")
                        } else {
                            Text("Open Task settings to see what’s needed to queue this draft.")
                        }
                        Spacer()
                        Button("Task settings") { context.model.navigate(.tickets) }
                    } else {
                        Text(verbatim: nextStep)
                        Spacer()
                        Button("Review in Decisions") {
                            if let item = context.attention.first(where: { $0["target"]["kind"] == "attempt" }) {
                                context.openAttention(item)
                            } else {
                                context.model.openOverview(.decisions, revision: context.state["revision"].text,
                                                           project: context.project.id, task: context.task.id)
                            }
                        }.desktopAction(.navigation)
                    }
                }
            }
        }
        .font(.callout)
        .foregroundColor(studio.colors.text)
        .buttonStyle(StudioAction(style: .secondary))
    }

    private var nextStep: String {
        if context.main { return retiredCheckoutNotice }
        if context.task["task_access"]["state"] == "blocked" { return "Revoke access in Overview and review the task." }
        if let step = context.task.automaticTaskStep { return step + ". " + context.task["task_access"].accessTitle + " covers this step." }
        switch context.phase {
        case "planning" where !context.single: return context.task.targetPlanLabel(context.state.targetNotice(for: context.task), waiting: true)
        case "awaiting_plan_approval": return context.task.targetPlanLabel(context.state.targetNotice(for: context.task)) + ". File changes need separate permission."
        case "awaiting_implementation_authorization": return "Decide whether agents can edit the assigned files."
        case "checks", "awaiting_checks":
            let complete = context.single ? context.singleChecksComplete && !context.run["selected_check_ids"].items.isEmpty
                : context.requiredChecksComplete
            if complete { return "Checks passed. No action needed." }
            if context.task["task_access"].coversChecks {
                if context.task["attention"] == "needs_input" || context.decision["reason_code"] == "workflow.check_failure" {
                    return "Checks need your attention. Review the run evidence before continuing."
                }
                return "Argus Prime can run the approved checks automatically."
            }
            return "Review the selected checks and any requests to run them."
        default:
            if context.single && !context.run["guidance_changes"].items.isEmpty {
                return "Review the instruction file changes before acceptance."
            }
            if context.reviewingResult && context.single {
                return context.boundResult ? "Check acceptance requirements in Decisions." :
                    "The saved result is incomplete. Refresh to check the files."
            }
            return "Review reports, controls and approvals."
        }
    }
}

private extension DecisionContext {
    var planDecision: Bool {
        live && !main && !single && task.automaticTaskStep == nil && task["task_access"]["state"] != "blocked" &&
            ["awaiting_plan_approval", "awaiting_implementation_authorization"].contains(phase) &&
            !actions.contains { $0["kind"] == "migrate_attempt" }
    }

    var planMatches: Bool {
        attempt["plan"].filled && attempt["plan_hash"].digest && desktopDigest(attempt["plan"].text) == attempt["plan_hash"].text
    }

    func exactPlanAction(_ action: J, _ operation: String) -> Bool {
        let binding = action["binding"]
        return action["operation"].text == operation && offered(action) && binding["task_id"] == task["id"] &&
            binding["attempt_id"] == attempt["id"] && binding["expected_task_version"] == version &&
            binding["plan_hash"].filled && binding.permits("config_revision_id", attempt["config_revision_id"])
    }

    var singleChecksComplete: Bool {
        let selected = run["selected_check_ids"].items
        let checks = run["checks"].items
        return boundResult && run["selected_check_ids"].list && run["checks"].list &&
            Set(selected.map(\.text)).count == selected.count && selected.count == checks.count && selected.allSatisfy { id in
                id.filled && checks.contains { $0["check_id"] == id && singlePass($0) }
            }
    }

    var requiredChecksComplete: Bool {
        let required = matching("trip_task_verification").filter { $0["required"].flag }
        let candidate = attempt["candidate_hash"]
        let runs = matching("checks")
        guard candidate.digest, !required.isEmpty, !runs.contains(where: {
            $0["candidate_hash"] == candidate && $0.checkInProgress
        }) else { return false }
        return required.allSatisfy(currentPass)
    }

    var guidanceValid: Bool {
        guard case .array(let changes) = run["guidance_changes"] else { return false }
        if changes.isEmpty { return run["guidance_change_hash"].isNull }
        return run["guidance_change_hash"].digest && changes.allSatisfy {
            $0["path"].filled && $0["base_revision"].filled && $0["approved_sha256"].digest &&
                $0.fields["candidate_sha256"] != nil && ($0["candidate_sha256"].isNull || $0["candidate_sha256"].digest)
        }
    }

    var reviewBlock: String? {
        if model.readOnly { return "Reconnect to the service to review this result." }
        if model.pending != nil { return "Check request status before sending another decision." }
        if !model.storageAvailable { return "Refresh to check request storage before deciding." }
        if !current || !targetMatches || !showsResultDecision { return "This request changed. Refresh the task." }
        if !single && (!reviewingResult || !exactSnapshot || attempt["accepted_snapshot_id"] != snapshot["id"]) {
            return "The saved files don’t match the submitted result. Refresh before accepting."
        }
        if single && !boundResult { return "Refresh to verify the agent’s result and saved files." }
        return nil
    }

    var acceptanceBlock: String? {
        if !single && !attempt["progression"].currentWaivers.isEmpty {
            return "This run includes a waiver. Open Decisions to review and accept with exceptions."
        }
        if let reviewBlock { return reviewBlock }
        if single {
            if !guidanceValid { return "Refresh to verify the instruction file changes." }
            if !singleChecksComplete { return "Review the selected checks. Each must pass on this result." }
            if !offersRun("accept_result") { return "Acceptance isn’t available yet. Refresh to check the run." }
            return nil
        }
        if !["running", "held"].contains(attempt["status"].text) {
            return "This run is on hold. Check the run controls in Decisions."
        }
        if !requiredChecksComplete { return "Check the results in Decisions. All required checks must finish and pass." }
        if matching("trip_lanes").contains(where: { $0["required"].yes && $0["state"] != "yielded" }) {
            return "Waiting for all required file assignments to finish."
        }
        if attempt["manager_conformance_revision"].number == nil { return "Waiting for the Manager to submit the result." }
        guard let final = currentReview("final") else {
            return page == .inbox ? "Open Decisions to check the final review for this result." :
                "Final verification couldn’t be matched to this result. Refresh and review the history."
        }
        if final["delivery_state"] != "finished" || final["verdict"] != "approved" {
            return "Waiting for final approval on this result."
        }
        return nil
    }

    var changesBlock: String? {
        if let reviewBlock { return reviewBlock }
        return reworkBlock
    }

    var reworkBlock: String? {
        if main { return retiredCheckoutNotice }
        if providerHeld { return "Review the stopped agent in Sessions before requesting changes." }
        if inactiveWriter { return "The original agent is unavailable. You can copy your feedback into a new task and choose another agent." }
        if single && !offersRun("request_rework") { return "This result doesn’t allow a new run. Copy your feedback for a follow-up task." }
        return nil
    }

    var inactiveWriter: Bool {
        !main && single && !offersRun("request_rework") && run["rework_unavailable_reason"] == "admission_inactive"
    }
}

@MainActor
struct QueueFeedback: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let context: DecisionContext
    let row: QueueEntry
    @ObservedObject var comparison: SavedComparison

    private var target: ChangeTarget { comparison.target }
    private var review: ReviewDraft { model.review(for: target) }

    private var editIssue: String? {
        if comparison.commentSheetOpen { return "Finish your comment in Changes first." }
        if model.pending != nil { return "Check request status before editing feedback." }
        if !model.storageAvailable { return "Refresh to check request storage before editing feedback." }
        if let issue = model.reviewIssue(target) { return issue }
        if context.providerHeld || !context.inactiveWriter { return context.reworkBlock }
        return nil
    }

    private var locked: Bool { model.busy || model.confirmation != nil || !model.terminalOwner.isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if let issue = editIssue {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
                if !review.text.isEmpty { CopyReviewText(title: "Copy feedback", text: review.text) }
            } else {
                entry("Feedback for the agent", Binding(get: { review.feedback }, set: { value in
                    guard !locked, editIssue == nil, context.queueReviewTarget(row)?.key == target.key else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.updateReview(target) { $0.feedback = value }
                })).disabled(locked)
                if !review.notes.isEmpty {
                    Text(review.notes.count == 1 ? "1 line comment in this draft" : "\(review.notes.count) line comments in this draft")
                        .font(studio.secondary)
                }
                ReviewBudget(bytes: review.text.utf8.count)
                if context.inactiveWriter {
                    Text("The original agent is unavailable. Prepare a follow-up draft in Decisions.")
                } else {
                    Text("Feedback stays on this Mac until you send it in Decisions. Sending starts another run and can use credits.")
                }
            }
            ReviewSaveStatus(model: model, target: target)
            UnsentReviewDrafts(model: model, excluding: target.reviewScope, taskID: context.task.id)
            if context.main {
                Text("The edits are already in your original folder. Accepting won’t commit them.")
            } else {
                Text("Accepting records a local decision. Review the push and pull request separately. Updates and merges need your approval.")
            }
            if context.single && !context.run["guidance_changes"].items.isEmpty {
                Label("Acceptance includes instruction file changes. Inspect them in Decisions.", systemImage: "exclamationmark.triangle")
                    .foregroundColor(studio.colors.warning)
            }
            if !context.single && !context.attempt["progression"].currentWaivers.isEmpty {
                Label("This run includes a waiver. Review the exceptions in Decisions.", systemImage: "exclamationmark.triangle")
                    .foregroundColor(studio.colors.warning)
            }
            if !review.text.isEmpty, editIssue == nil {
                Button(context.inactiveWriter ? "Prepare follow-up in Decisions" : "Review feedback in Decisions") {
                    openDecision(feedback: true)
                }.desktopAction(.secondary).disabled(locked)
            }
            Button(context.phase == "awaiting_checks" ? "Review checks in Decisions" : "Review acceptance in Decisions") {
                openDecision(feedback: false)
            }.desktopAction(.secondary).disabled(locked || comparison.commentSheetOpen)
        }.font(studio.secondary)
    }

    private func openDecision(feedback: Bool) {
        guard !locked, context.queueReviewTarget(row)?.key == target.key,
              !feedback || (editIssue == nil && !review.text.isEmpty) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let revision = context.state["revision"].text
        if case .request = row.focus {
            model.openQueueDecision(row.item, revision: revision)
        } else {
            model.openOverview(.decisions, revision: revision, project: row.projectID, task: row.taskID)
        }
        let destination = DecisionContext(model)
        guard destination.current, destination.targetMatches, destination.showsResultDecision,
              ChangeTarget(destination)?.key == target.key else { return }
        comparison.editingFeedback = feedback
    }
}

@MainActor
private struct ResultDecision: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext

    var body: some View {
        if let target = ChangeTarget(context) {
            ResultActions(context: context, target: target)
                .id(target.key + [context.run["guidance_change_hash"].text])
        } else {
            HStack {
                Text("We couldn’t verify the saved result. Refresh before accepting.").foregroundColor(studio.colors.warning)
                Spacer()
                Button("Refresh") { context.model.refresh() }.disabled(context.model.refreshing)
            }
        }
    }
}

@MainActor
private struct ResultActions: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @ObservedObject private var model: DesktopModel
    @StateObject private var comparison: SavedComparison
    @State private var carry = false
    @State private var showNotes = false
    @State private var decisionID: UUID?

    init(context: DecisionContext, target: ChangeTarget) {
        self.context = context
        self.model = context.model
        _comparison = StateObject(wrappedValue: SavedComparison.review(target))
    }

    private var target: ChangeTarget { comparison.target }
    private var review: ReviewDraft { model.review(for: target) }
    private var draft: String { review.text }
    private var byteCount: Int { draft.utf8.count }
    private var canEdit: Bool {
        !comparison.commentSheetOpen && target.isCurrent(model) && context.reviewBlock == nil && model.reviewIssue(target) == nil &&
            model.confirmation == nil && !model.busy && (context.changesBlock == nil || context.inactiveWriter)
    }
    private var canSend: Bool { canEdit && context.changesBlock == nil && !draft.isEmpty && byteCount <= ReviewNote.limit }
    private var canAccept: Bool {
        !comparison.commentSheetOpen && draft.isEmpty && model.formsAvailable && context.acceptanceBlock == nil &&
            target.isCurrent(model) && comparison.verified
    }
    private var acceptanceEffect: String {
        context.main ? "Edits stay in your original folder. Accepting won’t commit them or start another run." :
            "Accepting records your decision and leaves your checkout unchanged. A push or pull request needs separate permission."
    }
    private var acceptanceSummary: String {
        let checks = context.single ? context.run["selected_check_ids"].items.count :
            context.matching("trip_task_verification").count
        let status = checks == 0 ? "No checks selected." : (checks == 1 ? "1 check selected." : "\(checks) checks selected.")
        let omitted = comparison.unavailable.isEmpty ? "" :
            "Acceptance includes files without text previews. Inspect the omitted contents separately before deciding."
        return [acceptanceEffect, comparison.summary, comparison.previewSummary, omitted, status]
            .filter { !$0.isEmpty }.joined(separator: "\n")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            ScrollView {
                reviewDetails.fixedSize(horizontal: false, vertical: true)
            }.frame(minHeight: 62, maxHeight: comparison.editingFeedback ? 112 : 158)
            Divider()
            if comparison.editingFeedback && !context.main {
                editor
            } else {
                HStack {
                    if let form = model.reviewForm(target) {
                        Button("Discard feedback…", role: .destructive) { _ = model.discardForm(form) }
                            .desktopAction(.destructive)
                            .disabled(comparison.commentSheetOpen || model.pending != nil || model.busy || model.readOnly || model.confirmation != nil)
                    }
                    Spacer()
                    if !context.main {
                        Button(context.inactiveWriter ? "Prepare follow-up…" : draft.isEmpty ? "Request changes…" : "Review feedback…") {
                            comparison.editingFeedback = true
                        }.desktopAction(.secondary).disabled(!canEdit)
                    }
                    Button("Accept result…") { submit(rework: false) }
                        .desktopAction(.primary).disabled(!canAccept)
                }
            }
        }
        .font(.callout)
        .onAppear { comparison.load(model) }
        .onChange(of: comparison.verified) { verified in
            // The separate window can discover a verification failure while the sheet is open.
            guard !verified, draft.isEmpty, let decisionID, model.confirmation?.id == decisionID else { return }
            model.cancelConfirmation()
            model.showError("Acceptance stopped. Retry the comparison before deciding.")
        }
        .onChange(of: comparison.commentSheetOpen) { open in
            guard open, let decisionID, model.confirmation?.id == decisionID else { return }
            model.cancelConfirmation()
            model.showError("Finish the open comment in Changes before deciding.")
        }
    }

    private var reviewDetails: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                ViewChanges(context: context, comparison: comparison)
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: comparison.summary).font(.headline).foregroundColor(studio.colors.text)
                    if comparison.verified && comparison.unavailable.isEmpty {
                        Text(verbatim: comparison.previewSummary).font(.caption)
                    } else if let path = comparison.firstEdit {
                        Text(verbatim: path).font(.caption.monospaced())
                            .textSelection(.enabled).help(path)
                    }
                }.font(.callout).foregroundColor(studio.muted)
                Spacer(minLength: 0)
                if !draft.isEmpty {
                    Button(review.title) { showNotes.toggle() }.desktopAction(.navigation).disabled(comparison.commentSheetOpen)
                        .sheet(isPresented: $showNotes) {
                            ReviewNotes(model: model, comparison: comparison).padding().frame(width: 420).studioRoot()
                        }
                }
            }
            PreviewStatus(comparison: comparison)
            if context.page == .inbox {
                UnsentReviewDrafts(model: model, excluding: target.reviewScope, taskID: context.task.id)
            }
            ReviewSaveStatus(model: model, target: target)
            if comparison.commentSheetOpen {
                Text("Finish the open comment in Changes before deciding.").foregroundColor(studio.colors.warning)
            }
            if let issue = model.reviewIssue(target) {
                Text(verbatim: issue).foregroundColor(studio.colors.warning)
            }
            if comparison.loading {
                ProgressView("Checking saved files before acceptance…").controlSize(.small)
            } else if !comparison.error.isEmpty || !comparison.unverified.isEmpty {
                HStack {
                    Text("Verify the saved files before accepting. Check that the original project is in place.").foregroundColor(studio.colors.bad)
                    Button("Check again") { comparison.load(model, retry: true) }.desktopAction(.secondary)
                }
                StudioDisclosure("Expected project folder") {
                    Text(verbatim: context.project["repository_path"].text).textSelection(.enabled)
                    context.projectPanel("Repository", title: "Review project folder")
                }
            }
            if !comparison.editingFeedback || context.main {
                if let reason = context.acceptanceBlock { Text(verbatim: reason).foregroundColor(studio.colors.warning) }
                if let reason = context.changesBlock, reason != context.acceptanceBlock {
                    Text(verbatim: reason).foregroundColor(studio.muted)
                    if context.inactiveWriter {
                        Button("Review project setup") { model.openProjectSetup() }.desktopAction(.navigation)
                    }
                }
                if context.single && !context.run["guidance_changes"].items.isEmpty {
                    Text("Accepting also approves the instruction file changes listed above.").foregroundColor(studio.colors.warning)
                }
                Label { Text(verbatim: acceptanceEffect) } icon: {
                    Image(systemName: context.main ? "folder" : "doc.on.doc").foregroundColor(studio.colors.accent)
                }
                if !draft.isEmpty {
                    Text(context.main ? "Copy any feedback you want to keep, then discard the draft before accepting." :
                        "Finish or discard your saved feedback before accepting.").foregroundColor(studio.colors.warning)
                }
            }
        }
    }

    @ViewBuilder private var editor: some View {
        entry("Feedback for the agent", Binding(get: { review.feedback }, set: { value in
            model.updateReview(target) { $0.feedback = value }
        })).disabled(!canEdit)
        if !context.single {
            Toggle("Keep plan approval if scope and role settings are unchanged", isOn: $carry)
                .disabled(!context.attempt["plan_hash"].filled)
            if !context.attempt["plan_hash"].filled { Text("No approved plan is available to keep.") }
        }
        if let reason = context.changesBlock { Text(verbatim: reason).foregroundColor(studio.colors.warning) }
        if context.inactiveWriter {
            Text("The new draft includes the task and result IDs. Files and permissions stay with this task. Your feedback stays here too.")
        }
        if draft.isEmpty { Text("Describe what to change or add a line comment.") }
        ReviewBudget(bytes: byteCount)
        HStack {
            if !draft.isEmpty { CopyReviewText(title: "Copy feedback", text: draft) }
            if !context.inactiveWriter {
                DesktopHelp("Send feedback", "Sending starts another run and can use provider credits. Your feedback and line comments, including file names and line numbers, use \(byteCount) of \(ReviewNote.limit) bytes.")
            }
            Spacer()
            Button("Hide feedback") { comparison.editingFeedback = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                .help("Keep editing later on this Mac.")
            if context.inactiveWriter {
                Button("Draft follow-up") {
                    guard canEdit, !draft.isEmpty, model.flushForms() else { return }
                    model.newFollowUpDraft(projectID: context.project.id, taskID: context.task.id,
                                           request: review.followUpRequest(context.task),
                                           criteria: context.task["acceptance_criteria"].items.map(\.text))
                }.desktopAction(.primary).disabled(!canEdit || draft.isEmpty || byteCount > ReviewNote.limit)
            } else {
                Button("Send feedback…") { submit(rework: true) }.desktopAction(.primary).disabled(!canSend)
            }
        }
    }

    private func submit(rework: Bool) {
        guard model.confirmation == nil, !model.busy,
              comparison.target.isCurrent(model), (rework ? canSend : canAccept) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let title = rework ? "Send feedback" : "Accept result"
        let result = context.run["result"]
        let attempt = context.attempt
        let request: J
        var effect = rework ? "Start another run for this task. This can use provider credits." : acceptanceSummary
        let inputs = context.state.workspacePlan(for: context.task).editSummary
        if !inputs.isEmpty { effect += "\nReview covers agent changes from this input only.\n" + inputs }
        if context.single {
            var command: J = ["kind": rework ? "request_rework" : "accept_result", "task_id": context.task["id"],
                "attempt_id": context.run["attempt_id"], "expected_version": context.version,
                "result_binding_id": result["id"], "candidate_hash": result["candidate_hash"]]
            if rework {
                command["feedback"] = .string(draft)
                effect += " The agent starts a new conversation. You’ll review check permissions again.\n\n" + draft
            } else {
                command["guidance_change_hash"] = context.run["guidance_change_hash"]
                let changes = context.run["guidance_changes"].items
                if !changes.isEmpty {
                    effect += "\nThis also accepts changes to instruction files.\n" + changes.map { $0["path"].text }.joined(separator: "\n")
                }
            }
            request = command
        } else {
            request = ["kind": "human_review", "task_id": context.task["id"], "attempt_id": attempt["id"],
                "expected_version": context.version, "decision": rework ? "request_changes" : "accept",
                "feedback": .string(rework ? draft : ""), "carry_plan_approval": .bool(rework && carry)]
            if !attempt["progression"].isNull {
                effect += rework ? "\nOnly unused allowances carry over. " + attempt["progression"].reviewCapacity :
                    "\nDependent tasks still need verified integration. Acceptance does not merge files."
            }
            if rework {
                effect += carry ? " Keep plan approval if still valid." : " Require new planning."
                effect += "\n\n" + draft
            }
        }
        context.submit(title, request, effect, route: context.single ? .workflow : .command,
                       feedbackFor: rework ? target : nil) {
            comparison.editingFeedback = false
        }
        decisionID = model.confirmation?.id
    }
}

struct PlanChangeBudget {
    let spent: Int64
    let allowance: Int64
    let needsExtraReview: Bool

    init?(_ task: J, attempt: J) {
        let rows = task["review_budgets"].items.filter { $0["kind"] == "plan" && $0["attempt_id"] == attempt["id"] }
        guard !attempt.id.isEmpty, rows.count == 1, let row = rows.first,
              let initial = row["initial_allowance"].number, initial >= 0,
              let extra = row["extension_allowance"].number, extra >= 0, extra <= Int64.max - initial,
              let used = row["spent"].number, used >= 0, used < Int64.max, used <= initial + extra,
              row["remaining"].number == initial + extra - used else { return nil }
        spent = used
        allowance = initial + extra
        needsExtraReview = used == allowance
    }

    var effect: String {
        let permission = needsExtraReview
            ? "Allow one extra paid plan review. This raises the limit from \(allowance) to \(allowance + 1)."
            : "Use the existing review allowance. The limit stays at \(allowance)."
        return "\(spent) plan reviews used. " + permission
    }
}

@MainActor
private struct PlanConsent: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    private var attempt: J { context.attempt }
    private var task: J { context.task }
    @State private var editingPlan: J = .null
    @State private var feedbackHidden = false
    @State private var confirmingDiscard = false
    @State private var feedback = ""

    var body: some View {
        HStack {
            if context.phase == "awaiting_plan_approval" { approvePlan }
            else if context.phase == "awaiting_implementation_authorization" { authorizeChanges }
        }
        .font(.callout)
        .disabled(context.model.pending != nil || !context.current || !context.targetMatches)
        .protectEdits(context.model, name: "plan feedback", when: !feedback.isEmpty)
        .alert("Discard your plan feedback?", isPresented: $confirmingDiscard) {
            Button("Keep feedback", role: .cancel) {}
            Button("Discard feedback", role: .destructive) {
                editingPlan = .null
                feedbackHidden = false
                feedback = ""
            }
        }
    }

    @ViewBuilder
    private var approvePlan: some View {
        let next = context.decision["next_action"]
        let approval = context.currentReview("plan")
        let label = task.targetPlanLabel(context.state.targetNotice(for: task))
        let hasChecks = context.matching("trip_task_verification").contains { $0["required"].flag }
        let reviewed = context.planMatches && ["in_progress", "validation"].contains(task["lifecycle"].text) &&
            ["running", "held", "needs_input"].contains(attempt["status"].text) &&
            approval?["delivery_state"] == "finished" && approval?["verdict"] == "approved" &&
            context.matches(context.decision["observed_revision"])
        let ready = hasChecks && reviewed && (next.isNull || context.exactPlanAction(next, "approve_plan"))
        let budget = PlanChangeBudget(task, attempt: attempt)
        let issue = revisionIssue(reviewed: reviewed, budget: budget)
        if !editingPlan.isNull && !feedbackHidden {
            changeEditor(budget: budget, issue: issue)
        } else {
            VStack(alignment: .leading, spacing: 6) {
                VStack(alignment: .leading, spacing: 5) {
                    if !hasChecks && !context.state["trip_checks"].items.contains(where: {
                        $0["project_id"] == context.project["id"] &&
                            $0["config_revision_id"] == attempt["config_revision_id"] && $0["enabled"].yes
                    }) {
                        Text("This run has no available tests. Finish or cancel it before adding a test in project settings.")
                            .foregroundColor(studio.colors.warning)
                        context.projectPanel("Tests", title: "Review project tests")
                    } else if !hasChecks {
                        Text("Ask the Manager to add a required check. Without one, work will stop at Checks.").foregroundColor(studio.colors.warning)
                    } else if !ready {
                        Text("Waiting for a matching plan and independent approval for this version.").foregroundColor(studio.muted)
                    } else {
                        Text("Approve the plan only. Allow file changes separately. Asking for a revised plan can use credits.")
                    }
                    if let issue { Text(verbatim: issue).foregroundColor(studio.muted) }
                    if feedbackHidden { Text("Send or discard your plan feedback before approving.").foregroundColor(studio.colors.warning) }
                }
                HStack {
                    Spacer()
                    if feedbackHidden {
                        Button("Discard feedback…", role: .destructive) { confirmingDiscard = true }
                            .desktopAction(.destructive)
                    }
                    Button(feedbackHidden ? "Resume plan feedback" : "Request plan changes…") {
                        if feedbackHidden {
                            feedbackHidden = false
                        } else {
                            editingPlan = attempt["plan_hash"]
                            if !hasChecks {
                                feedback = "Select a project check that verifies this task. Explain what it covers in the revised plan."
                            }
                        }
                    }.desktopAction(.secondary).disabled(!feedbackHidden && issue != nil)
                    Button(label) {
                        context.submit(label, ["kind": "approve_plan", "task_id": task["id"], "attempt_id": attempt["id"],
                            "expected_version": context.version, "plan_hash": attempt["plan_hash"]],
                            "Approve this reviewed plan. Agents still need permission to edit files.")
                    }.desktopAction(.primary).disabled(!ready || !feedback.isEmpty)
                }
            }
        }
    }

    private func revisionIssue(reviewed: Bool, budget: PlanChangeBudget?) -> String? {
        if !editingPlan.isNull && editingPlan != attempt["plan_hash"] {
            return "The plan changed. Copy your feedback and review the new plan."
        }
        guard reviewed, attempt["structured_plan_id"].filled, attempt["plan_approved_at"].isNull,
              attempt["status"] == "running", task["attention"] == "none",
              !context.providerHeld, context.recoveries.isEmpty,
              context.exactPlanAction(context.decision["next_action"], "approve_plan") else {
            return "Check the current task status before requesting changes."
        }
        guard budget != nil else { return "Refresh to check how many plan reviews remain." }
        if attempt["progression"]["delivery_remaining"] == 0 {
            return "The task review limit is reached. Review the limit in Decisions."
        }
        return context.allows("request_plan_changes") ? nil : "The service can’t request changes now. Refresh and review the task."
    }

    private func changeEditor(budget: PlanChangeBudget?, issue: String?) -> some View {
        let message = feedback.trimmed
        return VStack(alignment: .leading, spacing: 6) {
            entry("What should the Manager change in the plan?", $feedback, limit: 4096)
            if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
            else if message.isEmpty { Text("Describe the changes before sending.").foregroundColor(studio.muted) }
            else if let budget { Text(verbatim: budget.effect).foregroundColor(studio.muted) }
            HStack {
                if !message.isEmpty { CopyReviewText(title: "Copy feedback", text: feedback) }
                Spacer()
                Button(feedback.isEmpty ? "Cancel" : "Hide feedback") {
                    if feedback.isEmpty { editingPlan = .null }
                    else { feedbackHidden = true }
                }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                Button("Send plan feedback…") {
                    guard let budget, issue == nil, editingPlan == attempt["plan_hash"] else { return }
                    let effect = budget.effect + "\nThe Manager and Plan Reviewer can use provider quota. " +
                        "You’ll review the revised plan before work starts. This grants no permission to edit files.\n\n" + message
                    context.submit("Request plan changes", [
                        "kind": "request_plan_changes", "project_id": context.project["id"], "task_id": task["id"],
                        "attempt_id": attempt["id"], "expected_version": context.version, "plan_hash": editingPlan,
                        "feedback": .string(message), "authorize_extra_review": .bool(budget.needsExtraReview)
                    ], effect) {
                        editingPlan = .null
                        feedback = ""
                    }
                }.desktopAction(.primary).disabled(issue != nil || message.isEmpty || feedback.utf8.count > 4096)
            }
        }
    }

    private var authorizeChanges: some View {
        let action = context.actions.first { $0["kind"] == "authorize_implementation" } ?? .null
        let ready = context.planMatches && action["binding"]["config_revision_id"].filled &&
            context.exactPlanAction(action, "authorize_implementation")
        let effect = "Agents can edit the files assigned in this plan. Work may use AI credits."
        return HStack {
            VStack(alignment: .leading, spacing: 5) {
                Text(verbatim: effect)
                if !ready { Text("The request doesn’t match the current plan. Refresh before allowing edits.").foregroundColor(studio.colors.warning) }
            }
            Spacer()
            Button("Allow file changes") {
                let files = context.matching("trip_lanes").map {
                    $0["lane_key"].text + "\n" + evidenceLines($0["owned_paths"])
                }.joined(separator: "\n")
                context.submit("Allow file changes", ["kind": "trip", "action": "authorize_implementation",
                    "task_id": task["id"], "attempt_id": attempt["id"], "expected_task_version": context.version,
                    "plan_hash": action["binding"]["plan_hash"]], effect + "\n" + files)
            }.desktopAction(.primary).disabled(!ready)
        }
    }
}

private struct TripReasonDraft: Equatable {
    let decision: [String]
    let text: String
}

@MainActor
private struct TripDecisions: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @State private var feedback: TripReasonDraft?
    @State private var justification: TripReasonDraft?

    private var task: J { context.task }
    private var attempt: J { context.attempt }
    private var selected: [J] { context.matching("trip_task_verification") }
    private var lanes: [J] { context.matching("trip_lanes") }
    private var migration: J { context.actions.first { $0["kind"] == "migrate_attempt" } ?? .null }
    private var required: [J] { selected.filter { $0["required"].flag } }
    private var decisionKey: [String] {
        context.key + [context.phase, attempt["plan_hash"].text, attempt["candidate_hash"].text]
    }
    private var needsChecks: Bool {
        context.live && !context.main && migration.isNull && context.phase == "checks" && required.isEmpty &&
            attempt["candidate_hash"].digest && attempt["status"] == "needs_input" && task["attention"] == "needs_input"
    }
    private var explorer: J? {
        guard context.live, !context.main, migration.isNull else { return nil }
        return context.actions.first { $0["kind"] == "authorize_additional_explorer" }
    }
    private func explorerKey(_ action: J) -> [String] {
        decisionKey + [action.id, action["operation"].text, action["binding"]["stage"].text, action["reason"].text]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if context.showsResultDecision {
                result
                StudioDisclosure("Plan and review details") {
                    if attempt["plan"].filled { plan }
                    reviews
                    transitions
                }
            } else if ["awaiting_plan_approval", "awaiting_implementation_authorization"].contains(context.phase) {
                plan
            } else if attempt["plan"].filled {
                StudioDisclosure("Plan and file assignments") { plan }
            }
            if !context.main && !migration.isNull && (attempt["progression"].isNull || attempt["plan_hash"].isNull && attempt["legacy_migration_required"].no) { migrate }
            if let draft = feedback, !needsChecks || draft.decision != decisionKey {
                earlierDraft("Missing check feedback", draft) {
                    if feedback == draft { feedback = nil }
                }
            } else if needsChecks && attempt["progression"].isNull {
                missingChecks
            }
            if let draft = justification, explorer.map(explorerKey) != draft.decision {
                earlierDraft("Explorer reason", draft) {
                    if justification == draft { justification = nil }
                }
            } else if let explorer {
                explorerApproval(explorer)
            }
            if context.live && migration.isNull && !context.showsResultDecision { transitions }
            if context.planDecision {
                StudioDisclosure("Plan reviews") { reviews }
            } else if !context.showsResultDecision { reviews }
        }
        .id(decisionKey)
        .protectEdits(context.model, name: "missing check feedback", when: feedback != nil)
        .protectEdits(context.model, name: "Explorer reason", when: justification != nil)
    }

    private func earlierDraft(_ title: String, _ draft: TripReasonDraft, discard: @escaping () -> Void) -> some View {
        DecisionPanel(title, "doc.text") {
            Text("This request changed. Copy your earlier draft before discarding it.")
            prose(draft.text)
            HStack {
                CopyReviewText(title: "Copy draft", text: draft.text)
                Button("Discard draft", role: .destructive, action: discard).desktopAction(.destructive)
            }
        }
    }

    private func reason(_ draft: Binding<TripReasonDraft?>, for key: [String]) -> Binding<String> {
        Binding(get: {
            guard let value = draft.wrappedValue, value.decision == key else { return "" }
            return value.text
        }, set: { text in
            if let value = draft.wrappedValue, value.decision != key { return }
            draft.wrappedValue = text.isEmpty ? nil : TripReasonDraft(decision: key, text: text)
        })
    }

    private var transitions: some View {
        rows(context.controls.filter { $0["kind"] == "transition_proposal" }) { proposal in
            transition(proposal)
        }
    }

    private var plan: some View {
        DecisionPanel("TRIP plan", "list.number") {
            if attempt["plan"].filled {
                if context.planDecision {
                    if attempt["progression"].planReviewWaived {
                        StudioBadge("Plan review waived by you", .pending)
                    } else if context.planMatches, let review = context.currentReview("plan"),
                       review["delivery_state"] == "finished", review["verdict"] == "approved" {
                        StudioBadge("Independent review passed", .success)
                    }
                    prose(attempt["plan"].text)
                } else {
                    StudioDisclosure("Complete plan") { prose(attempt["plan"].text) }
                }
                context.planLinks
                StudioDisclosure("Plan details") {
                    facts("Plan SHA-256 · \(attempt["plan_hash"].text)\nContent revision · \(attempt["content_revision"].text)")
                }
                if !context.planMatches { Text("The plan text couldn’t be verified. Refresh before deciding.").foregroundColor(studio.colors.warning) }
            } else {
                Text("The complete plan is missing. Refresh before deciding.").foregroundColor(studio.colors.warning)
            }
            if !lanes.isEmpty {
                Text("Who can change which files").font(.headline)
                rows(lanes) { lane in
                    Divider()
                    prose("\(lane["lane_key"].text) · \(lane["state"].words) · \(lane["required"].yes ? "required" : "optional")")
                    facts("May edit\n" + evidenceLines(lane["owned_paths"]))
                    if !lane["shared_paths"].items.isEmpty { facts("Shared\n" + evidenceLines(lane["shared_paths"])) }
                    if !lane["protected_paths"].items.isEmpty { facts("Protected\n" + evidenceLines(lane["protected_paths"])) }
                    evidence("Dependencies", lane["dependencies"])
                    evidence("Starting file hashes", lane["source_hashes"])
                    if lane["frozen_seams_hash"].filled { evidence("Interface hash", lane["frozen_seams_hash"]) }
                    evidence("Recorded work", lane["receipt"])
                    evidence("Integration request", lane["integration_request"])
                }
            }
            if context.planDecision {
                prose(context.workspace).font(.headline)
                if required.isEmpty && context.phase != "awaiting_plan_approval" {
                    Text("Work will stop at Checks until a plan includes a required check.").foregroundColor(studio.colors.warning)
                }
            }
        }
    }

    private var migrate: some View {
        let binding = migration["binding"]
        let title = attempt["plan_hash"].isNull ? "Finish workflow migration" : "Move to current workflow"
        let ready = context.live && context.exactPlanAction(migration, "migrate_attempt") &&
            binding["config_revision_id"].filled && (!attempt["plan"].filled || context.planMatches)
        return DecisionPanel("Update this workflow", "arrow.triangle.2.circlepath") {
            prose(migration["reason"].text)
            facts("Reviewed plan \(binding["plan_hash"].text)\nConfiguration \(binding["config_revision_id"].text)")
            Button(title) {
                context.submit(title, ["kind": "trip", "action": "migrate_attempt", "task_id": task["id"],
                    "attempt_id": attempt["id"], "expected_task_version": context.version, "reviewed_plan_hash": binding["plan_hash"],
                    "config_revision_id": binding["config_revision_id"]],
                    "Move this attempt to configuration \(binding["config_revision_id"].text).\nReviewed plan \(binding["plan_hash"].text)")
            }.disabled(!ready)
            if !ready { Text("Refresh to check the plan and the current migration request.") }
        }
    }

    private func explorerApproval(_ action: J) -> some View {
        let binding = action["binding"]
        let draft = justification
        let text = draft?.text ?? ""
        let ready = context.offered(action) && action["operation"] == "authorize_additional_explorer" &&
            binding["task_id"] == task["id"] && binding["attempt_id"] == attempt["id"] &&
            binding["expected_task_version"] == context.version && binding["stage"] == "rescue"
        return DecisionPanel("One more Explorer request", "magnifyingglass") {
            prose(action["reason"].text)
            Text("This request can use AI credits.")
            entry("Why is another investigation needed?", reason($justification, for: explorerKey(action)), limit: 4000)
            if !ready { Text("Refresh to check the current request.") }
            else if text.trimmed.isEmpty { Text("Give a reason before allowing another request.") }
            Button("Allow one more Explorer request") {
                guard let draft, draft == justification, draft.decision == explorerKey(action) else { return }
                context.submit("Allow one more Explorer request", ["kind": "trip", "action": "authorize_additional_explorer",
                    "task_id": task["id"], "attempt_id": attempt["id"], "expected_task_version": context.version,
                    "stage": "rescue", "justification": .string(text.trimmed)],
                    "Allow one extra Explorer request. This can use AI credits.\n\n" + text.trimmed) {
                    if justification == draft { justification = nil }
                }
            }.disabled(!ready || text.trimmed.isEmpty || text.utf8.count > 4000)
        }
    }

    private var missingChecks: some View {
        let draft = feedback
        let text = draft?.text ?? ""
        return DecisionPanel("Return to planning", "arrow.uturn.backward") {
            Text("The saved result has no required check. A new run needs a plan, review and approval.")
            entry("Which verification is missing?", reason($feedback, for: decisionKey), limit: 4096)
            if text.trimmed.isEmpty { Text("Describe the missing check to request a new plan.") }
            if context.providerHeld { Text("Review the stopped agent in Sessions before requesting a new plan.") }
            Button("Request a new plan…") {
                guard let draft, draft == feedback, draft.decision == decisionKey else { return }
                context.submit("Request a new plan", ["kind": "replan_missing_checks", "task_id": task["id"], "attempt_id": attempt["id"],
                    "expected_version": context.version, "candidate_hash": attempt["candidate_hash"], "reason": .string(text.trimmed)],
                    "Use this candidate as the starting point for a new plan.\n\n" + text.trimmed) {
                    if feedback == draft { feedback = nil }
                }
            }.desktopAction(.primary).disabled(text.trimmed.isEmpty || text.utf8.count > 4096 || context.providerHeld)
        }
    }

    private var result: some View {
        DecisionPanel("Review the result", "doc.text.magnifyingglass") {
            let final = context.currentReview("final")
            if context.exactSnapshot {
                prose("Files saved " + context.snapshot["created_at"].localTime).font(.headline)
                prose(context.workspace)
            } else {
                Text("The saved files are missing or out of date. Refresh before deciding.").foregroundColor(studio.colors.warning)
            }
            if let final, final["delivery_state"] == "finished" {
                prose("Final verification · " + final["verdict"].words)
                if !context.sessions.contains(where: { $0["id"] == final["session_id"] }) {
                    Text("The verifier’s session is outside the current list. Check the review history below.")
                }
                if final["feedback"].filled {
                    StudioDisclosure("Final verifier’s report") { prose(final["feedback"].text) }
                    context.reviewLinks(final)
                }
            } else {
                Text("Current final verification is unconfirmed. Check the review history below.")
            }
            StudioDisclosure("Result details") {
                facts("Candidate \(attempt["candidate_hash"].text)\nSnapshot \(attempt["accepted_snapshot_id"].text)\nManager conformance revision \(attempt["manager_conformance_revision"].digits)")
            }
        }
    }

    private func transition(_ proposal: J) -> some View {
        let payload = proposal["payload"]
        let manager = context.manager
        let route = context.phase + ">" + payload["phase"].text
        let allowed = ["planning>plan_review", "implementation>code_review", "checks>final_review", "manager_handoff>human_review"]
        let current = proposal["state"] == "proposed" && attempt["status"] == "running" && !proposal.id.isEmpty &&
            !manager.isNull && proposal["role_generation_id"] == manager["role_generation_id"] &&
            payload["role_generation_id"] == manager["role_generation_id"] && payload["expected_task_version"] == context.version &&
            payload["source_phase"] == attempt["phase"] && payload["plan_hash"] == attempt["plan_hash"] &&
            payload["candidate_hash"] == attempt["candidate_hash"] && !payload["evidence"].items.isEmpty && allowed.contains(route)
        let safe = manager["status"] == "exited" || (manager["status"] == "running" && manager["readiness"] == "idle_candidate")
        let destination = payload["phase"] == "human_review" ? "your review" : payload["phase"].words
        let change = payload["source_phase"].words + " → " + destination
        return DecisionPanel("Manager proposal", "arrow.right.circle") {
            prose(change)
            evidence("Supporting evidence", payload["evidence"])
            if current && !context.main {
                let title = "Move to " + destination
                Button(title) {
                    context.submit(title, ["kind": "apply_transition", "task_id": task["id"],
                        "expected_version": context.version, "proposal_id": proposal["id"]],
                        change + "\nProposal \(proposal.id) · generation \(manager["role_generation_id"].text)")
                }.disabled(!safe)
                if !safe { Text("Wait for the Manager to finish this step.") }
            } else { Text("This proposal no longer applies to this task.") }
        }
    }

    private var reviews: some View {
        let budgets = task["review_budgets"].items.filter { $0["attempt_id"] == attempt["id"] }
        let history = Array(task["reviews"].items.reversed())
        return DecisionPanel("TRIP reviews", "checkmark.seal") {
            rows(attempt["progression"].isNull ? budgets : []) { budget in
                prose("\(budget["kind"].words.capitalized) · \(budget["spent"].digits) spent · \(budget["remaining"].digits) left · \(budget["initial_allowance"].digits) initial + \(budget["extension_allowance"].digits) extra")
            }
            if history.isEmpty { Text("No reviews have been requested.") }
            if !history.isEmpty {
                Text("Review history covers all attempts. Compare the reviewed hash with the current plan or candidate.").font(.callout)
                rows(history) { review in
                    let outcome = review["verdict"].filled ? review["verdict"].words : review["delivery_state"].words
                    StudioDisclosure(review["kind"].words.capitalized + " review · " + outcome) {
                        VStack(alignment: .leading, spacing: 5) {
                            if review["feedback"].filled { prose(review["feedback"].text) }
                            context.reviewLinks(review)
                            facts("Reviewed hash \(review["candidate_hash"].text)\nRequest \(review.id) · \(review["delivery_state"].words) · \(review["ambiguity_state"].words)\nSession \(review["session_id"].text) · generation \(review["role_generation_id"].text)")
                        }
                    }
                }
            }
            rows(context.matching("trip_explorer")) { item in
                StudioDisclosure("Explorer · \(item["stage"].words) · \(item["activated"].yes ? "activated" : "skipped")") {
                    prose(item["trigger"].text)
                    facts("Decision \(item.id) · \(item["created_at"].localTime)\nCandidate \(item["candidate_hash"].text)")
                    evidence("Scope", item["census"])
                    evidence("Limits", item["limits"])
                    evidence("Findings", item["outcome"])
                    evidence("Additional authorization", item["additional_authorization"])
                }
            }
            if context.live && (task["attention"] == "needs_input" || task["attention"] == "needs_review_budget" ||
                history.contains(where: { $0["verdict"] == "needs_rework" && $0["candidate_hash"] == attempt["candidate_hash"] })) {
                Button("Review recovery in Diagnostics") { context.model.navigate(.diagnostics) }
            }
        }
    }
}

@MainActor
extension DecisionContext {
    func localRoundEvidence(_ row: J) -> [String] {
        let head = snapshot["manifest"]["candidate_head"]
        guard attempt["id"] == row["attempt_id"], attempt["candidate_hash"] == row["candidate_hash"],
              head.isNull || head == row["commit"],
              exactSnapshot, snapshot["id"] == row["snapshot_id"] ||
                (snapshot["kind"] == "accepted" && (head == row["commit"] ||
                    attempt["progression"]["candidate"]["snapshot_id"] == row["snapshot_id"]))
        else { return [] }
        let progression = attempt["progression"]
        var labels = [String]()
        if acceptedResult { labels.append(task.serviceAcceptanceLabel ?? progression.acceptanceLabel ?? "Accepted locally") }
        if single {
            guard boundResult else { return labels }
            if run["selected_check_ids"] == [] {
                labels.append("Single agent · No checks selected")
            } else {
                labels.append(singleChecksComplete ? "Single agent · Selected checks passed" : "Single agent · Check results unconfirmed")
            }
        } else if let final = currentReview("final"), final["attempt_id"] == attempt["id"],
                  final.permits("snapshot_id", row["snapshot_id"]),
                  final["delivery_state"] == "finished", final["verdict"] == "approved",
                  requiredChecksComplete, !progression.exceptionAccepted, progression.currentWaivers.isEmpty {
            labels.append("Final verification approved · Required checks passed")
        } else if !acceptedResult && ["code_review", "final_review"].contains(phase) && attempt["status"] == "running" {
            labels.append("In review · Verification unconfirmed")
        } else {
            labels.append("Independent verification unconfirmed")
        }
        return labels
    }

    var currentRun: Bool { single && !attempt.id.isEmpty && run["attempt_id"] == attempt["id"] }
    var boundResult: Bool {
        let result = run["result"]
        return currentRun && exactSnapshot && !result.id.isEmpty && result["snapshot_id"] == snapshot["id"] &&
            result["candidate_hash"] == attempt["candidate_hash"] && result["selected_check_revision"].number != nil &&
            result["summary"].filled && result["acceptance_rows"].list && result["acceptance_rows"].items.allSatisfy {
                $0["criterion"].filled && ["met", "unmet"].contains($0["status"].text) && $0["evidence"].list
            }
    }
    func runActionAvailable(_ name: String) -> Bool {
        live && currentRun && !retired && !failedProbe && run["available_actions"].includes(name)
    }
    func offersRun(_ name: String) -> Bool {
        (!main || name == "accept_result" || name == "cancel") && runActionAvailable(name)
    }
    var decidingResult: Bool {
        currentRun && run["result"]["candidate_hash"].filled && (offersRun("accept_result") ||
            offersRun("request_rework") || offersRun("authorize_check") ||
            ["awaiting_selected_checks", "awaiting_human"].contains(run["stage"].text))
    }
}

struct AgentResultSummary: View {
    let result: J

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            prose(result["summary"].text)
            requirements
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    @MainActor fileprivate var requirements: some View {
        VStack(alignment: .leading, spacing: 8) {
            rows(result["acceptance_rows"].items) { row in
                prose("\(row["criterion"].text) · reported \(row["status"].words)").font(.headline)
                if row["evidence"].items.isEmpty { Text("No supporting evidence was reported.") }
                rows(row["evidence"].items) { item in
                    prose(item["kind"].words.capitalized + " · " + item["detail"].text)
                }
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

@MainActor
private struct SingleRun: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @State private var message = ""
    private var run: J { context.run }
    private var result: J { run["result"] }
    private var changes: [J] { run["guidance_changes"].items }

    var body: some View {
        DecisionPanel(context.showsResultDecision ? "Review the result" : "Single agent", "doc.text") {
            if run.isNull {
                Text("No run is recorded yet.")
            } else if !context.currentRun {
                Text("This result belongs to another run. Refresh before reviewing it.")
            } else {
                if !context.showsResultDecision {
                    prose(run["stage"].words.capitalized).font(.headline)
                    if context.terminal || run["stage_reason"] != context.task["progress"]["waiting_reason"] {
                        prose(run["stage_reason"].text)
                    }
                }
                if run["probe_admission_id"].filled {
                    Text("This is an agent access test.")
                    context.reviewProject
                }
                if result.isNull { Text("The agent has not submitted a result yet.") }
                else { resultEvidence }
                if !run["review"].isNull {
                    let record = run["review"]
                    if context.boundResult && record["result_binding_id"] == result["id"] && record["candidate_hash"] == result["candidate_hash"] {
                        StudioDisclosure("Independent review · " + record["verdict"].words) { review(record) }
                    } else {
                        StudioDisclosure("Earlier review · not verified for this result") { review(record) }
                    }
                }
                if !changes.isEmpty {
                    Text("Accepting this result also accepts these instruction-file changes.").foregroundColor(studio.colors.warning)
                    rows(changes) { change in
                        prose(change["path"].text)
                        if change["candidate_sha256"].isNull { Text("Deleted or no longer a regular file.") }
                        StudioDisclosure("File details") {
                            facts("Base \(change["base_revision"].text)\nApproved \(change["approved_sha256"].text)\nResult \(change["candidate_sha256"].text)")
                        }
                    }
                }
                if run["stage"] == "accepted" && run["integration_recorded"].flag &&
                    !context.state.workspacePlan(for: context.task)["task_branch"].validTaskBranch {
                    Text("Integration is recorded.")
                }
                StudioDisclosure("Run details") {
                    if run["stage_reason"].filled { prose(run["stage_reason"].text) }
                    facts("Profile \(run["profile_revision_id"].text) · configuration \(run["execution_config_revision_id"].text)")
                }
                if context.live && !context.retired && !context.main { resume }
            }
        }.protectEdits(context.model, name: "agent message", when: !message.isEmpty)
    }

    private var resultEvidence: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Agent’s report").font(.headline)
            prose(result["summary"].text)
            context.resultLinks
            if !result["acceptance_rows"].items.isEmpty {
                StudioDisclosure("Evidence for expected results") { AgentResultSummary(result: result).requirements }
            }
            StudioDisclosure("Result details") {
                facts("Result \(result.id) · \(result["state"].words) · \(result["created_at"].localTime)\nSnapshot \(result["snapshot_id"].text)\nCandidate \(result["candidate_hash"].text)\nCheck selection \(result["selected_check_revision"].digits)")
            }
            if !context.boundResult { Text("The report or matching saved files are incomplete. Refresh before reviewing.") }
        }
    }

    private func review(_ review: J) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            prose("Independent review \(review["ordinal"].digits) · \(review["state"].words) · \(review["verdict"].words)").font(.headline)
            prose(review["summary"].text)
            if review["reason"].filled { prose(review["reason"].text) }
            rows(review["findings"].items) { prose("• " + $0.text) }
            ReportLinks(model: context.model, source: nil,
                        text: ([review["summary"].text, review["reason"].text] + review["findings"].items.map(\.text)).joined(separator: "\n"))
            facts("Delivery \(review["delivery_id"].text) · \(review["remaining_deliveries"].digits) left · repair used \(review["repair_used"].flag ? "yes" : "no")\nResult \(review["result_binding_id"].text) · candidate \(review["candidate_hash"].text)")
        }
    }

    @ViewBuilder private var resume: some View {
        let writer = run["resume"]
        let session = context.sessions.first { $0["id"] == writer["session_id"] } ?? .null
        let matches = session.isNull || (session["transcript_epoch"] == writer["transcript_epoch"] &&
            session["role"] == "single_agent" && session["has_newer_generation"].no && session["resume_count"] == writer["resume_count"])
        if !context.decidingResult && !writer.isNull && !context.failedProbe {
            if context.offersRun("resume_run") && writer["available"].flag && !context.providerHeld &&
                writer["session_id"].filled && writer["transcript_epoch"].filled && matches {
                entry("Message or answer for this agent (optional)", $message, limit: 16384)
                Button("Resume agent") {
                    context.submit("Resume agent", ["kind": "resume_run", "task_id": context.task["id"], "attempt_id": run["attempt_id"],
                        "expected_version": context.version, "session_id": writer["session_id"], "transcript_epoch": writer["transcript_epoch"],
                        "message": message.trimmed.isEmpty ? .null : .string(message.trimmed)],
                        "Resume this conversation once. This can use provider quota.\nSession \(writer["session_id"].text) · epoch \(writer["transcript_epoch"].text)\n\n" + message.trimmed,
                        route: .workflow) { message = "" }
                }.disabled(message.utf8.count > 16384)
            } else if ["blocked", "needs_action"].contains(run["stage"].text) {
                Text("Resume agent is currently unavailable.")
                if writer["reason"].filled { StudioDisclosure("Resume requirements") { prose(writer["reason"].text) } }
                Text("If the provider changed, check its version and sign-in. You can start a new task and keep this run for reference.")
                Button("Check AI tools") { context.model.openProviders(.overview) }
            }
        }
    }
}

@MainActor
private struct CandidateFiles: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @State private var filter = ""

    var body: some View {
        let saved = context.snapshot.isNull ? context.progressionSnapshot : context.snapshot
        let manifest = saved["manifest"]
        let entries = manifest["entries"].items
        let files = entries.filter { filter.isEmpty || $0["path"].text.localizedCaseInsensitiveContains(filter) }
        DecisionPanel("Saved files", "folder") {
            if saved.isNull {
                Text("No files are available for this result. Refresh after the agent finishes.")
            } else {
                if context.snapshot.isNull {
                    Text("Open View saved changes in TRIP decisions to inspect this candidate.")
                } else if !context.exactSnapshot {
                    Text("This file list is incomplete or out of date. Refresh the task.").foregroundColor(studio.colors.warning)
                }
                evidence("Files changed by this task", manifest["task_changed_paths"])
                if !context.snapshot.isNull && !context.showsResultDecision && !context.acceptedResult { ViewChanges(context: context) }
                Text("The saved file list includes unchanged files.")
                StudioDisclosure("Snapshot details") {
                    if context.attempt["base_revision"].filled { facts("Starting commit \(context.attempt["base_revision"].text)") }
                    facts("Snapshot \(saved.id) · \(saved["created_at"].localTime)\nManifest \(saved["manifest_hash"].text)\nCandidate HEAD \(manifest["candidate_head"].text)")
                }
                if manifest["entries_truncated"].flag || (manifest["total_entries"].number ?? 0) > Int64(entries.count) {
                    Text("The service returned only \(entries.count) of \(manifest["total_entries"].digits) entries.").foregroundColor(studio.colors.warning)
                }
                StudioDisclosure("Saved file list (\(entries.count))") {
                    HStack {
                        TextField("Find a file", text: $filter).desktopFind().accessibilityLabel("Filter saved files")
                        if !filter.isEmpty { Button("Clear filter") { filter = "" }.desktopAction(.navigation) }
                    }
                    if files.isEmpty { Text(filter.isEmpty ? "No files listed." : "No matches. Clear the filter to see the saved file list.") }
                    rows(files) { file in
                        let mode = file["mode"].number.map { String($0, radix: 8) } ?? "unknown"
                        let kind = file["deleted"].flag ? "deleted" : file["kind"].text
                        prose(file["path"].text + " · " + kind)
                        facts("Mode \(mode) · \(file["bytes"].digits) bytes · \(file["hash"].text)")
                        if file["symlink_target"].filled { facts("Target " + file["symlink_target"].text) }
                    }
                }
            }
        }
    }
}

func passedCheck(_ run: J, _ candidate: J) -> Bool {
    candidate.filled && run["candidate_hash"] == candidate && run["status"] == "finished" &&
        run["settled"] != false && run["passed"] != false && run["inputs_hash"].isString &&
        run["exit_code"] == 0 && run["freshness_state"] == "current"
}

private func checkCommand(_ command: J, single: Bool) -> String? {
    let kind = command[single ? "command_kind" : "kind"].text
    guard command["cwd"].filled else { return nil }
    let shell = command[single ? "shell_command" : "shell"]
    if kind == "exact_shell" {
        guard shell.filled, command["executable"].isNull else { return nil }
        return "Shell command\n" + shell.text
    }
    guard kind == (single ? "exact_argv" : "structured_argv"), command["executable"].filled, shell.isNull,
          case .array(let args) = command["arguments"], args.allSatisfy({
              if case .string = $0 { return true }
              return false
          }) else { return nil }
    let argv = [command["executable"].text] + args.map(\.text)
    return "Executable and arguments\n" + argv.map { String(reflecting: $0) }.joined(separator: " ")
}

private func checkScope(_ check: J, command: String, directory: J) -> String {
    "\(command)\nRun in \(directory.text)\nCheck \(check["check_id"].text)\nCommand hash \(check["exact_command_hash"].text)\nScope \(check["scope_hash"].text)"
}

@MainActor
private struct CheckCommandPreview: View {
    @Environment(\.studio) private var studio
    let text: String

    var body: some View {
        prose(text).font(.body.monospaced())
            .foregroundColor(studio.colors.text)
            .padding(studio.gap)
            .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: 9))
            .overlay(RoundedRectangle(cornerRadius: 9).stroke(studio.border))
    }
}

@MainActor
private struct CheckEvidence: View {
    @Environment(\.studio) private var studio
    let run: J
    let candidate: J
    var selectedPass: Bool?

    private var status: String {
        if passedCheck(run, candidate) {
            guard let selectedPass else { return "Passed on this result" }
            return selectedPass ? "Passed · No action needed" : "No passing result for this version"
        }
        if run["never_started"].flag { return "Check never started" }
        if run["status"] == "reconciled_interrupted" {
            return run["settled"].flag ? "Interrupted · Stop confirmed" : "Interrupted"
        }
        if run["status"].oneOf("launch_ambiguous", "recovery_required") || run["launch_state"] == "capture_failed" {
            return "Outcome unconfirmed"
        }
        if run["status"] != "finished" { return run["status"].filled ? run["status"].words : "Status unavailable" }
        if let code = run["exit_code"].number, code != 0 { return "Failed · exit \(code)" }
        if run["exit_code"] == 0 && run["inputs_hash"].isNull { return "Input evidence missing" }
        if run["candidate_hash"] != candidate || run["freshness_state"] != "current" { return "No passing result for this version" }
        return "Outcome unknown"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                let passed = passedCheck(run, candidate) && selectedPass != false
                StudioBadge(status, passed ? .success : .neutral)
                Text(verbatim: run["created_at"].localTime).foregroundColor(studio.muted)
            }
            if run["evidence"]["output_truncated"].flag || run["evidence"]["capture_incomplete"].flag {
                Text("Some output wasn’t saved.").foregroundColor(studio.colors.warning)
            }
            StudioDisclosure("Run evidence") {
                VStack(alignment: .leading, spacing: 6) {
                    facts("Run \(run.id) · \(run["elapsed_millis"].digits) ms · \(run["freshness_state"].words)\nCandidate \(run["candidate_hash"].text)\nInputs \(run["inputs_hash"].text)")
                    if run["check_id"].filled { facts("Check \(run["check_id"].text) · revision \(run["selected_check_revision"].digits)") }
                    if run["suite_name"].filled { prose("Suite " + run["suite_name"].text) }
                    if run["executable"].filled { facts(([run["executable"]] + run["arguments"].items).map { String(reflecting: $0.text) }.joined(separator: " ")) }
                    if run["launch_error"].filled { prose(run["launch_error"].text) }
                    evidence("Expected results covered", run["acceptance_coverage"])
                    evidence("Service evidence and output", run["evidence"])
                }
            }
        }
    }
}

@MainActor
private struct TripChecks: View {
    let context: DecisionContext

    var body: some View {
        let requested = context.model.selectedServiceCheck
        let selected = context.matching("trip_task_verification").sorted { lhs, rhs in
            lhs == requested && rhs != requested
        }
        let list = context.state["trip_checks"].items.filter { $0["project_id"] == context.project["id"] }
        let passed = selected.filter { context.currentPass($0) }
        if let requested, !selected.contains(requested) {
            StudioBadge("The selected check changed. Review the current checks before deciding.", .pending)
        }
        if selected.isEmpty {
            Text("No selected checks are recorded. TRIP needs a required check to finish verification.")
        } else {
            StudioBadge("\(passed.count) of \(selected.count) checks passed on this result", passed.count == selected.count ? .success : .neutral)
            if !context.main && passed.count != selected.count { Text("Argus Prime runs these checks. Agent permissions are separate.") }
            rows(selected) { selection in
                Divider()
                if selection == requested {
                    Label("Selected in Queue", systemImage: "checkmark.circle").font(.headline)
                }
                TripCheck(context: context, selection: selection, check: list.first { $0["id"] == selection["check_id"] } ?? .null)
            }
        }
        let configured = list.filter { $0["config_revision_id"] == context.attempt["config_revision_id"] }
        if !configured.isEmpty {
            StudioDisclosure("Checks from the project configuration") {
                rows(configured) { check in
                    prose("\(check["check_key"].text) · \(check["category"].words) · \(check["enabled"].yes ? "enabled" : "disabled")")
                    facts(check["original_text"].text)
                }
            }
        }
    }
}

@MainActor
private struct TripCheck: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    let selection, check: J
    private var auth: J { selection["authorization"] }
    private var preview: J { auth["family_preview"] }
    private var command: J { selection["command"] }
    private var rerun: Bool { auth["action_state"] == "current_receipt" }
    private var actionable: Bool {
        let attempt = context.attempt
        return context.live && context.phase == "checks" && !context.single && selection["required"].flag &&
            check["enabled"].yes && !check.id.isEmpty && check["id"] == selection["check_id"] &&
            selection["candidate_hash"].digest && selection["candidate_hash"] == attempt["candidate_hash"] &&
            selection["selected_revision"].number != nil && selection["selected_revision"] == attempt["selected_checks_revision"] &&
            selection["exact_command_hash"].digest && selection["scope_hash"].digest &&
            command["kind"] == check["command_kind"] && command["executable"] == check["executable"] &&
            command["arguments"] == check["arguments"] && command["shell"] == check["shell_command"] &&
            command["cwd"] == check["cwd"] && auth["source"] == "service_check" &&
            (auth["action_state"] == "actionable" || (rerun && auth["rerun_available"].flag))
    }
    private var familyAllowed: Bool {
        command["kind"] == "structured_argv" && !auth["family"].flag && preview["source"] == "service_check" &&
            preview["project_id"] == context.project["id"] && preview["lifetime"] == "project" &&
            preview["current_arguments"] == command["arguments"] && preview["repository_identity"] == context.project["repository_identity"] &&
            ["command_family", "arguments", "coverage", "registered_root", "worktree", "warning"].allSatisfy { preview[$0].filled }
    }
    private var familyDetail: String {
        "Project rule · \(preview["command_family"].text)\n\(preview["arguments"].text)\n\(preview["coverage"].text)\nRegistered root \(preview["registered_root"].text)\nWorktree \(preview["worktree"].text)\nRepository \(preview["repository_identity"].text)\n\(preview["warning"].text)"
    }

    var body: some View {
        let passed = context.currentPass(selection)
        let run = context.selectedRun(selection)
        VStack(alignment: .leading, spacing: 7) {
            prose("\(check["check_key"].text) · \(check["category"].words) · \(selection["required"].flag ? "required" : "optional")").font(.headline)
            if !run.isNull {
                if auth["checks_waived"].flag {
                    if run["status"].oneOf("launch_reserved", "running") {
                        Text("Waiting for this check to finish. The waiver does not stop a running check.")
                    } else if run["settled"] == false && !run["never_started"].flag {
                        Text("Argus Prime cannot confirm that this check stopped safely. Review recovery in Diagnostics.")
                    }
                }
                CheckEvidence(run: run, candidate: context.attempt["candidate_hash"], selectedPass: passed)
            } else { Text("No run is recorded for this selection.") }
            if let text = checkCommand(command, single: false) {
                let description = "\(text)\nRun in \(command["cwd"].text) · timeout \(check["timeout_seconds"].digits) seconds"
                if !passed { CheckCommandPreview(text: description) }
                StudioDisclosure("Command and coverage details") {
                    if passed { facts(description) }
                    if check["original_text"].filled { prose(check["original_text"].text) }
                    facts("Check \(selection["check_id"].text) · selection \(selection["selected_revision"].digits)\nCommand hash \(selection["exact_command_hash"].text)\nScope \(selection["scope_hash"].text)\nCandidate \(selection["candidate_hash"].text)")
                    evidence("Relevant inputs", check["relevant_inputs"])
                    evidence("Expected results covered", check["acceptance_rows"])
                    evidence("Invalidation rules", check["invalidation"])
                }
                if auth["checks_waived"].flag {
                    Text("Checks were waived for this selection. Saved results remain available.")
                } else if context.main {
                    if !passed { permission(text) }
                } else if !passed && run["candidate_hash"] == context.attempt["candidate_hash"] &&
                    (run["never_started"].flag || run["status"].oneOf("launch_ambiguous", "recovery_required",
                        "launch_failed", "precondition_failed", "reconciled_interrupted") || run["launch_state"] == "capture_failed" ||
                        (run["status"] == "finished" && (context.attempt["status"] == "needs_input" || run["inputs_hash"].isNull))) {
                    taskCheckStatus(run)
                    if run["never_started"].flag && !auth["authorized"].flag {
                        Text("A one-time permission cannot be reused. Review any new permission request separately.")
                        if !context.allows("retry") { permission(text) }
                    }
                } else if auth["state"] == "approved_for_task" {
                    if !passed { taskCheckStatus(run) }
                } else if passed {
                    if actionable {
                        StudioDisclosure("Run this check again") {
                            CheckCommandPreview(text: description)
                            if auth["peer_approval_pending"].flag {
                                Text("Another check still needs permission. Running this check again leaves that decision open.")
                            }
                            permission(text)
                        }
                    }
                } else {
                    permission(text)
                }
                rule
            } else if !passed {
                Text("Command or folder missing. Refresh before deciding.")
            }
        }
    }

    @ViewBuilder private func taskCheckStatus(_ run: J) -> some View {
        let current = run["candidate_hash"] == context.attempt["candidate_hash"]
        if current && run["status"] == "reconciled_interrupted" && run["settled"].flag {
            Text("Recovery confirmed this check stopped. It has no passing result. Review the evidence before deciding whether to waive checks for this revision.")
        } else if current && (run["status"].oneOf("launch_ambiguous", "recovery_required", "reconciled_interrupted") || run["launch_state"] == "capture_failed" ||
                       (run["status"] == "finished" && run["settled"] == false)) {
            Text("The outcome is unknown. Check recovery in Diagnostics before trying again.")
        } else if current && run["status"].oneOf("launch_failed", "precondition_failed") {
            if run["never_started"] == true {
                Text(context.allows("retry")
                     ? "Choose Retry in Task controls to recheck this selection. Retry grants no new permission."
                     : "This check never started. Review the launch details before continuing.")
            } else {
                Text("Argus Prime cannot confirm whether the check started. Review recovery in Diagnostics.")
            }
        } else if current && run["status"] == "finished" && run["exit_code"] != 0 {
            Text("This check didn’t pass. Read the evidence before requesting changes.")
        } else if current && run["status"] == "finished" && run["inputs_hash"].isNull {
            Text("Argus Prime can’t verify which inputs this run checked. It cannot count as a pass or run again automatically.")
        } else if current && run["status"] == "finished" && run["freshness_state"] != "current" {
            Text("The result is out of date. Review the recorded inputs before continuing.")
        } else if !run.checkInProgress && !context.project.checksHeld && context.attempt["status"] == "running" {
            Text("Approved for this task. Argus Prime runs this check automatically.")
        }
    }

    @ViewBuilder private func permission(_ text: String) -> some View {
        if context.currentPass(selection) {
            Text("This check passed. Review permission before running it again.")
        } else {
            if auth["state"].filled { prose("Permission · " + auth["state"].words) }
            if auth["coverage_explanation"].filled { prose(auth["coverage_explanation"].text) }
            if auth["inactive_reason"].filled { prose(auth["inactive_reason"].text) }
        }
        if context.selectedRun(selection).checkInProgress {
            Text("Wait for this check to finish before running it again.")
        } else if actionable {
            actions(checkScope(selection, command: text, directory: command["cwd"]))
        } else if auth["action_state"] != "inactive" && context.live {
            Text("The selected command or scope cannot be verified. Refresh before deciding.").foregroundColor(studio.colors.warning)
        }
    }

    @ViewBuilder private func actions(_ detail: String) -> some View {
        let scope = detail + "\nSelection revision \(selection["selected_revision"].digits)"
        HStack {
            if !context.main && (auth["authorized"] == false || rerun) {
                let title = rerun ? "Allow one more check" : "Allow one check"
                Button(title) {
                    decide(title, "approved", "once", "Let Argus Prime run this check once for this result.\n" + scope)
                }.desktopAction(auth["authorized"].flag ? .secondary : .primary)
            }
            if !rerun && auth["state"] != "denied" {
                Button("Deny", role: .destructive) { decide("Deny check", "denied", "once", "Deny this exact selection.\n" + scope) }
                    .desktopAction(.destructive)
            }
        }
        if !context.main && auth["authorized"].flag && (rerun || context.attempt["status"] == "running") {
            let title = rerun ? "Run the approved check again" : "Run the approved check"
            Button(title) {
                var request: J = ["kind": "check_run", "attempt_id": selection["attempt_id"],
                    "check_id": selection["check_id"], "expected_candidate_hash": context.attempt["candidate_hash"]]
                var detail = "Request a service check using the existing permission.\n" + scope
                if rerun {
                    let prior = context.selectedRun(selection)
                    guard prior["id"].filled, context.currentPass(selection) else { return }
                    request["prior_run_id"] = prior["id"]
                    request["selected_revision"] = selection["selected_revision"]
                    detail += "\nPrior run " + prior.id
                }
                context.submit(title, request, detail, route: .operation)
            }.desktopAction(.primary).disabled(context.project.checksHeld)
        }
        if !context.main && familyAllowed {
            StudioDisclosure("Allow matching checks in this project…") {
                Text("A project rule can allow different arguments and targets. Revoke it under Selected checks. Running checks continue.")
                prose(familyDetail)
                Button("Create project rule…") {
                    decide("Create project rule", "approved", "family", familyDetail + "\n\n" + scope)
                }.desktopAction(.secondary)
            }
        } else if auth["family_unavailable_reason"].filled {
            StudioDisclosure("Why a reusable rule is unavailable") { prose(auth["family_unavailable_reason"].text) }
        }
    }

    private func decide(_ title: String, _ decision: J, _ lifetime: J, _ detail: String) {
        context.submit(title, ["kind": "trip", "action": "authorize_check", "attempt_id": selection["attempt_id"],
            "check_id": selection["check_id"], "selected_revision": selection["selected_revision"],
            "exact_command_hash": selection["exact_command_hash"], "scope_hash": selection["scope_hash"],
            "decision": decision, "lifetime": lifetime], detail)
    }

    @ViewBuilder private var rule: some View {
        let rule = auth["matching_rule"]
        if rule["source"] == "service_check" && !rule.id.isEmpty && rule["revision"].number != nil {
            prose("Project rule · " + rule["display_family"].text)
            if context.live && auth["family"].flag {
                Button("Revoke project rule…", role: .destructive) {
                    context.submit("Revoke project rule", ["kind": "trip", "action": "revoke_check_permission_rule",
                        "rule_id": rule["id"], "expected_revision": rule["revision"]],
                        "Remove this permission for future reservations in the project. Running checks continue.\n\(rule["display_family"].text)\nRule \(rule.id) · revision \(rule["revision"].digits)")
                }.desktopAction(.destructive)
            }
        }
    }
}

struct SingleCheckPresentation {
    let status: String
    let allowTitle: String?
    let allowForRun: Bool
    let explanation: String?

    init(_ check: J, passed: Bool, accessState: J = .null) {
        let state = check["latest_run_status"]
        let refused = state == "not_started"
        let failed = state == "finished" && check["latest_run_passed"] == false
        if passed {
            status = "Passed · No action needed"
        } else if refused {
            status = "The command never started"
        } else if state == "finished" {
            status = "No passing result for this version"
        } else {
            status = state.filled ? state.words : "Not run"
        }
        let ready = !passed && (!state.filled || failed || (refused && check["latest_run_id"].filled))
            && (check["authorization"] != "authorized" || failed)
        allowTitle = ready ? (failed ? "Allow one more check" : "Allow one check") : nil
        let withdrawn = accessState == "withdrawn"
        allowForRun = ready && !failed && !refused && !withdrawn
        explanation = ready && withdrawn
            ? "This task’s permission was withdrawn. Allow each check separately when it’s waiting for you." : nil
    }
}

@MainActor
private struct SingleChecks: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext

    var body: some View {
        let run = context.run
        if run.isNull || (context.currentRun && run["result"].isNull) {
            configured
        } else if !context.currentRun {
            Text("The selected checks belong to another run. Refresh to review this result.")
        } else if !run["selected_check_ids"].list || !run["checks"].list {
            Text("Check evidence is missing. Refresh before deciding.").foregroundColor(studio.colors.warning)
        } else if run["selected_check_ids"].items.isEmpty {
            Text("No checks were selected for this run.")
        } else {
            if context.singleChecksComplete {
                StudioBadge("All selected checks passed on this result", .success)
            } else if context.main {
                Text("Review the recorded checks below. New checks need a separate workspace.")
            } else if run["checks"].items.contains(where: { $0["latest_run_status"] == "not_started" }) {
                Text("A check did not start. Only a new one-time permission can start it.")
            } else if context.project.checksHeld {
                Text("Approved checks will wait until you release the hold.")
            } else if context.task["task_access"].coversChecks {
                Text("This task’s permission lets the selected checks run automatically.")
            } else {
                Text("Each selected check must pass on this result. Another run after a failure needs new permission.")
            }
            rows(run["selected_check_ids"].items) { id in
                Divider()
                if let check = run["checks"].items.first(where: { $0["check_id"] == id }) {
                    selected(check)
                } else { facts("Check \(id.text) · evidence is unavailable") }
            }
        }
    }

    @ViewBuilder private var configured: some View {
        let source = context.currentRun ? context.run : context.task["workflow"]
        let ids = source[context.currentRun ? "selected_check_ids" : "check_ids"].items
        let project = context.state["workflow_execution"].items.first { $0["project_id"] == context.project["id"] } ?? .null
        let config = project["configurations"].items.first { $0["id"] == source["execution_config_revision_id"] } ?? .null
        if ids.isEmpty {
            Text("No checks are selected.")
        } else {
            if !context.main { Text("You can approve checks after the result is saved.") }
            rows(ids) { id in
                if let item = config["checks"].items.first(where: { $0["id"] == id }) {
                    prose(item["check_key"].text).font(.headline)
                    if let command = checkCommand(item, single: true) { facts(command + "\nRun in " + item["cwd"].text) }
                    evidence("Expected results covered", item["acceptance_rows"])
                    evidence("Relevant inputs", item["relevant_inputs"])
                } else { facts("Check \(id.text) · configuration unavailable") }
            }
        }
    }

    @ViewBuilder private func selected(_ check: J) -> some View {
        let passed = context.singlePass(check)
        let state = check["latest_run_status"]
        let presentation = SingleCheckPresentation(check, passed: passed,
            accessState: context.currentRun ? context.task["task_access"]["status"]["state"] : .null)
        prose(check["check_key"].text).font(.headline)
        StudioBadge(presentation.status, passed ? .success : .neutral)
        if !context.main && state == "not_started" && check["authorization"] != "authorized" {
            Text("The earlier permission cannot start this check. Review the saved files and command before you allow one check.")
        }
        if !passed && check["authorization"].filled { prose("Permission · " + check["authorization"].words) }
        if let command = checkCommand(check, single: true) {
            let scope = checkScope(check, command: command, directory: check["cwd"])
            if !passed { CheckCommandPreview(text: command + "\nRun in " + check["cwd"].text) }
            StudioDisclosure("Check details") {
                if check["original_text"].filled { prose(check["original_text"].text) }
                facts(scope)
                if check["latest_run_id"].filled { facts("Run " + check["latest_run_id"].text) }
            }
            if let title = presentation.allowTitle, context.boundResult, context.phase == "awaiting_checks",
               context.runActionAvailable("authorize_check"), check["check_id"].filled,
               check["exact_command_hash"].digest, check["scope_hash"].digest {
                if !context.main, let explanation = presentation.explanation { Text(explanation) }
                HStack {
                    if !context.main {
                        Button(title) {
                            decide(check, title, "authorized", "once", "Let Argus Prime run this command once for this result.\n" + scope)
                        }.desktopAction(.primary)
                        if presentation.allowForRun {
                            Button("Allow for this task run…") {
                                decide(check, "Allow for this task run", "authorized", "run", "Allow this check for this task run.\n" + scope)
                            }.desktopAction(.secondary)
                        }
                    }
                    if check["authorization"] != "denied" {
                        Button("Deny", role: .destructive) { decide(check, "Deny check", "denied", "once", scope) }
                            .desktopAction(.destructive)
                    }
                }
            } else if !passed && context.live {
                if ["running", "launch_reserved"].contains(state.text) {
                    Text("The check is starting or running. Wait for its result.")
                } else if ["launch_ambiguous", "recovery_required"].contains(state.text) {
                    Text("The check’s outcome is unknown. Review recovery in Diagnostics before trying again.")
                } else if state == "unavailable" {
                    Text("Argus Prime can’t verify the saved check evidence. Review the run before continuing.")
                } else if context.main {
                    Text("This task can’t run new checks in the original folder.")
                } else if !context.boundResult {
                    Text("Refresh to verify the saved result before allowing a check.")
                } else if context.attempt["status"] == "needs_input" && context.run["stage_reason"].filled {
                    Text("The check is waiting for the issue shown above to be resolved.")
                } else if check["authorization"] == "authorized" && check["latest_run_passed"] != false {
                    Text(context.project.checksHeld ? "Permission granted. New checks are on hold."
                         : "Permission granted. Waiting for the check to finish.")
                } else {
                    Text("No current request matches this check. Refresh before deciding.")
                }
            }
        } else if !passed { Text("The exact command or folder is missing. Refresh to review this check.") }
    }

    private func decide(_ check: J, _ title: String, _ decision: J, _ lifetime: J, _ detail: String) {
        context.submit(title, ["kind": "authorize_check", "task_id": context.task["id"], "attempt_id": context.run["attempt_id"],
            "check_id": check["check_id"], "exact_command_hash": check["exact_command_hash"], "scope_hash": check["scope_hash"],
            "decision": decision, "lifetime": lifetime], detail + "\nResult \(context.run["result"].id)", route: .workflow)
    }
}

private let guidanceByteLimit = 64 * 1024 - 13 // The provider input also contains paste framing and Enter.

@MainActor
struct SessionGuidance: View {
    @ObservedObject var model: DesktopModel

    var body: some View {
        let context = DecisionContext(model, page: .sessions)
        let manager = context.manager
        if context.canGuideManager && context.target.isNull && model.sessionID == manager.id {
            ManagerMessage(context: context, session: manager, question: "")
                .id(context.key + [manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
        } else {
            if context.managerKeyboardOnly {
                context.managerKeyboardHelp
            } else if !context.main && context.runningManager && !context.managerAcceptsMessages {
                Text("This Manager is view only. Give feedback when you review the plan or result.")
            }
            Button("Review task controls") { model.navigate(.decisions) }.desktopAction(.navigation)
        }
    }
}

@MainActor
private struct ManagerMessage: View {
    let context: DecisionContext
    let session: J
    let question: String
    @State private var message = ""

    var body: some View {
        let title = question.isEmpty ? "Queue a message" : "Send reply"
        VStack(alignment: .leading, spacing: 7) {
            entry(question.isEmpty ? "Message for the Manager" : "Your reply to the Manager", $message, limit: guidanceByteLimit)
            StudioDisclosure("Session details") {
                facts("Manager session \(session.id) · generation \(session["role_generation_id"].text)")
            }
            if message.trimmed.isEmpty { Text("Enter a message for the Manager.").font(.callout) }
            Button(title) {
                let text = message
                let source = question.isEmpty ? "" : "\nQuestion report \(question)"
                context.submit(title, ["kind": "guidance", "task_id": context.task["id"], "expected_version": context.version,
                    "role_generation_id": session["role_generation_id"], "body": .string(text)],
                    "Queue once for Manager \(session.id) · generation \(session["role_generation_id"].text)\(source)\n\n" + text) {
                    if message == text { message = "" }
                }
            }.desktopAction(.primary).disabled(message.trimmed.isEmpty || message.utf8.count > guidanceByteLimit)
            Text("The Manager receives this at a safe pause. Your message grants no approval. If work stays paused, review Task controls.")
                .font(.callout)
        }.protectEdits(context.model, name: "manager message", when: !message.isEmpty)
    }
}

extension J {
    func editableGuidance(attempt: J, manager: J) -> Bool {
        attempt["status"] == "running" && self["attempt_id"] == attempt["id"] &&
            manager["role"] == "manager" && manager["status"] == "running" && manager["role_generation_id"].present &&
            manager["role_generation_id"] == self["role_generation_id"] && (self["message_revision"].number ?? 0) > 0 &&
            !id.isEmpty && self["state"] == "queued" && self["report_reminder"].isNull &&
            fields["delivery_session_id"] == J.null && self["unsubmitted"].flag &&
            self["reason"].oneOf("awaiting_supported_idle_boundary", "human_guidance_edited")
    }

    func guidanceRequest(task: J, replacement: String?) -> J {
        var request: J = ["kind": replacement == nil ? "cancel_guidance" : "edit_guidance", "task_id": task["id"],
            "guidance_id": self["id"], "expected_version": task["version"], "expected_revision": self["message_revision"]]
        if let replacement { request["body"] = .string(replacement) }
        return request
    }
}

struct QueuedGuidanceEdit: Equatable {
    let original: J
    var text: String

    func canSave(over current: J?) -> Bool {
        current == original && !text.trimmed.isEmpty && text != original["body"].text && text.utf8.count <= guidanceByteLimit
    }
}

@MainActor
private struct GuidancePanel: View {
    let context: DecisionContext
    private var manager: J { context.manager }
    @StateObject private var active = EvidencePages()
    @StateObject private var completed = EvidencePages()
    // A refresh drops later pages until the service confirms their new revision.
    @State private var edits = [String: QueuedGuidanceEdit]()

    var body: some View {
        let counts = context.state["guidance_counts"][context.attempt.id]
        let initial = context.matching("guidance")
        let pending = initial.filter(\.activeGuidance)
        let total = counts["active"].number ?? Int64(pending.count)
        let history = counts["completed"].number ?? 0
        let loaded = active.current(context.model) && active.remaining != nil
        let actions = active.merged(with: pending, model: context.model)
        let previous = completed.current(context.model) ? completed.rows : []
        let messages = counts.isNull ? initial : actions + previous
        let available = context.canGuideManager
        let visible = Set(messages.filter(editable).map(\.id))
        let missing = edits.keys.filter { !visible.contains($0) }.sorted()
        if available || context.runningManager || !messages.isEmpty || total > 0 || history > 0 || !edits.isEmpty {
            DecisionPanel("Messages to the Manager", "bubble.left.and.bubble.right") {
                if available {
                    ManagerMessage(context: context, session: manager, question: "")
                        .id([manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
                } else if context.managerKeyboardOnly {
                    context.managerKeyboardHelp
                } else if !context.main && context.runningManager && !context.managerAcceptsMessages {
                    Text("This Manager is view only. Give feedback when you review the plan or result.")
                }
                if Int64(actions.count) < total {
                    Text("\(total - Int64(actions.count)) pending messages are outside this view.")
                    Button(loaded ? "Show more pending messages" : "Load pending messages") {
                        active.more("active", model: context.model)
                    }.disabled(active.loading)
                }
                if active.failed || completed.failed || active.stale(context.model) || completed.stale(context.model) {
                    Text("Messages changed or couldn’t load. Refresh this task before deciding.")
                }
                ForEach(missing, id: \.self) { id in
                    if let edit = edits[id] {
                        Text("This message isn’t in the current list. Check pending messages or copy your edit before discarding it.")
                        Text(verbatim: edit.text).textSelection(.enabled)
                        Button("Discard edit") { edits[id] = nil }
                    }
                }
                ForEach(messages, id: \.id) { item in
                    Divider()
                    if context.reviewingResult {
                        StudioDisclosure("Message details · \(item["created_at"].localTime)") {
                            prose(item["body"].text)
                            ReportLinks(model: context.model, source: nil, text: item["body"].text)
                            facts("\(item["state"].words) · revision \(item["message_revision"].digits)")
                        }
                    } else {
                        prose(item["body"].text)
                        ReportLinks(model: context.model, source: nil, text: item["body"].text)
                        facts("\(item["state"].words) · \(item["created_at"].localTime) · revision \(item["message_revision"].digits)")
                    }
                    if item["state"] == "delivery_unknown" {
                        Text("Delivery unconfirmed. Check the agent’s output before sending another message.")
                        if let session = context.sessions.first(where: {
                            $0["id"] == item["delivery_session_id"] && $0["role_generation_id"] == item["role_generation_id"]
                        }) {
                            Button("Open delivery session") { context.openSession(session.id) }.desktopAction(.navigation)
                        } else {
                            Text("The delivery session is unavailable. Check History for the recorded message.")
                            Button("Open History") { context.model.navigate(.history) }.desktopAction(.navigation)
                        }
                    } else if item["state"] == "written_awaiting_submit" {
                        Text("Message entered. The provider hasn’t confirmed it was sent.")
                        Button("Open History") { context.model.navigate(.history) }.desktopAction(.navigation)
                    } else if item["state"].oneOf("delivery_reserved", "submitted") {
                        Text(item["state"] == "submitted" ? "Submitted. Waiting for acknowledgement." : "Delivery reserved. Wait for confirmation.")
                    } else if editable(item) {
                        QueuedGuidance(context: context, item: item, pages: active, edit: $edits[item.id])
                            .id([item.id, manager.id])
                    }
                }
                if Int64(previous.count) < history {
                    Button("Show completed messages · \(history - Int64(previous.count)) remaining") {
                        completed.more("completed", model: context.model)
                    }.disabled(completed.loading)
                }
            }.onDisappear { active.reset(); completed.reset() }
                .task(id: context.key + [context.state["revision"].text]) {
                    active.reset()
                    completed.reset()
                    if context.current && total > Int64(pending.count) { active.more("active", model: context.model) }
                }
        }
    }

    private func editable(_ item: J) -> Bool {
        context.runningManager && item.editableGuidance(attempt: context.attempt, manager: manager)
    }
}

@MainActor
private struct QueuedGuidance: View {
    let context: DecisionContext
    let item: J
    @ObservedObject var pages: EvidencePages
    @Binding var edit: QueuedGuidanceEdit?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let draft = edit {
                entry("Edit queued message", Binding(get: { edit?.text ?? "" }, set: { edit?.text = $0 }), limit: guidanceByteLimit)
                if draft.original != item {
                    Text("The queued message changed. Copy any edits you want to keep, then discard this edit and reopen the message.")
                }
                HStack {
                    Button("Save changes") { submit(cancel: false) }
                        .disabled(!context.managerAcceptsMessages || !draft.canSave(over: item))
                    Button("Discard edit") { edit = nil }
                }
            } else {
                HStack {
                    if context.managerAcceptsMessages {
                        Button("Edit message") { edit = QueuedGuidanceEdit(original: item, text: item["body"].text) }
                    }
                    Button("Cancel queued message", role: .destructive) { submit(cancel: true) }.desktopAction(.destructive)
                }
            }
        }
    }

    private func submit(cancel: Bool) {
        let latest = pages.merged(with: context.model.state["guidance"].items, model: context.model)
            .first { $0.id == item.id }
        let submitted = edit
        guard context.current, latest == item, cancel || submitted?.canSave(over: latest) == true, context.runningManager,
              item.editableGuidance(attempt: context.attempt, manager: context.manager),
              cancel || context.managerAcceptsMessages else { return context.model.showError(DesktopError.stale.localizedDescription) }
        let draft = submitted?.text ?? ""
        let request = item.guidanceRequest(task: context.task, replacement: cancel ? nil : draft)
        let change = cancel ? "" : "\n\nReplacement\n" + draft
        context.submit(cancel ? "Cancel queued message" : "Save changes", request,
            "Queued message \(item.id) · revision \(item["message_revision"].digits)\n\n" + item["body"].text + change) {
            if edit == submitted { edit = nil }
        }
    }
}

private func validInstruction(_ file: J) -> Bool {
    guard file["path"].filled, file["previous_sha256"].digest, file["sha256"].digest,
          file["previous_sha256"] != file["sha256"], desktopDigest(file["content"].text) == file["sha256"].text else { return false }
    guard let baseline = file.fields["baseline"] else { return file.fields["diff"] == nil }
    guard baseline["revision"].filled else { return false }
    switch baseline["source"].text {
    case "unavailable": return baseline["sha256"].isNull && baseline["reason"].filled && file["diff"].isNull
    case "base_commit", "pinned":
        guard baseline["sha256"].digest, baseline["reason"].isNull,
              (baseline["source"] == "pinned") == (baseline["sha256"] == file["previous_sha256"]),
              case .array(let diff) = file["diff"] else { return false }
        return diff.allSatisfy { line in
            if line["kind"] == "unchanged" { return (line["lines"].number ?? 0) > 0 }
            guard case .string = line["text"] else { return false }
            return ["context", "added", "removed"].contains(line["kind"].text)
        }
    default: return false
    }
}

@MainActor
private struct InstructionReview: View {
    let context: DecisionContext
    @State private var preview: J = .null
    @State private var errorText = ""
    @State private var loading = false

    private func matches(_ page: J) -> Bool {
        page["task_id"] == context.task["id"] && page["expected_version"] == context.version &&
            page["attempt_id"] == context.attempt["id"] && page["plan_hash"] == context.attempt["plan_hash"] &&
            page["config_revision_id"] == context.attempt["config_revision_id"]
    }

    var body: some View {
        DecisionPanel("Changes to agent instructions", "doc.badge.gearshape") {
            Text("These files can affect future work. Review only the changes covered by the approved plan. Other holds stay in effect.")
            Button(preview.isNull ? "Review planned documentation update" : "Reload files") { loading = true }
                .disabled(loading)
            if loading { ProgressView("Reading the current workspace…").controlSize(.small) }
            if !errorText.isEmpty { prose(errorText) }
            if !preview.isNull {
                if !matches(preview) {
                    Text("The task or plan changed. Load the current files before approving.")
                } else if preview["files"].items.isEmpty {
                    Text("No changed instruction files qualify under this plan.")
                } else {
                    facts("Workspace \(preview["workspace"]["path"].text)\nBase \(preview["workspace"]["base_revision"].text)\nPolicy \(preview["policy_hash"].text)")
                    rows(preview["files"].items) { file in comparison(file) }
                    if !context.main {
                        Button("Approve these instruction changes") { approve() }.desktopAction(.primary)
                    }
                }
            }
        }
        .task(id: loading) {
            guard loading else { return }
            defer { loading = false }
            preview = .null
            errorText = ""
            do {
                let path = "/api/tasks/\(desktopSegment(context.task.id))/guidance-reauthorization"
                let page = try await context.model.read(path)
                guard context.current, matches(page) else { throw DesktopError.stale }
                let files = page["files"].items
                guard page["policy_hash"].digest, page["workspace"]["path"].filled, page["workspace"]["base_revision"].filled,
                      Set(files.map { $0["path"].text }).count == files.count, files.allSatisfy(validInstruction)
                else { throw DesktopError.invalid }
                preview = page
            } catch {
                errorText = error is CancellationError ? DesktopError.stale.localizedDescription : error.localizedDescription
            }
        }
    }

    private func comparison(_ file: J) -> some View {
        let baseline = file["baseline"]
        return VStack(alignment: .leading, spacing: 5) {
            Divider()
            prose(file["path"].text).font(.headline)
            facts("Approved \(file["previous_sha256"].text)\nNew \(file["sha256"].text)")
            if !file["diff"].isNull {
                Text(baseline["source"] == "pinned" ? "Compared with the approved copy" :
                        "Compared with the starting commit. Your approved copy was different.")
                facts("Baseline \(baseline["revision"].text) · \(baseline["sha256"].text)")
                facts(file["diff"].items.map { line -> String in
                    if line["kind"] == "unchanged" { return "… \(line["lines"].digits) unchanged lines …\n" }
                    let prefix = line["kind"] == "added" ? "+ " : line["kind"] == "removed" ? "− " : "  "
                    return prefix + line["text"].text
                }.joined())
                StudioDisclosure("Complete new content") { prose(file["content"].text).font(.body.monospaced()) }
            } else {
                prose(baseline["reason"].filled ? baseline["reason"].text : "No comparison is available. Review the complete new content.")
                prose(file["content"].text).font(.body.monospaced())
            }
        }
    }

    private func approve() {
        guard matches(preview), !preview["files"].items.isEmpty, !loading else {
            context.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let files = preview["files"].items.map { file -> J in
            ["path": file["path"], "previous_sha256": file["previous_sha256"], "sha256": file["sha256"]]
        }
        let detail = files.map { "\($0["path"].text)\n\($0["previous_sha256"].text) → \($0["sha256"].text)" }.joined(separator: "\n")
        context.submit("Approve these instruction changes", ["kind": "reauthorize_attempt_guidance",
            "task_id": preview["task_id"], "attempt_id": preview["attempt_id"], "expected_version": preview["expected_version"],
            "plan_hash": preview["plan_hash"], "config_revision_id": preview["config_revision_id"],
            "policy_hash": preview["policy_hash"], "files": .array(files)],
            "Keep only these exact documentation updates in \(preview["workspace"]["path"].text).\n\(detail)\nConfiguration \(preview["config_revision_id"].text)\nPolicy \(preview["policy_hash"].text)") {
            preview = .null
        }
    }
}

@MainActor
struct TaskComments: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    @State private var draft = ""
    @State private var notes: [J] = []
    @State private var cursor = ""
    @State private var loaded = false
    @State private var errorText = ""
    @State private var loading = false

    var body: some View {
        DecisionPanel("Private task notes", "note.text") {
            Text("These notes stay in task history. Agents won’t receive them as instructions.").foregroundColor(studio.muted)
            entry("Note for the task history", $draft, limit: 16384)
            Button("Save task note…") { add() }.desktopAction(.secondary)
                .disabled(draft.trimmed.isEmpty || draft.utf8.count > 16384 || loading)
            HStack {
                Button(loaded ? "Reload notes" : "Show notes") { reload() }.disabled(loading)
                if !cursor.isEmpty { Button("Check earlier activity for notes") { loading = true }.disabled(loading) }
                if loading { ProgressView().controlSize(.small) }
            }
            if !errorText.isEmpty { prose(errorText) }
            if loaded && notes.isEmpty { Text("No notes in the activity shown here.") }
            rows(notes) { note in
                Divider()
                facts(note["created_at"].localTime + " · " + note["actor_kind"].words)
                prose(note["body"].text)
            }
        }
        .protectEdits(context.model, name: "task note", when: !draft.isEmpty)
        .task(id: [loading ? "loading" : "idle", context.state["revision"].text,
                   context.model.busy || context.model.refreshing ? "refreshing" : "ready"]) {
            guard loading, !context.model.busy, !context.model.refreshing else { return }
            defer { if !Task.isCancelled { loading = false } }
            errorText = ""
            do {
                let path = "/api/tasks/\(desktopSegment(context.task.id))/activity"
                let query = cursor.isEmpty ? [:] : ["cursor": cursor]
                let page = try await context.model.read(desktopPath(path, query))
                guard !Task.isCancelled, context.current else { throw DesktopError.stale }
                let comments = page["events"].items.filter { $0["entity_kind"] == "comment" }
                let next = page["next_cursor"].text
                guard next.isEmpty || (next.hasPrefix(context.task.id + ":") && next != cursor),
                      comments.allSatisfy({ !$0.id.isEmpty && $0["body"].filled && $0["created_at"].filled })
                else { throw DesktopError.invalid }
                notes.append(contentsOf: comments)
                cursor = next
                loaded = true
            } catch {
                if !Task.isCancelled {
                    errorText = error is CancellationError ? DesktopError.stale.localizedDescription : error.localizedDescription
                }
            }
        }
    }

    private func reload() {
        notes = []
        cursor = ""
        loaded = false
        loading = true
    }

    private func add() {
        let text = draft
        context.submit("Save task note", ["kind": "add_task_comment", "task_id": context.task["id"], "body": .string(text)],
                       "Save a note on this task. It won’t instruct the agent.\n\n" + text) {
            if draft == text { draft = "" }
            reload()
        }
    }
}

extension J {
    func reviewerResumeLimit(for session: J) -> String? {
        if mainCheckout { return retiredCheckoutNotice }
        let attempt = self["active_attempt"], view = attempt["progression"]
        guard self["workflow"]["family"] != "single_agent",
              session["role"].oneOf("plan_reviewer", "code_reviewer", "final_verifier"),
              session["task_id"] == self["id"], session["attempt_id"] == attempt["id"],
              view["delivery_remaining"] == 0 else { return nil }
        return view.reviewLimitNotice
    }

    fileprivate var reviewLimitNotice: String {
        let next = self["actions"].items.contains { $0["action"] == "set_cap" }
            ? "In Decisions, choose Set task review limit. Raising the limit does not start or resume work."
            : "Open Decisions to check pending deliveries and recovery before changing the limit."
        return "No review deliveries remain under the task limit. Resuming a reviewer needs another delivery. " + next
    }

    var acceptanceLabel: String? {
        let outcome = self["acceptance_outcome"]
        return outcome == "accepted" ? "Accepted locally" : outcome.exceptionOutcomeLabel
    }

    fileprivate var exceptionOutcomeLabel: String? {
        switch text {
        case "accepted_with_exceptions": return "Accepted with exceptions"
        case "accepted_without_independent_verification": return "Accepted without independent verification"
        default: return nil
        }
    }

    var exceptionAccepted: Bool { acceptanceLabel != nil && self["acceptance_outcome"] != "accepted" }

    fileprivate var currentWaivers: [J] {
        self["decisions"].items.filter {
            $0["decision"]["attempt_id"] == self["attempt_id"] && $0["decision"]["action"] == "waive"
        }
    }

    var planReviewWaived: Bool {
        currentWaivers.contains { $0["decision"]["gate"] == "plan_review" && $0["plan_hash"] == self["plan_hash"] }
    }

    fileprivate var reviewCapacity: String {
        let budgets = self["budgets"].items.map {
            "\($0["kind"].words.capitalized) · \($0["spent"].digits) used · \($0["remaining"].digits) left (\($0["initial"].digits) initial + \($0["extension"].digits) added)"
        }
        let repairs = "Repair cycles · \(self["repair_remaining"].digits) of \(self["repair_allowance"].digits) left"
        let limit = self["delivery_cap"].isNull ? "no task limit set" :
            "\(self["delivery_remaining"].digits) left under limit of \(self["delivery_cap"].digits)"
        let total = "Task reviews · \(self["spent"].digits) charged · \(self["reserved"].digits) reserved · " + limit
        return (budgets + [repairs, total]).joined(separator: "\n")
    }

    fileprivate var waivesExploration: Bool { self["action"] == "waive" && self["gate"] == "exploration" }

    fileprivate var explorerWaiverScope: String? {
        let scope = self["explorer_scope"]
        guard scope["id"].filled, scope["id"] == self["explorer"],
              scope["stage"].filled, scope["question"].filled else { return nil }
        return "Explorer stage · \(scope["stage"].text)\nQuestion · \(scope["question"].text)\nDecision ID · \(scope.id)"
    }

    fileprivate func choiceTitle(in view: J) -> String {
        guard waivesExploration, view.explorerWaiverScope != nil else { return progressionTitle }
        return progressionTitle + " · " + view["explorer_scope"]["stage"].text
    }

    fileprivate func progressionOffers(_ replacement: ReviewReplacement?) -> [J] {
        if mainCheckout { return self["actions"].items.filter { $0["action"].nonExecutingProgression } }
        return self["actions"].items.filter { $0["action"] != "replace_reviewer" || replacement?.action == $0 }
    }

    fileprivate var progressionTitle: String {
        if self["kind"] == "replace_reviewer" || self["action"] == "replace_reviewer" {
            return "Replace reviewer"
        }
        let gate = self["gate"].words
        switch self["action"].text {
        case "grant": return "Add capacity · " + gate
        case "until_approved": return "Allow until approved · " + gate
        case "set_cap": return "Set task review limit"
        case "revoke": return "Revoke unused extras · " + gate
        case "repair":
            switch self["gate"].text {
            case "plan_review": return "Revise the plan and review it again"
            case "code_review": return "Repair the code and review it again"
            case "final_repair": return "Repair and repeat final verification"
            default: return "Repair and continue · " + gate
            }
        case "review": return "Request " + gate
        case "waive": return "Waive " + gate
        case "accept": return "Accept saved result"
        case "refresh": return "Refresh Main for inspection"
        case "retire": return "Close pending review request"
        case "replan": return "Start linked plan from saved files"
        case "fresh_plan": return "Return to drafts without copying files"
        case "adopt": return "Adopt current policy"
        default: return self["action"].words + " · " + gate
        }
    }
}

@MainActor
struct ProgressionSummary: View {
    let view: J
    var replacement: ReviewReplacement? = nil
    var historyOnly = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let outcome = view.acceptanceLabel {
                StudioBadge(outcome, view.exceptionAccepted ? .pending : .success)
            }
            if !historyOnly && view["live"].yes {
                prose(view["phase"].words.capitalized + " · " + view["status"].words + " · " + view["attention"].words)
                if view["blocker"].filled { Label(view["blocker"].text, systemImage: "pause.circle") }
                if !view.mainCheckout && !view["current_policy"].flag {
                    Text("Older workflow. Review adoption or start a new plan before paid work. Check activation and team settings in Project setup.")
                }
                let offers = view.progressionOffers(replacement)
                if offers.isEmpty {
                    Text("No workflow choice is available now. Check Task controls and recovery in Diagnostics.")
                } else {
                    StudioDisclosure("Available decisions and potential paid work") {
                        rows(offers) { offer in
                            prose(offer.choiceTitle(in: view) + " · " + offer["potential_paid_work"].text)
                        }
                    }
                }
            }
            if view["decisions"].items.contains(where: {
                $0["decision"]["attempt_id"] == view["attempt_id"] && $0["effect"]["live_drift"].flag
            }) {
                Text("You accepted only the saved files. Later workspace edits were excluded.")
            }
            if !view.currentWaivers.isEmpty {
                prose("Waived in this run · " + view.currentWaivers.map { $0["decision"]["gate"].words }.joined(separator: ", "))
            }
            prose(view.reviewCapacity).font(.callout)
            if !historyOnly && view["live"].yes && view["delivery_remaining"] == 0 {
                Label(view.reviewLimitNotice, systemImage: "pause.circle")
            }
            Text("The task limit counts delivered and uncertain reviews across all runs, including reviewer resumes, rechecks and final reviews. Writer calls and dollar costs are separate. Project limits still apply.")
                .font(.caption).foregroundColor(.secondary)
            latestEvidence
            StudioDisclosure("Review history and human decisions") {
                history
            }
            if !historyOnly && view["live"].yes && view["actions"].items.contains(where: { $0.waivesExploration }) {
                if let scope = view.explorerWaiverScope {
                    prose("Waive only this exploration\n" + scope)
                } else {
                    Text("The exploration could not be identified. Refresh the task before waiving it.")
                }
            }
        }
    }

    private var latestEvidence: some View {
        let latest = view["latest_review"]
        let candidate = view["candidate"]
        return VStack(alignment: .leading, spacing: 5) {
            if latest.isNull {
                Text("No review recorded for this run.")
            } else {
                let verdict = latest["verdict"].filled ? latest["verdict"].words : "no verdict"
                prose("Latest \(latest["kind"].words) review · \(latest["delivery_state"].words) · " + verdict).font(.headline)
                if latest["feedback"].filled {
                    let feedback = latest["feedback"].text
                    if feedback.count > 480 {
                        prose(String(feedback.prefix(480)) + "…")
                        StudioDisclosure("Complete reviewer feedback") { prose(feedback) }
                    } else { prose(feedback) }
                }
                let subject = latest["kind"] == "plan" ? view["plan"]["hash"] : candidate["manifest_hash"]
                if latest["candidate_hash"] != subject {
                    Text("This review covers a different version.")
                }
            }
            if !candidate.isNull {
                facts("Saved candidate · " + candidate["manifest_hash"].text)
            } else if !historyOnly && view["live"].yes {
                Text("No complete candidate is available. A fresh plan will not copy prior files.")
            }
            if !view["plan"].isNull { facts("Plan · " + view["plan"]["hash"].text) }
            if view["selected_checks"].items.isEmpty { Text("No checks selected for this revision.") }
            if view["checks"].items.contains(where: {
                $0["candidate_hash"] == candidate["manifest_hash"] && $0["revision"] == view["checks_revision"] &&
                    ($0["freshness"] != "current" || $0["exit_code"] != 0 || $0["status"] != "finished")
            }) {
                Text("Some check runs for this version have no current pass. Inspect Check runs and any later results.")
            }
            if view["checks"].items.isEmpty {
                Text("No check runs recorded for this attempt.")
            } else {
                StudioDisclosure("Check runs (\(view["checks"].items.count))") {
                    rows(view["checks"].items) { check in
                        let current = check["candidate_hash"] == candidate["manifest_hash"] && check["revision"] == view["checks_revision"]
                        prose("\(check["check_id"].text) · \(check["status"].words) · \(check["freshness"].words) · exit \(check["exit_code"].digits)" +
                              (current ? "" : " · other version"))
                    }
                }
            }
            StudioDisclosure("Inspect revision and evidence") {
                if view["unanswered_request"].filled { facts("Unanswered request " + view["unanswered_request"].text) }
                if view["unlaunched_request"].filled { facts("Reserved request " + view["unlaunched_request"].text) }
                facts("Workflow \(view["workflow_version"].text) · Policy \(view["policy_version"].text)\nRevision \(view["revision"].text)\nBase \(view["base_revision"].text)")
                evidence("Saved plan", view["plan"])
                evidence("Candidate", candidate)
                evidence("Latest request", latest)
                evidence("Selected checks", view["selected_checks"])
                evidence("Check results", view["checks"])
                evidence("Reviewer settings", view["profiles"])
            }
        }
    }

    @ViewBuilder var history: some View {
        rows(Array(view["review_history"].items.reversed())) { request in
            let kind = request["cycle"].isNull ? request["kind"].words.capitalized : "Recheck " + request["cycle"].digits
            let result = request["verdict"].filled ? request["verdict"].words : "no verdict"
            let charge = request["spent_at"].isNull ? "no charge recorded" : "charged " + request["spent_at"].localTime
            let epoch = evidenceLines(request["epoch"])
            StudioDisclosure("\(kind) · \(request["delivery_state"].words) · \(result) · \(charge) · Epoch \(epoch)") {
                facts(evidenceLines(request))
            }
        }
        if !view["review_resumes"].items.isEmpty {
            Text("Reviewer resumes").font(.headline)
            Text("Each dedicated recheck records its first charge on the review request. A charged resume uses one more delivery.")
                .font(.callout)
            rows(Array(view["review_resumes"].items.reversed())) { invocation in
                reviewResume(invocation)
            }
        }
        rows(Array(view["repair_cycles"].items.reversed())) { cycle in
            evidence("Repair \(cycle["cycle"].digits) · \(cycle["state"].words)", cycle)
        }
        rows(Array(view["decisions"].items.reversed())) { receipt in
            let decision = receipt["decision"]
            StudioDisclosure(decision.progressionTitle + " · " + receipt["at"].localTime) {
                prose(decision["note"].text)
                prose("Recorded outcome · " + receipt["effect"]["outcome"].words)
                if decision["kind"] == "replace_reviewer" {
                    facts("Failed request · " + decision["failed_request_id"].text + "\nNew request · " + receipt["effect"]["request_id"].text)
                }
                if receipt["effect"]["live_drift"].flag { Text("Later workspace edits were excluded.") }
                evidence("Scope, charges and evidence", receipt)
            }
        }
    }

    private func reviewResume(_ invocation: J) -> some View {
        let kind = invocation["dedicated"].flag ? "Dedicated recheck" : "Reviewer resume"
        let charge: String
        switch invocation["charged"] {
        case .bool(true): charge = "charged"
        case .bool(false): charge = "no additional charge"
        default: charge = "charge unknown"
        }
        return VStack(alignment: .leading, spacing: 3) {
            prose("\(kind) · \(invocation["state"].words) · \(charge)")
            facts("Request \(evidenceLines(invocation["request_id"])) · Epoch \(evidenceLines(invocation["epoch"]))")
            facts("Invocation \(evidenceLines(invocation["invocation_id"])) · Run \(evidenceLines(invocation["attempt_id"]))")
        }
    }
}

@MainActor
private struct ProgressionPanel: View {
    let context: DecisionContext
    @State private var selection: J = .null
    @State private var revision: J = .null
    @State private var note = ""
    @State private var rounds = ""
    @State private var limit = ""
    @State private var savedOnly = false

    private var view: J { context.attempt["progression"] }
    private var prospectiveOutcome: String? { view["prospective_acceptance_outcome"].exceptionOutcomeLabel }
    private var action: J { selection["action"] }
    private var gate: J { selection["gate"] }
    private var replacement: ReviewReplacement? { context.main ? nil : ReviewReplacement(task: context.task, in: context.state) }
    private var offers: [J] { view.progressionOffers(replacement) }
    private var main: Bool { view["workspace_mode"] == "main_checkout" && context.main }
    private var isolated: Bool { view["workspace_mode"] == "isolated_worktree" && !context.main }
    private var usesFiles: Bool { action.oneOf("accept", "replan") }
    private var canAdd: Bool { action.oneOf("grant", "review", "repair", "replan") }
    private var needsLimit: Bool { action.oneOf("until_approved", "set_cap") }
    private var canSetLimit: Bool { canAdd || needsLimit || action == "fresh_plan" }
    private var stale: Bool {
        revision != view["revision"] || !offers.contains(selection) || !context.targetMatches ||
            view["task_id"] != context.task["id"] || view["attempt_id"] != context.attempt["id"] ||
            view["expected_version"] != context.version || !revision.digest || (!isolated && !main)
    }

    var body: some View {
        DecisionPanel("TRIP decisions", "person.crop.circle.badge.checkmark") {
            if let replacement {
                replacementNotice(replacement)
            } else if !context.main && view["actions"].items.contains(where: { $0["action"] == "replace_reviewer" }) {
                Label("The saved review couldn’t be matched. Refresh and check review history.", systemImage: "exclamationmark.triangle")
                Button("Reload review") { context.model.refresh() }.desktopAction(.secondary)
            }
            ProgressionSummary(view: view, replacement: replacement)
            if context.live && !view["candidate"].isNull {
                if let target = ChangeTarget(progression: context) {
                    Button {
                        guard context.current, target.isCurrent(context.model) else {
                            context.model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        ChangesWindow.show(model: context.model, comparison: .review(target))
                    } label: {
                        Label("View saved changes", systemImage: "macwindow.on.rectangle")
                    }.desktopAction(.secondary).help("Compare this saved candidate with its starting version in a read-only window.")
                } else {
                    Text("The saved candidate could not be matched. Refresh the task before comparing files.")
                }
            }
            if !selection.isNull {
                if stale {
                    if action == "replace_reviewer" && context.model.pending != nil {
                        Label("Check the saved request before choosing again.", systemImage: "info.circle")
                    } else {
                        Label("The task, selection or evidence changed. Copy your note and choose again.", systemImage: "exclamationmark.triangle")
                    }
                    prose(note)
                    if action == "replace_reviewer" && context.model.pending == nil {
                        Button("Reload review") { context.model.refresh() }.desktopAction(.secondary)
                    }
                } else {
                    editor
                }
                Button("Clear choice and note") { clear() }.desktopAction(.secondary)
            } else if context.live && view["live"].yes && !offers.isEmpty {
                Menu("Choose a human decision…") {
                    rows(offers) { offer in
                        Button(offer.choiceTitle(in: view)) {
                            selection = offer
                            revision = view["revision"]
                        }.disabled(offer.waivesExploration && view.explorerWaiverScope == nil)
                    }
                }
                Text("Use Task controls to pause or cancel when available.").font(.caption)
            }
        }
        .onChange(of: context.model.pending?.id) { _ in
            guard action == "replace_reviewer", let pending = context.model.pending, pending.taskID == context.task.id,
                  pending.request?.kind == "replace_reviewer" else { return }
            revision = .null
        }
        .protectEdits(context.model, name: "workflow decision", when: !note.isEmpty || !rounds.isEmpty || !limit.isEmpty || savedOnly)
    }

    @ViewBuilder private func replacementNotice(_ offer: ReviewReplacement) -> some View {
        Label(offer.stage + " · " + offer.failure, systemImage: "exclamationmark.triangle").font(.headline)
        prose("You can wait without sending a request. To continue this review, choose Replace reviewer below.")
        let saved = offer.binding
        facts("Failed request · " + saved["failed_request_id"].text + "\nGeneration · " + saved["generation_id"].text)
        facts("Result · " + saved["candidate_hash"].text + "\nHandoff · " + saved["handoff_hash"].text)
        let prior = view.row("review_history", saved["failed_request_id"].text)
        if let charge = prior.fields["spent_at"] {
            if charge.isNull { Text("No charge is recorded for this request.") }
            else if charge.present { prose("Original delivery charged · " + charge.localTime) }
        }
        prose("Remaining for this review · " + saved["remaining"].digits)
        prose(offer.consequence)
        StudioDisclosure("Reviewer and saved handoff") { facts(offer.evidence) }
    }

    private var consequence: String {
        switch action.text {
        case "replace_reviewer": return replacement?.consequence ?? "Refresh the task before deciding."
        case "grant", "until_approved", "revoke", "set_cap":
            return "Change capacity only. This does not launch work or change permissions. The total limit applies to all review types across runs."
        case "replan":
            return "Start a linked run with the saved files. Only unused allowances carry over. Additional rounds apply to plan review. Approvals do not carry over."
        case "fresh_plan":
            if isolated {
                return "Return to Drafts and keep the task branch at the reserved commit. The new run won’t copy files or inherit approvals from this run. History and charges remain. Review task knowledge and remaining allowances, then choose Queue task separately."
            }
            return "End this run without copying files. History and charges remain. Choose Queue task separately to start again."
        case "refresh":
            return "Save the current Main files as a new candidate. Inspect the new revision before deciding. Files stay in place."
        case "accept":
            guard let prospectiveOutcome else { return "The service could not confirm how this acceptance will be recorded." }
            return prospectiveOutcome + "\nFinish this task with the saved version. Skip all remaining recommendations and Manager handoff. Missing or failed checks and reviews stay on record. Dependencies still require verified integration. No files are merged."
        case "waive":
            if selection.waivesExploration, let scope = view.explorerWaiverScope {
                return scope + "\nSkip only this Explorer request. Other pending explorations remain open."
            }
            return gate == "plan_review" ? "Approve this plan without requiring a passing review. Allow file changes separately." :
                "Skip only this step. No passing result is recorded. Remaining steps can still require approval."
        case "repair":
            if gate == "plan_review" {
                return "Ask the Manager to revise the plan and the Plan Reviewer to check it again. This can use credits. File changes still need separate permission."
            }
            if gate == "final_repair" {
                return "Authorize a repair, affected checks, a retained recheck and a fresh final review. Each cycle needs two review deliveries and can use credits."
            }
            return "Authorize code changes and another code review. This can use credits. The task’s permissions and limits still apply."
        case "retire":
            return view["unanswered_request"].filled ? "Close the unanswered request. Keep its charge and missing verdict." :
                "Release this unlaunched reservation."
        case "adopt": return "Use the current policy in this run. Keep previous charges and allowances."
        case "review": return "Resume review on this revision using the available allowance."
        default: return "This app cannot explain the selected decision. Refresh the task."
        }
    }

    private var effect: String {
        var lines = [consequence, "Potential paid work · " + selection["potential_paid_work"].text]
        if usesFiles {
            lines.append(main ? "Main must match. If it changed, choose Refresh Main for inspection." :
                savedOnly ? "Use saved files even if the workspace changed. Exclude later edits and leave them in place." :
                "Stop if the separate workspace differs from the saved version.")
        }
        return lines.joined(separator: "\n")
    }

    @ViewBuilder private var editor: some View {
        Text(verbatim: selection.choiceTitle(in: view)).font(.headline)
        if usesFiles {
            WorkspaceComparisonCheck(context: context, snapshot: view["candidate"]["snapshot_id"], accepted: false)
                .id(revision.text)
        }
        if usesFiles && isolated {
            Toggle("Use only the saved version even if the separate workspace changed", isOn: $savedOnly)
        }
        prose(effect)
        if canAdd {
            let label = action == "replan" ? "Additional plan reviews" : "Additional rounds"
            TextField(action == "grant" ? "Additional rounds required" : label + " (blank uses existing capacity)", text: $rounds)
                .accessibilityLabel(label)
        }
        if canSetLimit {
            TextField(needsLimit ? "Total task review limit required" : "Total task review limit (blank keeps current limit)", text: $limit)
                .accessibilityLabel("Total task review limit across all runs")
        }
        entry("Reason for this decision", $note, limit: 4096)
        if let issue { Text(verbatim: issue).foregroundColor(.secondary) }
        Button("Review decision…") { submit() }.desktopAction(.primary).disabled(issue != nil)
    }

    private var issue: String? {
        if selection.waivesExploration && view.explorerWaiverScope == nil {
            return "Refresh the task to identify the exploration before waiving it."
        }
        if action == "accept" && prospectiveOutcome == nil {
            return "Refresh the task and check the acceptance outcome before deciding."
        }
        guard action.oneOf("grant", "until_approved", "set_cap", "revoke", "review", "repair", "waive",
                           "accept", "replan", "fresh_plan", "refresh", "retire", "adopt", "replace_reviewer") else {
            return "Check for an app update before choosing this action."
        }
        if action == "replace_reviewer" {
            guard selection == replacement?.action, rounds.isEmpty, limit.isEmpty, !savedOnly else {
                return "The review changed. Clear the choice and inspect the saved handoff again."
            }
            if context.model.pending != nil { return "Check the saved request before making another decision." }
        }
        if !rounds.isEmpty || action == "grant" {
            guard let value = Int64(rounds), value > 0 else { return "Enter a positive whole number of additional rounds." }
        }
        if !limit.isEmpty || needsLimit {
            guard let cap = Int64(limit), cap > 0, let spent = view["spent"].number, let reserved = view["reserved"].number,
                  spent >= 0, reserved >= 0, cap >= spent, cap - spent >= reserved else {
                return "Enter a positive task limit that covers charged and reserved reviews."
            }
        }
        if action.oneOf("review", "repair") {
            let repair = gate == "final_repair"
            let budget = view["budgets"].items.first { $0["kind"].text + "_review" == gate.text }
            let remaining = repair ? view["repair_remaining"].number : budget?["remaining"].number
            if remaining == 0 && rounds.isEmpty { return "Add rounds to continue. This allowance is exhausted." }
            if let cap = Int64(limit) ?? view["delivery_cap"].number,
               let spent = view["spent"].number, let reserved = view["reserved"].number,
               spent >= 0, reserved >= 0, cap >= spent, cap - spent - reserved < (repair ? 2 : 1) {
                return "Increase the total task review limit to cover this choice."
            }
        }
        if note.trimmed.isEmpty || note.utf8.count > 4096 || note.utf8.contains(0) {
            return "Enter a reason of 1 to 4096 bytes."
        }
        return nil
    }

    private func submit() {
        guard context.current, !stale, issue == nil, context.live, view["live"].yes else {
            context.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        if action == "replace_reviewer" {
            guard let replacement, selection == replacement.action else {
                context.model.showError(DesktopError.stale.localizedDescription)
                return
            }
            let request = replacement.command(in: view, note: note)
            let details = [replacement.stage + " · " + replacement.failure, effect, view.reviewCapacity,
                           replacement.evidence, "Evidence revision " + revision.text, "Your reason\n" + note]
            context.submit("Authorize one independent review", request, details.joined(separator: "\n\n"), success: clear)
            return
        }
        let request: J = [
            "kind": "progression", "task_id": view["task_id"], "attempt_id": view["attempt_id"],
            "expected_version": context.version, "revision": revision, "action": action, "gate": gate,
            "additional": .int(Int64(rounds) ?? 0), "delivery_cap": Int64(limit).map(J.int) ?? .null,
            "accept_saved_bytes": .bool(usesFiles && isolated && savedOnly), "note": .string(note)
        ]
        var details = [effect, view.reviewCapacity]
        if !rounds.isEmpty { details.append("Add \(rounds) rounds for \(gate.words).") }
        if !limit.isEmpty { details.append("Set the total task review limit to " + limit) }
        if !view["candidate"].isNull { details.append(evidenceLines(view["candidate"])) }
        if action.oneOf("waive", "accept", "repair", "review", "replan") {
            let latest = view["latest_review"]
            let verdict = latest["verdict"].filled ? latest["verdict"].words : "no verdict"
            details.append("Latest review · " + latest["kind"].words + " · " + verdict + "\n" + latest["candidate_hash"].text)
            if !view.currentWaivers.isEmpty {
                details.append("Prior waivers · " + view.currentWaivers.map { $0["decision"]["gate"].words }.joined(separator: ", "))
            }
        }
        if view["plan"]["hash"].filled { details.append("Plan " + view["plan"]["hash"].text) }
        details.append("Evidence revision " + revision.text)
        details.append("Your reason\n" + note)
        context.submit(selection.choiceTitle(in: view), request, details.joined(separator: "\n\n"), success: clear)
    }

    private func clear() {
        selection = .null
        revision = .null
        rounds = ""
        limit = ""
        note = ""
        savedOnly = false
    }
}
