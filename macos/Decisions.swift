import Foundation
import SwiftUI

private extension J {
    var yes: Bool { flag || number == 1 }
    var no: Bool { self == false || number == 0 }
    var list: Bool { if case .array = self { return true }; return false }
    var filled: Bool { !text.trimmed.isEmpty }
    var words: String { desktopWords(text) }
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
        DisclosureGroup(title) {
            facts(evidenceLines(value)).padding(.vertical, 4)
        }
    }
}

@MainActor private func panel<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
    GroupBox {
        VStack(alignment: .leading, spacing: 9, content: content)
            .frame(maxWidth: .infinity, alignment: .leading).padding(8)
    } label: {
        Text(verbatim: title).font(.headline)
    }
}

@MainActor private func rows<Content: View>(_ items: [J], @ViewBuilder content: @escaping (J) -> Content) -> some View {
    ForEach(Array(items.enumerated()), id: \.offset) { item in content(item.element) }
}

@MainActor private func entry(_ title: String, _ text: Binding<String>, limit: Int? = nil) -> some View {
    VStack(alignment: .leading, spacing: 5) {
        Text(verbatim: title)
        TextEditor(text: text).font(.body).frame(minHeight: 68, idealHeight: 78, maxHeight: 130)
            .overlay(RoundedRectangle(cornerRadius: 4).stroke(Color.secondary.opacity(0.35)))
            .accessibilityLabel(Text(verbatim: title))
        if let limit, text.wrappedValue.utf8.count > limit {
            Text("Shorten this message to \(limit) bytes.").foregroundColor(.orange)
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

    init(_ model: DesktopModel, page: DesktopPage = .decisions) {
        self.model = model
        self.page = page
        sessionID = model.sessionID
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
    var failedProbe: Bool {
        run["probe_admission_id"].filled && run["stage_reason"].text.hasPrefix("The probe did not prove the profile:")
    }
    var terminal: Bool { task["archived"].flag || ["done", "cancelled"].contains(task["lifecycle"].text) }
    var live: Bool { !terminal && !attempt.id.isEmpty && !["done", "cancelled", "failed"].contains(attempt["status"].text) }
    var reviewingResult: Bool {
        guard live, task["lifecycle"] == "awaiting_review" else { return false }
        if single {
            return currentRun && !retired && run["probe_admission_id"].isNull && run["stage"] == "awaiting_human"
        }
        return phase == "awaiting_human_review" && !actions.contains { $0["kind"] == "migrate_attempt" }
    }
    var retired: Bool {
        single && [task["workflow"]["preset"], run["preset"]].contains { !$0.isNull && $0 != "single_agent" }
    }
    var main: Bool { task["workspace_mode"] == "main_checkout" || task["workflow"]["workspace_mode"] == "main_checkout" }
    var workspace: String {
        if !main { return "Isolated worktree" }
        let scope = task["workflow"]["checkout_scope"]
        let root = scope["task_id"] == task["id"] && scope["project_id"] == project["id"] &&
            scope["workspace_mode"] == "main_checkout" ? scope["checkout_root"].text : ""
        return "Main checkout · \(root.isEmpty ? project["repository_path"].text : root)\nWork can change existing uncommitted files."
    }
    var current: Bool {
        model.page == page && model.sessionID == sessionID && identity != nil && model.identity == identity && model.target == target &&
            model.taskID == task.id && model.projectID == project.id && model.state == state
    }

    func matching(_ list: String) -> [J] {
        guard !attempt.id.isEmpty else { return [] }
        return state[list].items.filter { $0["attempt_id"] == attempt["id"] && $0.permits("task_id", task["id"]) }
    }

    func currentPass(_ selection: J) -> Bool {
        selection["selected_revision"].number != nil && selection["selected_revision"] == attempt["selected_checks_revision"] &&
            selection["candidate_hash"] == attempt["candidate_hash"] && passedCheck(selection["latest_run"], attempt["candidate_hash"])
    }

    var sessions: [J] { matching("active_sessions").filter { $0["task_id"] == task["id"] } }
    // Reviews span all attempts of a task. Identical content can recur in rework.
    func currentReview(_ kind: String) -> J? {
        let hash = attempt["candidate_hash"]
        guard hash.digest else { return nil }
        return task["reviews"].items.last { review in
            review["kind"].text == kind && review["candidate_hash"] == hash &&
                sessions.contains { $0["id"] == review["session_id"] && $0["role_generation_id"] == review["role_generation_id"] }
        }
    }

    var controls: [J] { matching("controls") }
    var recoveries: [J] { matching("recovery").filter { $0["state"] == "attention_required" } }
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
    var providerHeld: Bool {
        sessions.contains { session in
            let pause = session["failure_stop_pause"]
            return (!pause.isNull && pause["state"] != "finished") || session["provider_failure_holds"].items.contains {
                $0["task_id"] == task["id"] && $0["attempt_id"] == attempt["id"]
            }
        }
    }
    var managerSettings: [J] {
        task["role_settings"].items.filter { $0["role"] == "manager" }
            .sorted { ($0["revision"].number ?? -1) > ($1["revision"].number ?? -1) }
    }
    var effectiveManager: J { managerSettings.first { $0["effective_generation_id"].filled } ?? .null }
    var manager: J {
        let generation = effectiveManager["effective_generation_id"]
        guard generation.filled else { return .null }
        return sessions.first { $0["role"] == "manager" && $0["role_generation_id"] == generation } ?? .null
    }
    var runningManager: Bool {
        let current = manager
        return live && !single && current["id"].filled && current["status"] == "running" &&
            current["generation_status"] == "running" && current["has_newer_generation"].no
    }
    var canGuideManager: Bool {
        runningManager && !state["attention"].items.contains {
            $0["action"]["kind"] == "answer_question" && $0["target"]["attempt_id"] == attempt["id"]
        }
    }
    var snapshot: J {
        let id = single ? run["result"]["snapshot_id"] : attempt["accepted_snapshot_id"]
        let records = task["snapshots"].items.filter { $0["attempt_id"] == attempt["id"] }
        if id.filled { return records.first { $0["id"] == id } ?? .null }
        return records.last { $0["kind"] == "candidate" && $0["manifest_hash"] == attempt["candidate_hash"] } ?? .null
    }
    var exactSnapshot: Bool {
        let saved = snapshot
        return !saved.id.isEmpty && saved["complete"].yes && attempt["candidate_hash"].digest &&
            saved["manifest_hash"] == attempt["candidate_hash"]
    }
    var targetMatches: Bool {
        guard !target.isNull else { return true }
        guard target["task_id"] == task["id"], target["project_id"] == project["id"],
              !attempt.id.isEmpty, target["attempt_id"] == attempt["id"],
              state["attention"].items.contains(where: { $0["target"] == target }) else { return false }
        switch target["kind"].text {
        case "attempt":
            return target["phase"] == attempt["phase"] && target["plan_hash"] == attempt["plan_hash"] &&
                target["candidate_hash"] == attempt["candidate_hash"]
        case "recovery_record":
            return target["recovery_id"].filled && recoveries.contains { $0["id"] == target["recovery_id"] }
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
        if (retired || failedProbe) && !["pause_now", "pause_after_role", "cancel"].contains(name) { return false }
        if providerHeld && ["continue", "run_next", "retry"].contains(name) { return false }
        return true
    }

    func offered(_ action: J) -> Bool {
        guard !terminal, action["enabled"].flag, action["owner"] == "human" else { return false }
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
        case "check_run": return result["candidate_hash"] == request["expected_candidate_hash"]
        case "restart_resume":
            guard let session = request["session_ids"].items.first else { return false }
            return restartStatus(result, session: session) != nil
        case "approve_plan": return taskResult && advanced && state == "plan_approved"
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
        case "extend_review_budget": return taskResult && advanced && state == "review_budget_extended"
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
        case "verify_main_checkout":
            let actor: J = single ? "single_agent" : request["role"]
            return taskResult && state == "main_verification_requested" && result["version"] == version &&
                detail["actor"] == actor && detail["authorization"] == task["workflow"]["checkout_scope"]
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
                success: (() -> Void)? = nil) {
        let permitted = page == .decisions || (page == .sessions && request["kind"] == "guidance") ||
            (page == .inbox && ["human_review", "accept_result", "request_rework"].contains(request["kind"].text))
        guard permitted, current, targetMatches, !task.id.isEmpty, !project.id.isEmpty, project["id"] == task["project_id"],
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
        if request["kind"] != "add_task_comment" { detail += "\n\n\(workspace)" }
        detail += "\nTask \(task.id) · version \(version.digits)"
        if !attempt.id.isEmpty { detail += "\nAttempt \(attempt.id) · \(attempt["phase"].words)" }
        if attempt["plan_hash"].filled { detail += "\nPlan \(attempt["plan_hash"].text)" }
        if attempt["candidate_hash"].filled { detail += "\nCandidate \(attempt["candidate_hash"].text)" }
        model.submit(path, body: payload, confirm: title, detail: detail, validate: { reply in
            matchesOutcome(reply["result"], for: request)
        }) { reply in
            let result = reply["result"]
            if result["state"] == "knowledge_hold" {
                model.showError("The next attempt is on hold. Review the task’s knowledge in Automation before continuing.")
                return
            }
            if request["kind"] == "resume_run" {
                model.showError("Resume reserved. Open Sessions to check whether the agent started.")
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
}

@MainActor
struct DecisionsView: View {
    @ObservedObject var model: DesktopModel
    @State private var search = ""

    var body: some View {
        let context = DecisionContext(model)
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                TextField("Find a task by title or ID", text: $search)
                    .textFieldStyle(.roundedBorder).accessibilityLabel("Find a task")
                if !search.isEmpty { Button("Clear") { search = "" } }
                Button("Refresh") { model.refresh() }.disabled(model.refreshing)
            }.padding(.horizontal, 16).padding(.top, 12)
            if context.task.isNull || (!search.trimmed.isEmpty && context.target["kind"] == "recovery_record") {
                taskList
            } else if !context.targetMatches || context.task["project_id"] != context.project["id"] {
                Text("This item has changed. Refresh and select it again.").padding()
            } else if context.target["kind"] == "recovery_record" {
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
        .onChange(of: model.taskID) { _ in search = "" }
        .onChange(of: model.target) { _ in search = "" }
    }

    private var taskList: some View {
        let tasks = model.state["tasks"].items.filter { task in
            (model.projectID.isEmpty || task["project_id"].text == model.projectID) &&
                (search.trimmed.isEmpty || task["title"].text.localizedCaseInsensitiveContains(search.trimmed) ||
                    task.id.localizedCaseInsensitiveContains(search.trimmed))
        }
        return VStack(alignment: .leading) {
            Text(tasks.isEmpty ? "No matching tasks. Check the project filter or open Tickets." : "Select a task to review its decisions.")
                .padding(.horizontal, 16)
            List(tasks, id: \.id) { task in
                Button {
                    guard !model.ticketHasEdits, model.state["tasks"].items.contains(task) else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    model.taskID = task.id
                    search = ""
                } label: {
                    VStack(alignment: .leading) {
                        Text(verbatim: task["title"].text).font(.headline)
                        Text(verbatim: task["lifecycle"].words + " · " + task.id).foregroundColor(.secondary)
                    }
                }.buttonStyle(.plain)
            }
        }
    }

    private func recoveryLink(_ context: DecisionContext) -> some View {
        let target = context.target
        let item = context.state["attention"].items.first { $0["target"] == target } ?? .null
        return ScrollView {
            panel("Recovery required") {
                prose(context.task["title"].text).font(.title3)
                prose(item["reason"].text)
                facts("Attempt \(context.attempt.id)\nRecovery record \(target["recovery_id"].text)")
                Text("In Diagnostics, match this record and attempt before deciding how to recover.")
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
    private var sections: [String] {
        context.reviewingResult
            ? ["Decision", "Checks", "Saved files", "Controls", "Reports", "Comments"]
            : ["Controls", "Decision", "Checks", "Saved files", "Reports", "Comments"]
    }

    var body: some View {
        ScrollViewReader { scroll in
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text(verbatim: task["title"].text).font(.title2.bold()).lineLimit(2)
                    Spacer()
                    if !context.single && attempt["plan"].filled {
                        Button("Open full plan") {
                            openedPlan = OpenPlan(key: context.key, attempt: attempt)
                        }
                    }
                    Menu("Go to") {
                        ForEach(sections, id: \.self) { name in
                            Button(name) { scroll.scrollTo(name, anchor: .top) }
                        }
                    }.fixedSize()
                    Button("History") { context.model.navigate(.history) }
                }.padding(.horizontal, 16)
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        status
                        if !context.reviewingResult { controls.id("Controls") }
                        decisions.id("Decision")
                        checks.id("Checks")
                        Group { CandidateFiles(context: context).id(context.snapshot.id) }.id("Saved files")
                        if context.reviewingResult { controls.id("Controls") }
                        reportList.id("Reports")
                        TaskComments(context: context).id("Comments")
                    }
                    .padding(.horizontal, 16).padding(.bottom, 20)
                }
            }
        }
        .sheet(item: $openedPlan) { plan in
            PlanReader(model: context.model, key: plan.key, original: plan.attempt)
        }
        .task(id: [context.state["revision"].text, attempt["content_revision"].text, String(reload)]) {
            guard !attempt.id.isEmpty, reports.isNull else { return }
            await readContent()
        }
    }

    private var controls: some View {
        VStack(alignment: .leading, spacing: 16) {
            TaskControls(context: context)
            if !attempt.id.isEmpty {
                questions
                if !context.single {
                    GuidancePanel(context: context)
                    if instructionConflict { InstructionReview(context: context) }
                }
            }
        }
    }

    private var status: some View {
        let progress = task["progress"]
        let family = context.single ? "Single agent" : "TRIP"
        let status = context.reviewingResult ? [family, "Ready for your review"]
            : [family, task["lifecycle"].words, attempt["phase"].words, attempt["status"].words]
        return VStack(alignment: .leading, spacing: 7) {
            prose(status.filter { !$0.isEmpty }.joined(separator: " · ")).font(.headline)
            if context.terminal {
                Text("This task is read-only. You can still add a note.")
            } else if context.reviewingResult && progress["waiting_reason"].filled {
                DisclosureGroup("Run details") { prose(progress["waiting_reason"].text) }
            } else if progress["waiting_reason"].filled {
                prose(progress["waiting_reason"].text)
                let responsible = [progress["responsible"].words, progress["responsible_role"].words]
                    .filter { !$0.isEmpty }.joined(separator: " ")
                facts("Waiting on \(responsible) · \(progress["activity"].words)")
            }
            if context.retired { Text("This preset is retired. Its recorded work remains available for review.") }
            if task["permission_waiting"].flag {
                Button("Review agent permissions in Sessions") { openPermissions() }
            }
            DisclosureGroup("Task and acceptance criteria") {
                VStack(alignment: .leading, spacing: 6) {
                    prose(task["description"].text)
                    rows(task["acceptance_criteria"].items) { prose("• " + $0.text) }
                    prose(context.workspace)
                    facts("Task \(task.id) · version \(context.version.digits)\nAttempt \(attempt.id.isEmpty ? "not started" : attempt.id)")
                    if attempt["parent_attempt_id"].filled { facts("Rework of \(attempt["parent_attempt_id"].text)") }
                    if attempt["human_acceptance_at"].filled { facts("Accepted \(attempt["human_acceptance_at"].localTime)") }
                }
            }
            if context.model.pending != nil {
                Text("Review the unconfirmed request above before submitting another decision.").foregroundColor(.orange)
            }
        }
    }

    private func openPermissions() {
        guard context.current, context.targetMatches else {
            context.model.showError(DesktopError.stale.localizedDescription)
            return
        }
        let taskID: J = task["id"]
        let projectID: J = context.project["id"]
        let attemptID: J = attempt["id"]
        var targets: [J] = []
        for item in context.state["attention"].items {
            let target: J = item["target"]
            guard target["kind"] == "permission_request" else { continue }
            guard target["task_id"] == taskID, target["project_id"] == projectID else { continue }
            guard target["attempt_id"] == attemptID else { continue }
            targets.append(target)
        }
        if targets.count == 1, let target = targets.first {
            context.model.navigate(.sessions, target: target)
        } else {
            context.model.navigate(.sessions)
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
            TripDecisions(context: context)
                .id([context.phase, attempt["plan_hash"].text, attempt["candidate_hash"].text, context.version.digits])
        } else {
            Text("Plan and result decisions appear after work starts.")
        }
    }

    private var checks: some View {
        panel("Selected checks") {
            if context.single {
                SingleChecks(context: context)
            } else {
                TripChecks(context: context)
            }
            let runs = context.matching("checks")
            if !runs.isEmpty {
                DisclosureGroup("Recent check runs for this attempt (\(runs.count))") {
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
            let page = try await context.model.read("/api/tasks/\(desktopSegment(task.id))/content")
            guard !Task.isCancelled else { return }
            guard context.current, page["task_id"] == task["id"], page["attempt_id"] == attempt["id"],
                  page["content_revision"] == attempt["content_revision"] else { throw DesktopError.stale }
            guard page["records"].items.allSatisfy(validReport), validInput(page["current_input"], attempt: attempt)
            else { throw DesktopError.invalid }
            content = page
        } catch {
            if !Task.isCancelled { readError = error is CancellationError ? DesktopError.stale.localizedDescription : error.localizedDescription }
        }
    }

    private var questionTarget: J {
        context.state["attention"].items.first {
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
            (task["attention"] == "needs_input" && !context.decidingResult)) {
            panel("Current request") {
                if reports.isNull {
                    loadingReports
                } else if source["state"] == "available" {
                    let report = source["report"]
                    prose("\(source["role"].words) · \(source["kind"].words) · \(report["created_at"].localTime)").font(.headline)
                    prose(report["summary"].text)
                    facts("Report \(report.id) · generation \(source["role_generation_id"].text)")
                    if context.single {
                        Text("Use Resume agent below to send an answer when the service offers it.")
                    } else if source["kind"] == "question" && !target.isNull {
                        let manager = context.manager
                        if context.runningManager && manager["id"] == target["session_id"] &&
                            manager["role_generation_id"] == target["role_generation_id"] &&
                            (source["role"] != "manager" || source["role_generation_id"] == manager["role_generation_id"]) {
                            ManagerMessage(context: context, session: manager, question: report.id)
                                .id([report.id, manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
                        } else {
                            Text("The manager for this question is no longer available. Refresh to check the current session.")
                        }
                    } else {
                        Text("No reply is available for this hold. Review the blocker and use an offered control after resolving it.")
                    }
                } else if source["state"] == "unavailable" {
                    Text("The exact report for this request is unavailable. Refresh or inspect History.")
                    facts("Reason · \(source["unavailable_reason"].words) · report \(source["result_id"].text)")
                } else {
                    Text("No agent question is linked to this wait. Check the task controls and selected checks.")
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
        panel("Agent reports and feedback") {
            if attempt.id.isEmpty {
                Text("Work has not started.")
            } else if reports.isNull {
                loadingReports
            } else {
                if reports["truncated"].flag { Text("Only the most recent reports are available here. Open History for earlier work.") }
                if reports["records"].items.isEmpty { Text("No reports are recorded for this attempt.") }
                rows(Array(reports["records"].items.reversed())) { record in
                    let title = record["kind"] == "rework_request" ? "Your rework request" :
                        record["role"].words + " · " + record["outcome"].words
                    DisclosureGroup(title + " · " + record["created_at"].localTime) {
                        VStack(alignment: .leading, spacing: 6) {
                            if !record["superseded_by_native_turn"].isNull {
                                prose("A later turn superseded this report at \(record["superseded_by_native_turn"]["superseded_at"].localTime).")
                            }
                            prose(record["summary"].text)
                            if record["plan"].filled && record["plan"] != record["summary"] {
                                DisclosureGroup("Plan in this report") { prose(record["plan"].text) }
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
                Text("Full plan · Read only").font(.title2.bold())
                Spacer()
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if samePlan {
                prose(current.task["title"].text).font(.headline)
                if original["phase"] != attempt["phase"] || current.terminal {
                    Text("The earlier decision has ended. This plan is shown for context.")
                } else {
                    Text("Reading this plan grants no approval. Close it to review the available decisions.")
                }
                facts("Plan \(attempt["plan_hash"].text)\nAttempt \(attempt.id) · content \(attempt["content_revision"].text)")
                ScrollView { prose(attempt["plan"].text).padding(8) }
            } else {
                Text("The task or plan changed. The earlier text has been withdrawn.")
                if sameTask && attempt["plan"].filled {
                    Button("Show the current plan") { original = attempt }
                }
            }
        }.padding(20).frame(minWidth: 620, idealWidth: 740, minHeight: 420, idealHeight: 610)
    }
}

@MainActor
private struct TaskControls: View {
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
        panel("Task controls") {
            if context.decisions.isEmpty && !context.terminal {
                Text("No current control policy is available. Refresh before continuing.")
            }
            if let blocker = context.decision.fields["primary_blocker"], blocker["message"].filled,
               blocker["message"] != task["progress"]["waiting_reason"] || context.terminal {
                prose(blocker["message"].text)
                let owner = blocker["owner"] == "human" ? "you" : blocker["owner"].words
                facts("Waiting on \(owner) · \(blocker["state"].words)")
            }
            if context.providerHeld {
                Text("Continuation is on hold. Review the failed agent and its stop status in Sessions.")
                Button("Open Sessions") { context.model.navigate(.sessions) }
            }
            if !context.terminal {
                ordinary
                if !context.single && context.live { managerControls }
                continuations
                if !context.recoveries.isEmpty || !restart.isEmpty {
                    recovery
                }
            }
            if !context.controls.isEmpty {
                DisclosureGroup("Control requests (\(context.controls.count))") {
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
                DisclosureGroup("Requirements and blockers") {
                    rows(context.decisions) { decision in
                        Divider()
                        prose("\(decision["disposition"].words) · \(decision["ownership"]["owner"].words)")
                        facts(decision["reason_code"].words)
                        rows(decision["prerequisites"].items) { item in
                            let reason = item["message"].filled ? item["message"].text : item["code"].words
                            prose("\(item["state"].words) · \(item["owner"].words) · \(reason)")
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
        if task["lifecycle"] == "backlog" {
            Button("Open Tickets to queue this task") { context.model.navigate(.tickets) }
        } else {
            let pending = verification
            let specialPause = pending["state"] == "awaiting_native_evidence"
            let fresh = context.actions.contains { $0["kind"] == "continue_fresh_dispatch" || $0["kind"] == "fresh_accounted_retry" }
            HStack {
                if context.allows("continue") && pending.isNull && !fresh {
                    Button("Continue") { context.control("continue", "Continue", "Release automatic work on this task.") }
                }
                if context.allows("run_next") && pending.isNull {
                    let prepare = task["lifecycle"] == "ready"
                    let title = prepare ? "Prepare task" : "Run next"
                    Button(title) {
                        context.control("run_next", title, prepare ? "Prepare the workspace and pause before agent work." : "Run one step and pause again.")
                    }
                }
                if context.allows("pause_after_role") {
                    Button("Pause after this step") {
                        context.control("pause_after_role", "Pause after this step", "Let this step finish before pausing the task.")
                    }
                }
                if context.allows("pause_now") && !specialPause {
                    Button("Pause now") {
                        context.control("pause_now", "Pause now", "Ask all task work to stop. Check the recorded stops before resuming.")
                    }
                }
                if context.allows("retry") {
                    Button("Retry") { context.control("retry", "Retry", "Request another attempt at the blocked work. This can use provider quota.") }
                }
                if context.allows("cancel") || (context.single && context.live && context.run["attempt_id"] == attempt["id"] &&
                    context.run["available_actions"].includes("cancel")) {
                    Button("Cancel task", role: .destructive) {
                        context.control("cancel", "Cancel task", "Request a stop for all work on this task and keep the history.")
                    }
                }
            }
            if !pending.isNull {
                prose("Main checkout verification · \(pending["state"].words)")
                if specialPause && context.allows("pause_now") && !pending.id.isEmpty {
                    Button("Stop verification and keep task paused") {
                        context.control("pause_now", "Stop verification", "Stop verification \(pending.id) without granting proof.",
                                        payload: ["verification_control_id": pending["id"]])
                    }
                }
            }
            if context.main && !context.retired && !context.failedProbe && ["ready", "in_progress"].contains(task["lifecycle"].text) {
                CheckoutVerification(context: context, pending: pending)
            }
        }
    }

    private func profile(_ setting: J) -> String {
        let config = setting["config"]
        return "\(config["provider"].text) · \(config["model"].text) · \(config["effort"].text) · revision \(setting["revision"].digits)"
    }

    @ViewBuilder private var managerControls: some View {
        let active = context.effectiveManager
        let requested = context.managerSettings.first ?? .null
        let session = context.manager
        let hold = context.controls.first {
            ["manager_stop", "manager_change"].contains($0["kind"].text) &&
                !["cancelled", "finished", "superseded", "rejected"].contains($0["state"].text)
        } ?? .null
        let pending = !active.isNull && !requested.isNull && requested["revision"] != active["revision"]
        let replaceable = hold.isNull || hold["state"] == "failed"
        let stopped = hold["kind"] == "manager_stop" && hold["payload"]["quiescent"].flag
        let failedSwitch = context.matching("switches").contains {
            $0["role"] == "manager" && $0["old_generation_id"] == session["role_generation_id"] && $0["state"] == "recovery_required"
        }
        if !active.isNull || !hold.isNull || pending {
            Divider()
            Text("Manager").font(.headline)
            if !active.isNull { prose("Effective · " + profile(active)) }
            if pending { prose("Requested · " + profile(requested)) }
            if !session.isNull { facts("Session \(session.id) · \(session["status"].words)") }
            if session["launch"]["executable_version"].filled {
                facts("Manager session CLI · " + session["launch"]["executable_version"].text)
            }
            if !hold.isNull {
                prose("\(hold["kind"].words) · \(hold["state"].words)")
                if hold["payload"]["next_action"].filled { prose(hold["payload"]["next_action"].text) }
            }
            if task["lifecycle"] == "awaiting_review" {
                Text("A new manager setting applies to future work only.")
            } else if !session.isNull && session["has_newer_generation"].no {
                let settled = (session["status"] == "running" && session["generation_status"] == "running") ||
                    (session["status"] == "exited" && session["generation_status"] == "exited" && session["process_group_quiescent"].yes)
                let managerDetail = "Session \(session.id) · generation \(session["role_generation_id"].text)"
                if replaceable && ["running", "launch_reserved"].contains(session["status"].text) {
                    Button("Stop manager") {
                        context.control("stop_manager", "Stop manager", "Hold new dispatch and request a manager stop. Other workers keep running.\n" + managerDetail)
                    }
                }
                if hold["kind"] == "manager_stop" && hold["state"] == "held" && hold["payload"]["manager_session_id"] == session["id"] {
                    Button("Continue manager") {
                        context.control("continue_manager", "Continue manager", "Release only this manager hold. Check Sessions for actual progress.\n" + managerDetail)
                    }
                }
                if pending && requested["revision"].number != nil && (replaceable || stopped) &&
                    (settled || (failedSwitch && session["generation_status"] == "stopping")) {
                    let payload: J = ["settings_revision": requested["revision"]]
                    let detail = managerDetail + "\nRequested manager · " + profile(requested)
                    HStack {
                        if !failedSwitch || stopped {
                            Button("Change manager at safe boundary") {
                                preflightTripProbe(requested["config"], model: context.model) {
                                    context.control("change_manager_safe_boundary", "Change manager at safe boundary",
                                                    "Wait for a verified boundary before replacing the manager. The new session can use provider quota.\n" + detail, payload: payload)
                                }
                            }
                        }
                        Button("Interrupt and change manager", role: .destructive) {
                            preflightTripProbe(requested["config"], model: context.model) {
                                context.control("change_manager_interrupt", "Interrupt and change manager",
                                                "Interrupt this turn and replace the manager after verified exit. The new session can use provider quota.\n" + detail, payload: payload)
                            }
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder private var continuations: some View {
        rows(context.actions) { action in
            let binding = action["binding"]
            Divider()
            prose("\(action["kind"].words.capitalized) · \(action["owner"].words)").font(.headline)
            prose(action["reason"].text)
            if binding["session_id"].filled { facts("\(binding["role"].words) · session \(binding["session_id"].text)") }
            if action["waiting_for"].filled { prose("Waiting for " + action["waiting_for"].text) }
            if action["deadline_at"].filled { facts("Deadline " + action["deadline_at"].localTime) }
            if action["accounting_note"].filled { prose(action["accounting_note"].text) }
            if action["kind"] == "replace_stale_authority" && context.matches(binding) && !context.terminal {
                if context.single {
                    Button("Review writer in Providers") { context.model.navigate(.providers) }
                } else {
                    Text("Open Workflow in Tickets and show role preparation. Verify the affected role and activate its override if requested. A new session needs separate approval.")
                    Button("Review role in Tickets") { context.model.navigate(.tickets) }
                }
            } else if context.offered(action) {
                continuation(action, binding)
            } else if !action["enabled"].flag {
                Text("This action is currently unavailable.").foregroundColor(.secondary)
            } else if !context.matches(binding) {
                Text("The request no longer matches this task. Refresh to see the current decision.").foregroundColor(.orange)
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
            context.model.showError("The retained CLI profile is unavailable. Refresh and review restart options in Diagnostics.")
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
                                      "Request this session only. Admission may be queued.\n" + detail)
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
                    preflightTripProbe(session["launch"], model: context.model) {
                        context.control("continue", "Start a fresh session", "Use one of the remaining paid calls or reviews. The earlier session stays in history.\n" + detail,
                                        payload: ["resume_rejection": binding])
                    }
                }
            }
        case ("authorization_required", "extend_review_budget"):
            if exact && binding["review_request_id"].filled && !context.single {
                budgetButton(binding, session)
            }
        case ("retry_graceful_stop", "retry_graceful_stop"), ("force_stop_exact_process", "force_stop_exact_process"):
            if exact && !binding["process_identity"].fields.isEmpty && binding["process_identity"] == session["process_identity"] &&
                context.recoveries.contains(where: { $0["id"] == binding["recovery_id"] && $0["session_id"] == session["id"] }) {
                let force = action["kind"] == "force_stop_exact_process"
                let title = force ? "Force stop this process" : "Ask it to stop again"
                Button(title, role: force ? .destructive : nil) {
                    context.submit(title, ["kind": action["kind"], "task_id": task["id"], "expected_version": context.version,
                        "session_id": session["id"], "role_generation_id": session["role_generation_id"],
                        "transcript_epoch": session["transcript_epoch"], "process_identity": binding["process_identity"]],
                        (force ? "Force stopping can interrupt writes.\n" : "") + detail + "\n" + evidenceLines(binding["process_identity"]))
                }
            }
        case ("recover_workspace_reservation", "recover_workspace_reservation"):
            if binding["workspace_id"].filled && context.recoveries.contains(where: {
                $0["id"] == binding["recovery_id"] && $0["actionable"].yes && $0["detail"]["workspace_id"] == binding["workspace_id"]
            }) {
                workspaceActions(binding)
            }
        case ("start_managed_legacy_attempt", "normalize_legacy_task"):
            if attempt.isNull && binding["expected_task_version"] == context.version && !context.retired {
                Button("Start a fresh managed attempt") {
                    context.submit("Start a fresh managed attempt", ["kind": "normalize_legacy_task", "task_id": task["id"],
                        "expected_version": context.version], "Prepare this imported task for the normal queue checks. This does not launch an agent.")
                }
            }
        case ("prepare_corrected_runtime", _), ("recover_setup_apply", _), ("exact_resume", "runtime_probe_resume"):
            Button("Review verification in Projects") { context.model.navigate(.projects) }
        case ("refresh_and_reconcile", _):
            Button("Refresh task state") { context.model.refresh() }
        default: EmptyView()
        }
    }

    @ViewBuilder private func budgetButton(_ binding: J, _ session: J) -> some View {
        let kind = binding["review_kind"]
        let review = task["reviews"].items.first { $0["id"] == binding["review_request_id"] } ?? .null
        let budget = task["review_budgets"].items.first { $0["attempt_id"] == attempt["id"] && $0["kind"] == kind } ?? .null
        if review["kind"] == kind &&
            review["session_id"] == session["id"] && review["role_generation_id"] == session["role_generation_id"] &&
            review["delivery_state"] == "delivered" && review["settings_revision"] == binding["config_revision"] &&
            binding["config_revision"] == session["config_revision"] && binding["resume_count"] == session["resume_count"] &&
            review["candidate_hash"] == (kind == "plan" ? attempt["plan_hash"] : attempt["candidate_hash"]) {
            ReviewExtension(context: context, budget: budget, previous: review.id)
        }
    }

    private func workspaceActions(_ binding: J) -> some View {
        HStack {
            ForEach(["retry", "cancel"], id: \.self) { action in
                let title = action == "retry" ? "Inspect and retry workspace reservation" : "Verify and cancel reservation"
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
                facts("Record \(record.id) · attempt \(attempt.id)")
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
private struct CheckoutVerification: View {
    let context: DecisionContext
    let pending: J
    @State private var role = "implementer"
    @State private var notice = ""
    @State private var inspecting = false

    private var workflow: J { context.task["workflow"] }
    private var scope: J { workflow["checkout_scope"] }
    private var actorName: String { context.single ? "single_agent" : role }
    private var setting: J {
        if context.single {
            let selected = workflow["selected_profile_revision"]
            return selected["id"].filled && selected["id"] == workflow["profile_revision_id"] ? selected : .null
        }
        let current = context.task["role_settings"].items.filter { $0["role"].text == role }
            .max { ($0["revision"].number ?? -1) < ($1["revision"].number ?? -1) }
        return current?["config"] ?? .null
    }
    private var authorized: Bool {
        workflow["checkout_authorized"].flag && scope["workspace_mode"] == "main_checkout" &&
            scope["task_id"] == context.task["id"] && scope["project_id"] == context.project["id"] &&
            scope["selection_revision"] == workflow["selection_revision"] && scope["checkout_root"].filled &&
            scope["repository_identity"].filled && scope["repository_identity"] == context.project["repository_identity"] &&
            scope["scope_hash"].digest
    }
    private var occupied: Bool {
        context.sessions.contains {
            (context.single && $0["role"] == "single_agent") ||
                ($0["status"] != "launch_failed" && !($0["status"] == "exited" && $0["process_group_quiescent"].yes))
        } || context.matching("checks").contains { $0.checkInProgress }
    }
    private var actorDetail: String {
        "\(actorName.replacingOccurrences(of: "_", with: " ")) · \(setting["provider"].text) · \(setting["model"].text) · \(setting["effort"].text)"
    }
    private var effect: String {
        if context.single { return "Request the installed provider’s native permission diagnostic in this checkout." }
        return "Request a challenge read and authenticated report. Retained roles must recall the challenge. The implementer also writes a verification file."
    }

    var body: some View {
        DisclosureGroup("Verify Main checkout access") {
            VStack(alignment: .leading, spacing: 7) {
                if !context.single {
                    Picker("Role to verify", selection: $role) {
                        ForEach(["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"], id: \.self) {
                            Text(verbatim: $0.replacingOccurrences(of: "_", with: " ").capitalized).tag($0)
                        }
                    }.disabled(!pending.isNull || inspecting).onChange(of: role) { _ in notice = "" }
                }
                if !notice.isEmpty { prose(notice) }
                if !pending.isNull {
                    facts("Verification \(pending.id) · \(pending["payload"]["actor"].words) · \(pending["state"].words)")
                    if pending["state"] == "awaiting_native_evidence" {
                        Text("The operator must publish the recorded evidence. A completed conversation alone does not verify access.")
                    }
                } else if !authorized {
                    prose(workflow["checkout_authorization_reason"].filled ? workflow["checkout_authorization_reason"].text :
                            "Current Main checkout authorization is required before verifying access.")
                    Button("Review checkout authorization in Tickets") { context.model.navigate(.tickets) }
                } else if occupied {
                    Text("Check the current writer, running checks and stopped processes before requesting verification.")
                    Button("Review sessions") { context.model.navigate(.sessions) }
                } else if !setting["provider"].filled || !setting["model"].filled || !setting["effort"].filled {
                    Text("Refresh to load the exact selected provider, model and effort.")
                } else {
                    prose(actorDetail)
                    facts(scope["checkout_root"].text + "\nScope " + scope["scope_hash"].text)
                    prose(effect)
                    Button(inspecting ? "Checking CLI…" : "Request access verification") { inspecting = true }
                        .disabled(inspecting)
                        .task(id: inspecting) {
                            guard inspecting else { return }
                            defer { inspecting = false }
                            let selected = actorName
                            let profile: J = ["provider": setting["provider"], "model": setting["model"], "effort": setting["effort"]]
                            do {
                                let (installation, check) = try await inspectSelection(profile, model: context.model)
                                guard context.current, selected == actorName else { throw DesktopError.stale }
                                if let issue = try mainCheckoutIssue(installation, check: check, single: context.single) {
                                    notice = "Main checkout verification unavailable. " + issue
                                    return
                                }
                                verify()
                            } catch {
                                guard !Task.isCancelled else { return }
                                notice = "Could not verify CLI compatibility. " + error.localizedDescription
                            }
                        }
                }
            }
        }
    }

    private func verify() {
        var request: J = ["kind": "verify_main_checkout", "task_id": context.task["id"], "expected_version": context.version]
        if !context.single { request["role"] = .string(role) }
        let detail = "\(actorDetail)\n\(effect) This can use provider quota and grants no permission to start ordinary work.\nScope \(scope["scope_hash"].text)"
        context.submit("Request access verification", request, detail, route: .workflow) {
            notice = "Verification requested. Review the recorded evidence before continuing."
        }
    }
}

@MainActor
private struct ReviewExtension: View {
    let context: DecisionContext
    let budget: J
    let previous: String

    var body: some View {
        let kind = budget["kind"]
        if context.live && !context.single && ["plan", "code"].contains(kind.text) &&
            ["running", "held", "needs_input"].contains(context.attempt["status"].text) &&
            ["in_progress", "validation", "awaiting_review"].contains(context.task["lifecycle"].text) &&
            budget["attempt_id"] == context.attempt["id"] && budget["remaining"] == 0 &&
            (budget["spent"].number ?? 5) < 5 && context.attempt["final_repair_round"] == 0 {
            let title = "Allow one more \(kind.text) review"
            let prior = previous.isEmpty ? "" : "\nPrevious request \(previous)"
            Button(title) {
                context.submit(title, ["kind": "extend_review_budget", "task_id": context.task["id"],
                    "attempt_id": context.attempt["id"], "expected_version": context.version, "review_kind": kind, "additional": 1],
                    "Allow one additional paid review. This does not launch it.\nSpent \(budget["spent"].digits) of 5\(prior)")
            }
        }
    }
}

@MainActor
struct InboxReviewBar: View {
    let context: DecisionContext

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if context.single && context.boundResult && context.live && !context.retired &&
                context.run["probe_admission_id"].isNull && context.run["guidance_changes"] == .array([]) &&
                context.offersRun("accept_result") {
                SingleRun(context: context)
            } else if !context.single && context.live && context.phase == "awaiting_human_review" &&
                        !context.actions.contains(where: { $0["kind"] == "migrate_attempt" }) {
                TripDecisions(context: context)
            } else {
                HStack {
                    if context.single && context.run["probe_admission_id"].filled {
                        Text("Profile checks have no result to accept.")
                        Spacer()
                        Button("Review profile") { context.model.navigate(.providers) }
                    } else if context.terminal {
                        Text("This ticket is read-only.")
                        Spacer()
                        Button("Open History") { context.model.navigate(.history) }
                    } else if context.attempt.id.isEmpty && context.task.needsTripSetup(in: context.project) {
                        Text("Finish project setup before queuing this draft.")
                        Spacer()
                        Button("Open project setup") { context.model.navigate(.projects) }
                    } else if context.attempt.id.isEmpty {
                        if context.task["lifecycle"] == "ready" {
                            Text(context.project["queue_paused"].flag
                                 ? "Queued. Automatic start is off for this project."
                                 : "Queued. Eligible tickets can start automatically.")
                        } else {
                            Text("Review the draft and check what’s needed to queue it.")
                        }
                        Spacer()
                        Button("Open Tickets") { context.model.navigate(.tickets) }
                    } else {
                        Text(verbatim: nextStep)
                        Spacer()
                        Button("Review in Decisions") { context.model.navigate(.decisions) }
                    }
                }
            }
        }
        .id(context.key + [context.phase, context.version.digits, context.attempt["candidate_hash"].text,
                           context.run["result"].id, context.run["guidance_change_hash"].text])
        .font(.callout)
    }

    private var nextStep: String {
        switch context.phase {
        case "awaiting_plan_approval": return "Review the complete plan before approval."
        case "awaiting_implementation_authorization": return "Review the approved file scope."
        case "checks", "awaiting_checks": return "Review each command and its permissions."
        default:
            if context.single && !context.run["guidance_changes"].items.isEmpty {
                return "Review the instruction file changes before acceptance."
            }
            return "Review reports, controls and approvals."
        }
    }
}

@MainActor
@ViewBuilder
private func reviewDraft(_ context: DecisionContext, _ feedback: String) -> some View {
    if !context.lineNotes.isEmpty, let target = ChangeTarget(context) {
        ReviewNotes(model: context.model, key: target.key)
    }
    if context.feedbackWithNotes(feedback).utf8.count > 16384 {
        Text("Shorten your feedback and comments to 16,384 bytes.").foregroundColor(.orange)
    }
}

@MainActor
private struct TripDecisions: View {
    let context: DecisionContext
    @State private var composing = false
    @State private var feedback = ""
    @State private var carry = false
    @State private var justification = ""

    private var task: J { context.task }
    private var attempt: J { context.attempt }
    private var selected: [J] { context.matching("trip_task_verification") }
    private var lanes: [J] { context.matching("trip_lanes") }
    private var migration: J { context.actions.first { $0["kind"] == "migrate_attempt" } ?? .null }
    private var planMatches: Bool {
        attempt["plan"].filled && attempt["plan_hash"].digest && desktopDigest(attempt["plan"].text) == attempt["plan_hash"].text
    }
    private var required: [J] { selected.filter { $0["required"].flag } }
    private var reviewReady: Bool {
        context.live && task["lifecycle"] == "awaiting_review" && context.phase == "awaiting_human_review" &&
            context.exactSnapshot && attempt["accepted_snapshot_id"] == context.snapshot["id"]
    }

    var body: some View {
        if context.page == .inbox {
            if composing {
                reworkEditor
                HStack {
                    Button("Cancel") { composing = false }
                    reworkButton
                }
            } else {
                HStack {
                    Text(canAccept ? "Acceptance won’t merge changes." : "Check missing evidence in Decisions.")
                        .foregroundColor(.secondary)
                    Spacer()
                    Button(context.lineNotes.isEmpty ? "Request rework…" : "Review comments and request rework…") { composing = true }
                        .disabled(!reviewReady || context.providerHeld)
                    acceptButton.buttonStyle(.borderedProminent)
                }
            }
        } else {
            fullReview
        }
    }

    private var fullReview: some View {
        VStack(alignment: .leading, spacing: 16) {
            if context.live && migration.isNull && context.phase == "awaiting_human_review" { result }
            if context.reviewingResult {
                DisclosureGroup("Plan and review details") {
                    if attempt["plan"].filled { plan }
                    reviews
                    transitions
                }
            } else if attempt["plan"].filled || ["awaiting_plan_approval", "awaiting_implementation_authorization"].contains(context.phase) {
                plan
            }
            if !migration.isNull { migrate }
            if context.live && migration.isNull {
                if context.phase == "checks" && required.isEmpty && attempt["candidate_hash"].digest &&
                    attempt["status"] == "needs_input" && task["attention"] == "needs_input" {
                    missingChecks
                }
                if let action = context.actions.first(where: { $0["kind"] == "authorize_additional_explorer" }) {
                    explorerApproval(action)
                }
                if !context.reviewingResult { transitions }
            }
            if !context.reviewingResult { reviews }
        }
    }

    private var transitions: some View {
        rows(context.controls.filter { $0["kind"] == "transition_proposal" }) { proposal in
            transition(proposal)
        }
    }

    private func approved(_ kind: String, _ hash: J) -> Bool {
        hash.filled && task["reviews"].items.contains {
            $0["kind"].text == kind && $0["candidate_hash"] == hash && $0["delivery_state"] == "finished" && $0["verdict"] == "approved"
        }
    }

    private var plan: some View {
        panel("TRIP plan") {
            if attempt["plan"].filled {
                DisclosureGroup("Read the complete plan here") { prose(attempt["plan"].text) }
                facts("Plan SHA-256 · \(attempt["plan_hash"].text)\nContent revision · \(attempt["content_revision"].text)")
                if !planMatches { Text("The text does not match a verified plan hash. Refresh before deciding.").foregroundColor(.orange) }
            } else {
                Text("The complete plan is missing. Refresh before deciding.").foregroundColor(.orange)
            }
            if !lanes.isEmpty {
                Text("File assignments").font(.headline)
                rows(lanes) { lane in
                    prose("\(lane["lane_key"].text) · \(lane["state"].words) · \(lane["required"].yes ? "required" : "optional")")
                    facts("May edit\n" + evidenceLines(lane["owned_paths"]))
                    if !lane["shared_paths"].items.isEmpty { facts("Shared\n" + evidenceLines(lane["shared_paths"])) }
                    if !lane["protected_paths"].items.isEmpty { facts("Protected\n" + evidenceLines(lane["protected_paths"])) }
                    evidence("Dependencies", lane["dependencies"])
                    evidence("Starting file hashes", lane["source_hashes"])
                    if lane["frozen_seams_hash"].filled { facts("Interface hash \(lane["frozen_seams_hash"].text)") }
                    evidence("Recorded work", lane["receipt"])
                    evidence("Integration request", lane["integration_request"])
                }
            }
            if context.live && migration.isNull {
                if ["awaiting_plan_approval", "awaiting_implementation_authorization"].contains(context.phase) {
                    prose(context.workspace)
                    if required.isEmpty {
                        Text("This plan has no required check. Work will stop at Checks until a new plan selects one.").foregroundColor(.orange)
                    }
                }
                if context.phase == "awaiting_plan_approval" { approvePlan }
                if context.phase == "awaiting_implementation_authorization" { authorizeChanges }
            }
        }
    }

    private func exactPlanAction(_ action: J, _ operation: String) -> Bool {
        let binding = action["binding"]
        return action["operation"].text == operation && context.offered(action) && binding["task_id"] == task["id"] &&
            binding["attempt_id"] == attempt["id"] && binding["expected_task_version"] == context.version &&
            binding["plan_hash"].filled && binding.permits("config_revision_id", attempt["config_revision_id"])
    }

    private var approvePlan: some View {
        let next = context.decision["next_action"]
        let ready = planMatches && ["in_progress", "validation"].contains(task["lifecycle"].text) &&
            ["running", "held", "needs_input"].contains(attempt["status"].text) && approved("plan", attempt["plan_hash"]) &&
            context.matches(context.decision["observed_revision"]) &&
            (next.isNull || exactPlanAction(next, "approve_plan"))
        return VStack(alignment: .leading, spacing: 6) {
            Text("Review the whole plan, its scope and selected checks. File changes require a separate decision.")
            Button("Approve plan") {
                context.submit("Approve plan", ["kind": "approve_plan", "task_id": task["id"], "attempt_id": attempt["id"],
                    "expected_version": context.version, "plan_hash": attempt["plan_hash"]],
                    "Approve the complete reviewed plan. This gives no permission to edit files.")
            }.disabled(!ready)
            if !ready { Text("Approval requires a matching plan, a finished independent approval and a current request.") }
        }
    }

    private var authorizeChanges: some View {
        let action = context.actions.first { $0["kind"] == "authorize_implementation" } ?? .null
        let ready = planMatches && action["binding"]["config_revision_id"].filled &&
            exactPlanAction(action, "authorize_implementation")
        return VStack(alignment: .leading, spacing: 6) {
            Text("The plan is approved. Review its file assignments before allowing implementation.")
            Button("Allow file changes") {
                context.submit("Allow file changes", ["kind": "trip", "action": "authorize_implementation",
                    "task_id": task["id"], "attempt_id": attempt["id"], "expected_task_version": context.version,
                    "plan_hash": action["binding"]["plan_hash"]], "Authorize implementation of this exact plan and its file scope.")
            }.disabled(!ready)
            if !ready { Text("No enabled request matches this task, attempt, version and plan. Refresh to review the current request.") }
        }
    }

    private var migrate: some View {
        let binding = migration["binding"]
        let title = attempt["plan_hash"].isNull ? "Finish workflow migration" : "Move to current workflow"
        let ready = context.live && exactPlanAction(migration, "migrate_attempt") &&
            binding["config_revision_id"].filled && (!attempt["plan"].filled || planMatches)
        return panel("Workflow migration") {
            prose(migration["reason"].text)
            facts("Reviewed plan \(binding["plan_hash"].text)\nConfiguration \(binding["config_revision_id"].text)")
            Button(title) {
                context.submit(title, ["kind": "trip", "action": "migrate_attempt", "task_id": task["id"],
                    "attempt_id": attempt["id"], "expected_task_version": context.version, "reviewed_plan_hash": binding["plan_hash"],
                    "config_revision_id": binding["config_revision_id"]],
                    "Move this attempt to configuration \(binding["config_revision_id"].text).\nReviewed plan \(binding["plan_hash"].text)")
            }.disabled(!ready)
        }
    }

    private func explorerApproval(_ action: J) -> some View {
        let binding = action["binding"]
        let ready = context.offered(action) && action["operation"] == "authorize_additional_explorer" &&
            binding["task_id"] == task["id"] && binding["attempt_id"] == attempt["id"] &&
            binding["expected_task_version"] == context.version && binding["stage"] == "rescue"
        return panel("Additional Explorer call") {
            prose(action["reason"].text)
            entry("Why is one extra rescue call needed?", $justification, limit: 4000)
            Button("Approve one more Explorer call") {
                context.submit("Approve one more Explorer call", ["kind": "trip", "action": "authorize_additional_explorer",
                    "task_id": task["id"], "attempt_id": attempt["id"], "expected_task_version": context.version,
                    "stage": "rescue", "justification": .string(justification.trimmed)],
                    "Allow one additional rescue call.\n\n" + justification.trimmed)
            }.disabled(!ready || justification.trimmed.isEmpty || justification.utf8.count > 4000)
        }
    }

    private var missingChecks: some View {
        panel("Return to planning") {
            Text("The saved candidate has no required check. A linked attempt needs a new plan, review and approval.")
            entry("Which verification is missing?", $feedback, limit: 4096)
            Button("Request rework") {
                context.submit("Request rework", ["kind": "replan_missing_checks", "task_id": task["id"], "attempt_id": attempt["id"],
                    "expected_version": context.version, "candidate_hash": attempt["candidate_hash"], "reason": .string(feedback.trimmed)],
                    "Use this candidate as the starting point for a new plan.\n\n" + feedback.trimmed)
            }.disabled(feedback.trimmed.isEmpty || feedback.utf8.count > 4096 || context.providerHeld)
        }
    }

    private var checksPassed: Bool {
        let runs = context.matching("checks")
        let candidate = attempt["candidate_hash"]
        let busy = runs.contains { $0["candidate_hash"] == candidate && $0.checkInProgress }
        return !busy && !required.isEmpty && required.allSatisfy { selection in
            selection["selected_revision"] == attempt["selected_checks_revision"] && selection["candidate_hash"] == candidate &&
                (passedCheck(selection["latest_run"], candidate) || runs.contains {
                    $0["check_id"] == selection["check_id"] && $0["selected_check_revision"] == selection["selected_revision"] &&
                        passedCheck($0, candidate)
                })
        }
    }

    private var canAccept: Bool {
        // Older review sessions may be outside the service's bounded session list.
        // Keep those cases in the full Decisions workflow for inspection.
        if context.page == .inbox {
            guard let final = context.currentReview("final"), final["verdict"] == "approved",
                  final["delivery_state"] == "finished" else { return false }
        }
        return reviewReady && ["running", "held"].contains(attempt["status"].text) &&
            approved("final", attempt["candidate_hash"]) && checksPassed && attempt["manager_conformance_revision"].number != nil &&
            !lanes.contains { $0["required"].yes && $0["state"] != "yielded" }
    }

    @ViewBuilder private var reworkEditor: some View {
        entry("Rework feedback", $feedback)
        reviewDraft(context, feedback)
        Toggle("Keep plan approval if the task scope and role settings are unchanged", isOn: $carry)
            .disabled(!attempt["plan_hash"].filled)
    }

    private var draft: String { context.feedbackWithNotes(feedback) }

    private var reworkButton: some View {
        Button("Request rework") { humanReview(rework: true) }
            .disabled(!reviewReady || draft.isEmpty || draft.utf8.count > 16384 || context.providerHeld)
    }

    private var acceptButton: some View {
        Button("Accept result") { humanReview(rework: false) }.disabled(!canAccept)
    }

    private var result: some View {
        panel("Review the result") {
            Text("Check the saved files and test results below. Accepting finishes this ticket without merging or publishing changes.")
            DisclosureGroup("Result details") {
                facts("Candidate \(attempt["candidate_hash"].text)\nSnapshot \(attempt["accepted_snapshot_id"].text)\nManager conformance revision \(attempt["manager_conformance_revision"].digits)")
            }
            if !canAccept {
                Text("Acceptance requires the exact saved snapshot, current passing checks, completed work, manager handoff and final approval. Refresh if evidence is missing.")
            }
            reworkEditor
            HStack {
                reworkButton
                acceptButton
            }
            if !draft.isEmpty {
                Text("Only Request rework saves this feedback. Use Add comment to keep a separate note.").font(.callout)
            }
        }
    }

    private func humanReview(rework: Bool) {
        let title = rework ? "Request rework" : "Accept result"
        let effect = rework ? "Start linked rework. " + (carry ? "Keep plan approval if still valid." : "Require new planning.") +
            "\n\n" + draft : "Complete this task. No merge or publication. Rework feedback is not saved."
        context.submit(title, ["kind": "human_review", "task_id": task["id"], "attempt_id": attempt["id"],
            "expected_version": context.version, "decision": rework ? "request_changes" : "accept",
            "feedback": .string(rework ? draft : ""), "carry_plan_approval": .bool(rework && carry)],
            effect + "\nSnapshot \(attempt["accepted_snapshot_id"].text)")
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
        let change = payload["source_phase"].words + " → " + payload["phase"].words
        return panel("Manager proposal") {
            prose(change)
            evidence("Supporting evidence", payload["evidence"])
            if current {
                Button("Apply proposed step") {
                    context.submit("Apply proposed step", ["kind": "apply_transition", "task_id": task["id"],
                        "expected_version": context.version, "proposal_id": proposal["id"]],
                        change + "\nProposal \(proposal.id) · generation \(manager["role_generation_id"].text)")
                }.disabled(!safe)
                if !safe { Text("Wait for the manager to finish its turn.") }
            } else { Text("This proposal does not apply to the current task state.") }
        }
    }

    private var reviews: some View {
        let budgets = task["review_budgets"].items.filter { $0["attempt_id"] == attempt["id"] }
        let history = Array(task["reviews"].items.reversed())
        return panel("TRIP reviews") {
            rows(budgets) { budget in
                prose("\(budget["kind"].words.capitalized) · \(budget["spent"].digits) spent · \(budget["remaining"].digits) left · \(budget["initial_allowance"].digits) initial + \(budget["extension_allowance"].digits) extra")
                if task["attention"] == "needs_review_budget" && attempt["status"] == "needs_input" &&
                    context.phase == budget["kind"].text + "_review" && migration.isNull &&
                    !context.actions.contains(where: { $0["operation"] == "extend_review_budget" }) {
                    ReviewExtension(context: context, budget: budget, previous: "")
                }
            }
            if (attempt["final_repair_round"].number ?? 0) > 0 {
                Text("A final repair uses a separate one-time code recheck. Ordinary review extensions do not renew it.")
            }
            if history.isEmpty { Text("No reviews have been requested.") }
            if !history.isEmpty {
                Text("Review history covers all attempts. Compare the reviewed hash with the current plan or candidate.").font(.callout)
                rows(history) { review in
                    let outcome = review["verdict"].filled ? review["verdict"].words : review["delivery_state"].words
                    DisclosureGroup(review["kind"].words.capitalized + " review · " + outcome) {
                        VStack(alignment: .leading, spacing: 5) {
                            if review["feedback"].filled { prose(review["feedback"].text) }
                            facts("Reviewed hash \(review["candidate_hash"].text)\nRequest \(review.id) · \(review["delivery_state"].words) · \(review["ambiguity_state"].words)\nSession \(review["session_id"].text) · generation \(review["role_generation_id"].text)")
                        }
                    }
                }
            }
            rows(context.matching("trip_explorer")) { item in
                DisclosureGroup("Explorer · \(item["stage"].words) · \(item["activated"].yes ? "activated" : "skipped")") {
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
                Button("Review recovery and replan options in Diagnostics") { context.model.navigate(.diagnostics) }
            }
        }
    }
}

@MainActor
extension DecisionContext {
    var currentRun: Bool { single && !attempt.id.isEmpty && run["attempt_id"] == attempt["id"] }
    var boundResult: Bool {
        let result = run["result"]
        return currentRun && exactSnapshot && !result.id.isEmpty && result["snapshot_id"] == snapshot["id"] &&
            result["candidate_hash"] == attempt["candidate_hash"] && result["selected_check_revision"].number != nil &&
            result["summary"].filled && result["acceptance_rows"].list && result["acceptance_rows"].items.allSatisfy {
                $0["criterion"].filled && ["met", "unmet"].contains($0["status"].text) && $0["evidence"].list
            }
    }
    func offersRun(_ name: String) -> Bool {
        live && currentRun && !retired && !failedProbe && run["available_actions"].includes(name)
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
    let context: DecisionContext
    @State private var composing = false
    @State private var feedback = ""
    @State private var message = ""
    private var run: J { context.run }
    private var result: J { run["result"] }
    private var task: J { context.task }
    private var changes: [J] { run["guidance_changes"].items }
    private var guidanceValid: Bool {
        guard case .array = run["guidance_changes"] else { return false }
        if changes.isEmpty { return run["guidance_change_hash"].isNull }
        return run["guidance_change_hash"].digest && changes.allSatisfy {
            $0["path"].filled && $0["base_revision"].filled && $0["approved_sha256"].digest &&
                $0.fields["candidate_sha256"] != nil && ($0["candidate_sha256"].isNull || $0["candidate_sha256"].digest)
        }
    }

    var body: some View {
        if context.page == .inbox {
            if composing {
                entry("Changes to request", $feedback)
                reviewDraft(context, feedback)
                HStack {
                    Button("Cancel") { composing = false }
                    if context.offersRun("request_rework") && !context.providerHeld { reworkButton }
                }
            } else {
                HStack {
                    Text("Acceptance won’t merge changes.").foregroundColor(.secondary)
                    Spacer()
                    if context.offersRun("request_rework") && !context.providerHeld {
                        Button(context.lineNotes.isEmpty ? "Request changes…" : "Review comments and request changes…") { composing = true }
                    }
                    if context.offersRun("accept_result") {
                        acceptButton.buttonStyle(.borderedProminent)
                    }
                }
            }
        } else {
            fullReview
        }
    }

    private var fullReview: some View {
        panel("Single agent") {
            if run.isNull {
                Text("No run is recorded yet.")
            } else if !context.currentRun {
                Text("This run belongs to another attempt. Refresh before reviewing the result.")
            } else {
                prose(run["stage"].words.capitalized).font(.headline)
                if context.terminal || run["stage_reason"] != context.task["progress"]["waiting_reason"] {
                    prose(run["stage_reason"].text)
                }
                facts("Profile \(run["profile_revision_id"].text) · configuration \(run["execution_config_revision_id"].text)")
                if run["probe_admission_id"].filled {
                    Text("This run checks profile admission. Its result cannot be accepted or sent back for changes.")
                    Button("Review profile in Providers") { context.model.navigate(.providers) }
                }
                if result.isNull { Text("The agent has not submitted a result yet.") }
                else { resultEvidence }
                if !run["review"].isNull { review(run["review"]) }
                if !changes.isEmpty {
                    Text("Accepting this result also accepts these instruction-file changes.").foregroundColor(.orange)
                    rows(changes) { change in
                        prose(change["path"].text)
                        facts("Base \(change["base_revision"].text)\nApproved \(change["approved_sha256"].text)\nResult \(change["candidate_sha256"].text.isEmpty ? "Deleted or no longer a regular file" : change["candidate_sha256"].text)")
                    }
                }
                if run["stage"] == "accepted" {
                    Text(run["integration_recorded"].flag ? "Integration is recorded." :
                            "Integration is pending. Record it separately after merging the accepted changes.")
                }
                if context.live && !context.retired {
                    if run["probe_admission_id"].isNull && context.boundResult { resultActions }
                    resume
                }
            }
        }
    }

    private var resultEvidence: some View {
        VStack(alignment: .leading, spacing: 8) {
            Divider()
            Text("Agent’s report").font(.headline)
            AgentResultSummary(result: result)
            facts("Result \(result.id) · \(result["state"].words) · \(result["created_at"].localTime)\nSnapshot \(result["snapshot_id"].text)\nCandidate \(result["candidate_hash"].text)\nCheck selection \(result["selected_check_revision"].digits)")
            if !context.boundResult { Text("The report or matching snapshot is incomplete. Refresh to check capture status.") }
        }
    }

    private func review(_ review: J) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            prose("Independent review \(review["ordinal"].digits) · \(review["state"].words) · \(review["verdict"].words)").font(.headline)
            prose(review["summary"].text)
            if review["reason"].filled { prose(review["reason"].text) }
            rows(review["findings"].items) { prose("• " + $0.text) }
            facts("Delivery \(review["delivery_id"].text) · \(review["remaining_deliveries"].digits) left · repair used \(review["repair_used"].flag ? "yes" : "no")\nResult \(review["result_binding_id"].text) · candidate \(review["candidate_hash"].text)")
        }
    }

    private var checksComplete: Bool {
        let selected = run["selected_check_ids"].items
        let checks = run["checks"].items
        return run["selected_check_ids"].list && run["checks"].list &&
            Set(selected.map(\.text)).count == selected.count && selected.count == checks.count && selected.allSatisfy { id in
                checks.contains { $0["check_id"] == id && $0["latest_run_passed"].flag }
            }
    }

    private var draft: String { context.feedbackWithNotes(feedback) }

    private var reworkButton: some View {
        Button("Request changes") {
            context.submit("Request changes", ["kind": "request_rework", "task_id": task["id"], "attempt_id": run["attempt_id"],
                "expected_version": context.version, "result_binding_id": result["id"], "candidate_hash": result["candidate_hash"],
                "feedback": .string(draft)],
                "Start a linked run with a fresh conversation and new check permissions.\nResult \(result.id)\n\n" + draft,
                route: .workflow)
        }.disabled(draft.isEmpty || draft.utf8.count > 16384)
    }

    private var acceptButton: some View {
        Button("Accept result") {
            let instructions = changes.isEmpty ? "" :
                "\nThis also accepts changes to instruction files.\n" + changes.map { $0["path"].text }.joined(separator: "\n") +
                "\nChange hash " + run["guidance_change_hash"].text
            context.submit("Accept result", ["kind": "accept_result", "task_id": task["id"], "attempt_id": run["attempt_id"],
                "expected_version": context.version, "result_binding_id": result["id"], "candidate_hash": result["candidate_hash"],
                "guidance_change_hash": run["guidance_change_hash"]],
                "Complete this task without merging.\nResult \(result.id) · snapshot \(result["snapshot_id"].text)" + instructions,
                route: .workflow)
        }.disabled(!guidanceValid || !checksComplete)
    }

    @ViewBuilder private var resultActions: some View {
        if context.offersRun("request_rework") && !context.providerHeld {
            entry("Changes to request", $feedback)
            reviewDraft(context, feedback)
            reworkButton
        }
        if context.offersRun("accept_result") {
            Text("Accepting finishes this ticket without merging or publishing changes.")
            acceptButton
            if !guidanceValid || !checksComplete {
                Text("Review the instruction changes and selected checks. Some required evidence is missing.")
            }
        } else if run["stage"] == "awaiting_human" {
            Text("The service does not currently offer acceptance. Refresh to check the result.")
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
                    context.submit("Resume agent", ["kind": "resume_run", "task_id": task["id"], "attempt_id": run["attempt_id"],
                        "expected_version": context.version, "session_id": writer["session_id"], "transcript_epoch": writer["transcript_epoch"],
                        "message": message.trimmed.isEmpty ? .null : .string(message.trimmed)],
                        "Resume this conversation once. This can use provider quota.\nSession \(writer["session_id"].text) · epoch \(writer["transcript_epoch"].text)\n\n" + message.trimmed,
                        route: .workflow) { message = "" }
                }.disabled(message.utf8.count > 16384)
            } else if ["blocked", "needs_action"].contains(run["stage"].text) {
                Text("Resume agent is currently unavailable.")
                if writer["reason"].filled { DisclosureGroup("Resume requirements") { prose(writer["reason"].text) } }
                Text("If the CLI changed, review the writer and configuration in Providers. After replacing the verification, start a new task and keep this run for reference.")
                Button("Review writer in Providers") { context.model.navigate(.providers) }
            }
        }
    }
}

@MainActor
private struct CandidateFiles: View {
    let context: DecisionContext
    @State private var filter = ""

    var body: some View {
        let saved = context.snapshot
        let manifest = saved["manifest"]
        let entries = manifest["entries"].items
        let files = entries.filter { filter.isEmpty || $0["path"].text.localizedCaseInsensitiveContains(filter) }
        panel("Saved files") {
            if context.attempt["base_revision"].filled { facts("Starting commit \(context.attempt["base_revision"].text)") }
            if saved.isNull {
                Text("No snapshot is available for this candidate.")
            } else {
                facts("Snapshot \(saved.id) · \(saved["created_at"].localTime)\nManifest \(saved["manifest_hash"].text)\nCandidate HEAD \(manifest["candidate_head"].text)")
                if !context.exactSnapshot {
                    Text("This inventory is incomplete or belongs to a different candidate.").foregroundColor(.orange)
                }
                evidence("Paths changed by this task", manifest["task_changed_paths"])
                ViewChanges(context: context)
                Text("The inventory includes unchanged files.")
                if manifest["entries_truncated"].flag || (manifest["total_entries"].number ?? 0) > Int64(entries.count) {
                    Text("The service returned only \(entries.count) of \(manifest["total_entries"].digits) entries.").foregroundColor(.orange)
                }
                DisclosureGroup("File inventory (\(entries.count))") {
                    TextField("Filter paths", text: $filter).accessibilityLabel("Filter files in this snapshot")
                    if files.isEmpty { Text("No matching files in the supplied inventory.") }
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
private struct CheckEvidence: View {
    let run: J
    let candidate: J
    var selectedPass: Bool?

    private var status: String {
        if passedCheck(run, candidate) {
            guard let selectedPass else { return "Passed on this candidate" }
            return selectedPass ? "Passed · No action needed" : "No current pass"
        }
        if run["status"] != "finished" { return run["status"].words }
        if let code = run["exit_code"].number, code != 0 { return "Failed · exit \(code)" }
        if run["candidate_hash"] != candidate || run["freshness_state"] != "current" { return "No current pass" }
        return "Outcome unknown"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            prose(status + " · " + run["created_at"].localTime).font(.headline)
            if run["evidence"]["output_truncated"].flag || run["evidence"]["capture_incomplete"].flag {
                Text("The saved output is incomplete.").foregroundColor(.orange)
            }
            DisclosureGroup("Run evidence") {
                VStack(alignment: .leading, spacing: 6) {
                    facts("Run \(run.id) · \(run["elapsed_millis"].digits) ms · \(run["freshness_state"].words)\nCandidate \(run["candidate_hash"].text)\nInputs \(run["inputs_hash"].text)")
                    if run["check_id"].filled { facts("Check \(run["check_id"].text) · revision \(run["selected_check_revision"].digits)") }
                    if run["suite_name"].filled { prose("Suite " + run["suite_name"].text) }
                    if run["executable"].filled { facts(([run["executable"]] + run["arguments"].items).map { String(reflecting: $0.text) }.joined(separator: " ")) }
                    if run["launch_error"].filled { prose(run["launch_error"].text) }
                    evidence("Acceptance coverage", run["acceptance_coverage"])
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
        let selected = context.matching("trip_task_verification")
        let list = context.state["trip_checks"].items.filter { $0["project_id"] == context.project["id"] }
        let passed = selected.filter { context.currentPass($0) }
        if selected.isEmpty {
            Text("No selected checks are recorded. TRIP needs a required check to finish verification.")
        } else {
            Text("\(passed.count) of \(selected.count) selected checks have a current pass on the latest run.")
            Text("LLMRelay runs these checks. Agent permissions are separate.")
            rows(selected) { selection in
                Divider()
                TripCheck(context: context, selection: selection, check: list.first { $0["id"] == selection["check_id"] } ?? .null)
            }
        }
        let configured = list.filter { $0["config_revision_id"] == context.attempt["config_revision_id"] }
        if !configured.isEmpty {
            DisclosureGroup("Checks from the project configuration") {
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
            (auth["action_state"] == "actionable" || rerun)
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
        VStack(alignment: .leading, spacing: 7) {
            prose("\(check["check_key"].text) · \(check["category"].words) · \(selection["required"].flag ? "required" : "optional")").font(.headline)
            if !selection["latest_run"].isNull {
                CheckEvidence(run: selection["latest_run"], candidate: context.attempt["candidate_hash"], selectedPass: passed)
            } else { Text("No run is recorded for this selection.") }
            if let text = checkCommand(command, single: false) {
                let description = "\(text)\nRun in \(command["cwd"].text) · timeout \(check["timeout_seconds"].digits) seconds"
                if !passed { facts(description) }
                DisclosureGroup("Command and coverage details") {
                    if passed { facts(description) }
                    if check["original_text"].filled { prose(check["original_text"].text) }
                    facts("Check \(selection["check_id"].text) · selection \(selection["selected_revision"].digits)\nCommand hash \(selection["exact_command_hash"].text)\nScope \(selection["scope_hash"].text)\nCandidate \(selection["candidate_hash"].text)")
                    evidence("Relevant inputs", check["relevant_inputs"])
                    evidence("Acceptance rows", check["acceptance_rows"])
                    evidence("Invalidation rules", check["invalidation"])
                }
                if passed {
                    if actionable {
                        DisclosureGroup("Run this check again") {
                            facts(description)
                            permission(text)
                        }
                    }
                } else {
                    permission(text)
                }
                rule
            } else if !passed {
                Text("The service did not supply a complete command and folder. Refresh before deciding.")
            }
        }
    }

    @ViewBuilder private func permission(_ text: String) -> some View {
        prose("Permission · " + auth["state"].words)
        if auth["coverage_explanation"].filled { prose(auth["coverage_explanation"].text) }
        if auth["inactive_reason"].filled { prose(auth["inactive_reason"].text) }
        if selection["latest_run"].checkInProgress {
            Text("Wait for this check to settle before requesting a new run.")
        } else if actionable {
            actions(checkScope(selection, command: text, directory: command["cwd"]))
        } else if auth["action_state"] != "inactive" && context.live {
            Text("The selected command or scope cannot be verified. Refresh before deciding.").foregroundColor(.orange)
        }
    }

    @ViewBuilder private func actions(_ detail: String) -> some View {
        let scope = detail + "\nSelection revision \(selection["selected_revision"].digits)"
        if familyAllowed { DisclosureGroup("Review project rule scope") { prose(familyDetail) } }
        if auth["family_unavailable_reason"].filled {
            DisclosureGroup("Why a reusable rule is unavailable") { prose(auth["family_unavailable_reason"].text) }
        }
        HStack {
            if auth["authorized"] == false || rerun {
                let title = rerun ? "Allow one more check" : "Allow one check"
                Button(title) {
                    decide(title, "approved", "once", "Let LLMRelay run this check once for this candidate.\n" + scope)
                }
            }
            if familyAllowed {
                Button("Always approve matching actions") {
                    decide("Always approve matching actions", "approved", "family", familyDetail + "\n\n" + scope)
                }
            }
            if !rerun && auth["state"] != "denied" {
                Button("Deny", role: .destructive) { decide("Deny check", "denied", "once", "Deny this exact selection.\n" + scope) }
            }
        }
        if auth["authorized"].flag {
            let title = rerun ? "Run the approved check again" : "Run the approved check"
            Button(title) {
                context.submit(title, ["kind": "check_run", "attempt_id": selection["attempt_id"], "check_id": selection["check_id"],
                    "expected_candidate_hash": context.attempt["candidate_hash"]],
                               "Request a service check using the existing permission.\n" + scope, route: .operation)
            }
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
                Button("Revoke service-check rule", role: .destructive) {
                    context.submit("Revoke service-check rule", ["kind": "trip", "action": "revoke_check_permission_rule",
                        "rule_id": rule["id"], "expected_revision": rule["revision"]],
                        "Remove this permission for future reservations in the project. Running checks continue.\n\(rule["display_family"].text)\nRule \(rule.id) · revision \(rule["revision"].digits)")
                }
            }
        }
    }
}

@MainActor
private struct SingleChecks: View {
    let context: DecisionContext

    var body: some View {
        let run = context.run
        if run.isNull || (context.currentRun && run["result"].isNull) {
            configured
        } else if !context.currentRun {
            Text("The check selections belong to another run. Refresh to review this attempt.")
        } else if run["selected_check_ids"].items.isEmpty {
            Text("No checks were selected for this run.")
        } else {
            Text("Each selected command must pass on the captured result. A failed check requires a new authorization.")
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
            Text("Check authorization becomes available after the result is captured.")
            rows(ids) { id in
                if let item = config["checks"].items.first(where: { $0["id"] == id }) {
                    prose(item["check_key"].text).font(.headline)
                    if let command = checkCommand(item, single: true) { facts(command + "\nRun in " + item["cwd"].text) }
                    evidence("Acceptance rows", item["acceptance_rows"])
                    evidence("Relevant inputs", item["relevant_inputs"])
                } else { facts("Check \(id.text) · configuration unavailable") }
            }
        }
    }

    @ViewBuilder private func selected(_ check: J) -> some View {
        let failed = check["latest_run_passed"] == false
        let passed = check["latest_run_passed"].flag
        let state = check["latest_run_status"]
        let last = state.filled ? state.words : "Not run"
        let status = passed ? "Passed" : (failed && state == "finished" ? "No current pass" : last)
        prose(check["check_key"].text).font(.headline)
        if check["original_text"].filled { prose(check["original_text"].text) }
        prose("\(status) · permission \(check["authorization"].words)")
        if let command = checkCommand(check, single: true) {
            let scope = checkScope(check, command: command, directory: check["cwd"])
            facts(scope)
            if check["latest_run_id"].filled { facts("Run " + check["latest_run_id"].text) }
            if context.boundResult && context.phase == "awaiting_checks" && context.offersRun("authorize_check") &&
                !passed && (check["authorization"] != "authorized" || failed) && check["check_id"].filled &&
                check["exact_command_hash"].digest && check["scope_hash"].digest &&
                !["running", "launch_reserved", "launch_ambiguous", "recovery_required"].contains(check["latest_run_status"].text) {
                HStack {
                    let title = failed ? "Allow one more run" : "Allow once"
                    Button(title) { decide(check, title, "authorized", "once", scope) }
                    if !failed {
                        Button("Allow for this run") { decide(check, "Allow for this run", "authorized", "run", scope) }
                    }
                    if check["authorization"] != "denied" {
                        Button("Deny", role: .destructive) { decide(check, "Deny check", "denied", "once", scope) }
                    }
                }
            }
        } else { Text("The exact command or folder is missing. Refresh to review this check.") }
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
        if context.canGuideManager && context.target.isNull {
            ManagerMessage(context: context, session: manager, question: "")
                .id(context.key + [manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
        } else {
            Button("Review manager controls in Decisions") { model.navigate(.decisions) }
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
        let title = question.isEmpty ? "Queue guidance" : "Send reply"
        VStack(alignment: .leading, spacing: 7) {
            entry(question.isEmpty ? "Guidance for the running manager" : "Your reply to the manager", $message, limit: guidanceByteLimit)
            facts("Manager session \(session.id) · generation \(session["role_generation_id"].text)")
            Button(title) {
                let text = message
                let source = question.isEmpty ? "" : "\nQuestion report \(question)"
                context.submit(title, ["kind": "guidance", "task_id": context.task["id"], "expected_version": context.version,
                    "role_generation_id": session["role_generation_id"], "body": .string(text)],
                    "Queue once for manager \(session.id) · generation \(session["role_generation_id"].text)\(source)\n\n" + text) {
                    if message == text { message = "" }
                }
            }.disabled(message.trimmed.isEmpty || message.utf8.count > guidanceByteLimit)
            Text("The manager receives this at a safe pause. This grants no approval. If work stays on hold, review the available controls.")
                .font(.callout)
        }
    }
}

@MainActor
private struct GuidancePanel: View {
    let context: DecisionContext
    private var manager: J { context.manager }

    var body: some View {
        let messages = context.matching("guidance")
        let available = context.canGuideManager
        if available || !messages.isEmpty {
            panel("Manager guidance and replies") {
                if available {
                    DisclosureGroup("Send guidance") {
                        ManagerMessage(context: context, session: manager, question: "")
                            .id([manager.id, manager["role_generation_id"].text, manager["transcript_epoch"].text])
                    }
                }
                ForEach(messages, id: \.id) { item in
                    Divider()
                    if context.reviewingResult {
                        DisclosureGroup("Message details · \(item["created_at"].localTime)") {
                            prose(item["body"].text)
                            facts("\(item["state"].words) · revision \(item["message_revision"].digits)")
                        }
                    } else {
                        prose(item["body"].text)
                        facts("\(item["state"].words) · \(item["created_at"].localTime) · revision \(item["message_revision"].digits)")
                    }
                    if item["state"] == "delivery_unknown" {
                        Text("Delivery is unconfirmed. Inspect the agent’s output before taking further action.")
                        Button("Open Sessions") { context.model.navigate(.sessions) }
                    } else if item["state"] == "written_awaiting_submit" {
                        Text("The message was written. The provider has not confirmed submission.")
                    } else if editable(item) {
                        QueuedGuidance(context: context, item: item)
                            .id([item.id, item["message_revision"].digits, manager.id])
                    }
                }
            }
        }
    }

    private func editable(_ item: J) -> Bool {
        context.runningManager && context.attempt["status"] == "running" &&
            manager["role_generation_id"] == item["role_generation_id"] && item["message_revision"].number != nil &&
            !item.id.isEmpty && item["state"] == "queued" && item["report_reminder"].isNull &&
            item["delivery_session_id"].isNull && item["unsubmitted"].flag &&
            ["awaiting_supported_idle_boundary", "human_guidance_edited"].contains(item["reason"].text)
    }
}

@MainActor
private struct QueuedGuidance: View {
    let context: DecisionContext
    let item: J
    @State private var editing = false
    @State private var draft = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if editing {
                entry("Edit queued guidance", $draft, limit: guidanceByteLimit)
                HStack {
                    Button("Save guidance") { submit(cancel: false) }
                        .disabled(draft.trimmed.isEmpty || draft == item["body"].text || draft.utf8.count > guidanceByteLimit)
                    Button("Discard edit") { editing = false }
                }
            } else {
                HStack {
                    Button("Edit guidance") { draft = item["body"].text; editing = true }
                    Button("Cancel guidance", role: .destructive) { submit(cancel: true) }
                }
            }
        }
    }

    private func submit(cancel: Bool) {
        var request: J = ["kind": cancel ? "cancel_guidance" : "edit_guidance", "task_id": context.task["id"],
            "guidance_id": item["id"], "expected_version": context.version, "expected_revision": item["message_revision"]]
        if !cancel { request["body"] = .string(draft) }
        let change = cancel ? "" : "\n\nReplacement\n" + draft
        context.submit(cancel ? "Cancel guidance" : "Save guidance", request,
            "Queued message \(item.id) · revision \(item["message_revision"].digits)\n\n" + item["body"].text + change) {
            editing = false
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
        panel("Changed instruction files") {
            Text("Review only the documentation changes covered by the approved plan. Other workflow holds remain in effect.")
            Button("Review planned documentation update") { loading = true }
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
                    Button("Approve these instruction changes") { approve() }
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
                        "Compared with the base commit. The approved copy differs from this baseline.")
                facts("Baseline \(baseline["revision"].text) · \(baseline["sha256"].text)")
                facts(file["diff"].items.map { line -> String in
                    if line["kind"] == "unchanged" { return "… \(line["lines"].digits) unchanged lines …\n" }
                    let prefix = line["kind"] == "added" ? "+ " : line["kind"] == "removed" ? "− " : "  "
                    return prefix + line["text"].text
                }.joined())
                DisclosureGroup("Complete new content") { prose(file["content"].text).font(.body.monospaced()) }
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
private struct TaskComments: View {
    let context: DecisionContext
    @State private var draft = ""
    @State private var notes: [J] = []
    @State private var cursor = ""
    @State private var loaded = false
    @State private var errorText = ""
    @State private var loading = false

    var body: some View {
        panel("Task comments") {
            entry("Comment", $draft, limit: 16384)
            HStack {
                Button("Add comment") { add() }.disabled(draft.trimmed.isEmpty || draft.utf8.count > 16384 || loading)
                Text("Comments do not instruct an agent or approve work.").foregroundColor(.secondary)
            }
            HStack {
                Button(loaded ? "Reload comments" : "Show comments") { reload() }.disabled(loading)
                if !cursor.isEmpty { Button("Check earlier activity for comments") { loading = true }.disabled(loading) }
                if loading { ProgressView().controlSize(.small) }
            }
            if !errorText.isEmpty { prose(errorText) }
            if loaded && notes.isEmpty { Text("No comments in the activity loaded so far.") }
            rows(notes) { note in
                Divider()
                facts(note["created_at"].localTime + " · " + note["actor_kind"].words)
                prose(note["body"].text)
            }
        }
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
        context.submit("Add comment", ["kind": "add_task_comment", "task_id": context.task["id"], "body": .string(text)],
                       "Save a note on this task.\n\n" + text) {
            if draft == text { draft = "" }
            reload()
        }
    }
}
