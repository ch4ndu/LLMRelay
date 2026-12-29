import SwiftUI

private enum OpenTargetReview: EnvironmentKey {
    static let defaultValue: (@MainActor () -> Void)? = nil
}

extension EnvironmentValues {
    var openTargetReview: (@MainActor () -> Void)? {
        get { self[OpenTargetReview.self] }
        set { self[OpenTargetReview.self] = newValue }
    }
}

extension J {
    func targetNotice(for task: J) -> J {
        self["target_notices"].items.first { $0.isTargetNotice(for: task) } ?? .null
    }

    func isTargetNotice(for task: J) -> Bool {
        self["task_id"].matchesIdentifier(task["id"]) && self["task_version"] == task["version"] &&
            (task["workflow"]["family"] != "single_agent" || !self["state"].oneOf("linked", "successor")) &&
            (self["attempt_id"].matchesIdentifier(task["active_attempt"]["id"]) ||
             (self["attempt_id"].isNull && task["active_attempt"].isNull))
    }

    var targetAdvisory: String? {
        let branch = self["branch"].text
        switch self["state"].text {
        case "changed": return "\(branch) changed · \(self["local"].text.prefix(10))"
        case "unavailable": return "\(branch) · Target unknown"
        case "compared": return "\(branch) · Comparison saved"
        case "held": return "\(branch) · On hold"
        case "checking": return "\(branch) · Checking target"
        case "linked": return "Replacement linked"
        case "successor": return "Replacement task"
        default: return nil
        }
    }

    func targetPlanLabel(_ notice: J, waiting: Bool = false) -> String {
        let attempt = self["active_attempt"]
        let decisions = attempt["progression"]["decisions"].items
        if waiting && attempt["progression"]["pending_plan_revision"].flag {
            return "Plan changes requested · Waiting for a revision"
        }
        let review = attempt["progression"]["latest_review"]
        if waiting && review["kind"] == "plan" && review["verdict"].oneOf("request_changes", "needs_rework") {
            return "Waiting for a repair plan"
        }
        if decisions.contains(where: {
            let action = $0["decision"]
            return action["attempt_id"].matchesIdentifier(attempt["id"]) && action["action"] == "repair" && action["gate"] == "plan_review"
        }) { return waiting ? "Waiting for a repair plan" : "Approve repair plan" }
        if decisions.contains(where: {
            $0["decision"]["action"] == "replan" && $0["effect"]["child_attempt_id"].matchesIdentifier(attempt["id"])
        }) { return waiting ? "Waiting for a revised plan" : "Approve revised plan" }
        let history = attempt["progression"]["review_history"].items + self["reviews"].items
        if history.contains(where: {
            $0["attempt_id"].matchesIdentifier(attempt["id"]) && $0["kind"] == "plan" &&
                ($0["verdict"].oneOf("request_changes", "needs_rework") ||
                 ($0["candidate_hash"].present && $0["candidate_hash"] != attempt["plan_hash"]))
        }) {
            return waiting ? "Plan changes requested · Waiting for a revision" : "Approve revised plan"
        }
        if attempt["parent_attempt_id"].present {
            return waiting ? "Changes requested · Waiting for a new plan" : "Approve rework plan"
        }
        if notice["state"] == "successor" { return waiting ? "Waiting for a replacement plan" : "Approve replacement plan" }
        if waiting && attempt["plan_hash"].present { return "Preparing plan review" }
        return waiting ? "Waiting for the first plan" : "Approve plan"
    }

    func workspaceRetryEffect(for task: J, ordinary: String) -> String {
        let notice = targetNotice(for: task)
        guard task["workflow"]["family"] != "single_agent", notice["other_task_id"].present,
              notice["state"] != "linked" else { return ordinary }
        let original = row("tasks", notice["other_task_id"].text)
        let source = workspacePlan(for: original)
        let plan = workspacePlan(for: task)
        return """
        Check the reserved workspace and apply the reviewed changes to this replacement. For a remote comparison, the Mac rechecks the GitHub repository, the target branch and the original task branch first.
        Target branch · \(notice["branch"].targetValue)
        Original task branch · \(source["task_branch"].targetValue)
        Replacement branch · \(plan["task_branch"].targetValue)
        After the remote recheck, work stays paused. Review setup, then choose Continue automatically in Decisions to resume agent work.
        """
    }
}

@MainActor
struct TargetReviewEntry: View {
    @ObservedObject var model: DesktopModel
    let task: J
    @Environment(\.openTargetReview) private var open

    var body: some View {
        let notice = model.state.targetNotice(for: task)
        let origin = model.binding
        if task.isolatedTask && !task["archived"].flag && !task["workflow"]["agent_check"].flag &&
            !model.state.agentCheckTaskIDs.contains(task.id) &&
            (task["active_attempt"]["id"].present || !notice.isNull || !model.state.workspacePlan(for: task).isNull) {
            HStack {
                Button("Review target changes") {
                    guard model.binding == origin, model.state.row("tasks", task.id) == task,
                          model.terminalOwner.isEmpty, !model.readOnly, model.workspaceSetup == nil,
                          model.confirmation == nil else { model.showError(DesktopError.stale.localizedDescription); return }
                    if model.task != task || model.projectID != task["project_id"].text {
                        model.openOverview(.inbox, revision: origin.revision, project: task["project_id"].text, task: task.id)
                    } else if origin.page == .decisions && origin.target["kind"] == "task" && !model.busy && model.deliveryBlock == nil {
                        // A grant advances the task version and retires this attention item.
                        guard DecisionContext(model).targetMatches else {
                            model.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        model.openOverview(.decisions, revision: origin.revision, project: origin.project, task: task.id)
                        guard model.target.isNull else { return }
                    }
                    if model.task == task && model.projectID == task["project_id"].text { open?() }
                }.desktopAction(.secondary).disabled(!model.terminalOwner.isEmpty || open == nil)
                    .accessibilityHint("Inspect the target for \(task["title"].text) without starting work.")
                    .help(model.terminalOwner.isEmpty ? "Inspect this task and its target without starting work." : "Finish typing first.")
                if let advisory = notice.targetAdvisory {
                    Text(verbatim: advisory).font(.callout).lineLimit(2).help(advisory)
                }
            }
        }
    }
}

@MainActor
struct TargetReviewPage: View {
    @ObservedObject var model: DesktopModel
    let close: () -> Void
    @Environment(\.studio) private var studio
    @State private var reload = 0
    @State private var loaded: ReadRequest?
    @State private var view: J = .null
    @State private var error = ""

    private struct ReadKey: Equatable {
        let route: DesktopBinding
        let pins: [J]?
        let notice, delivery: J
        let busy: Bool
        let pending: UUID?
        let reload: Int
    }

    // A verification or approval can change the report without changing the task or its notice.
    private struct ReadRequest: Equatable {
        let key: ReadKey
        let revision: String
    }

    private var currentRequest: ReadRequest {
        let task = model.task
        let key = ReadKey(route: model.preparationRoute,
                          pins: model.state.targetReviewPins(projectID: model.projectID, taskID: task.id),
                          notice: model.state.targetNotice(for: task),
                          delivery: model.state.delivery(for: task.acceptedDeliveryTarget),
                          busy: model.busy, pending: model.pending?.id, reload: reload)
        return ReadRequest(key: key, revision: model.binding.revision)
    }

    var body: some View {
        let request = currentRequest
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Review target changes").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Refresh comparison status") {
                    if !model.busy { model.refresh() }
                    reload += 1
                }.desktopAction(.secondary)
                Button("Close", action: close).desktopAction(.navigation)
            }
            Text(verbatim: model.task["title"].text).font(.headline).lineLimit(2)
            ScrollView {
                VStack(alignment: .leading, spacing: studio.gap) {
                    if loaded?.key != request.key {
                        ProgressView("Reading target evidence…")
                    } else if !error.isEmpty {
                        Text("Couldn’t read target changes. Refresh the task and check the comparison status again.")
                        StudioDisclosure("Technical details") { Text(verbatim: error).textSelection(.enabled) }
                    } else {
                        let displayed = view
                        TargetReport(model: model, view: displayed) { decision, title, detail in
                            guard request == currentRequest, loaded == request, displayed["authorization"] == view["authorization"],
                                  !model.busy, model.deliveryBlock == nil,
                                  model.confirmation == nil else { model.showError(DesktopError.stale.localizedDescription); return }
                            model.stageTargetReview(displayed, decision: decision, title: title, detail: detail)
                        }.id(view["authorization"].text).disabled(loaded != request)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(studio.inset)
        .task(id: request) {
            guard !Task.isCancelled, request == currentRequest else { return }
            do {
                let result = try await model.readTargetReview(model.task)
                guard !Task.isCancelled, request == currentRequest else { return }
                view = result
                error = ""
            } catch {
                guard !Task.isCancelled, request == currentRequest else { return }
                view = .null
                self.error = error.localizedDescription
            }
            loaded = request
        }
    }
}

private extension J {
    var targetValue: String { number.map { String($0) } ?? (present ? text : "Unknown") }

    var targetStep: String {
        switch text {
        case "review_setup": return "Review the branch and selected edits in task settings."
        case "wait_for_round": return "Let the current round finish and save its result. The task stays on its current base."
        case "pause_now": return "In Decisions, choose Pause now. Wait for the task to pause and for the current work to finish saving."
        case "close_pane": return "Choose Finish typing in Watch. Close the task’s persistent pane in cmux, then refresh the task."
        case "resolve_request": return "Resolve outstanding requests in Decisions before continuing."
        case "refresh_comparison": return "The comparison is missing or stale. Compare again before deciding."
        case "check_remote": return "Check the GitHub repository and both branches. Choose Compare with remote before delivery."
        case "missing_history": return "Restore the missing history before comparing again."
        case "rewritten_history": return "History changed. Review the starting branch in task settings."
        case "changed_inputs": return "Review changed setup inputs and selected edits."
        case "unsupported_inputs", "input_too_large": return "Review unsupported or oversized inputs in task settings."
        case "check_ownership": return "Check who owns the task branch and files before continuing."
        case "review_conflicts": return "Review the conflicting paths and choose a scoped repair."
        case "review_scope": return "Review the instructions, file scope and current task decision."
        case "run_checks": return "Verify the combined files."
        case "checks_failed": return "Combined checks failed. Review the files before repair."
        case "verify_manually": return "Inspect the combined result yourself before confirming manual verification."
        case "add_rounds": return "Add missing rounds or keep this task on hold."
        case "raise_limit": return "Raise the task review limit or keep this task on hold."
        case "review_replacement": return "Open the replacement to review its setup and progress."
        case "inspect_result": return "Inspect the integration result before recording it."
        case "check_status": return "Check request status before taking another action."
        default: return desktopWords(text)
        }
    }

    var targetChange: String {
        let old = self["previous_path"].present ? self["previous_path"].text + " → " : ""
        let effect = self["after"].isNull ? "Deleted" : self["before"].isNull ? "Added" : "Changed"
        return "\(effect) · \(old)\(self["path"].text) · \(self["old_mode"].text) → \(self["new_mode"].text)"
    }

    var targetCommand: String {
        let args = self["arguments"].items.map { String(reflecting: $0.text) }.joined(separator: " ")
        return "\(self["executable"].text) \(args)\nFolder \(self["cwd"].text) · \(self["timeout_seconds"].targetValue) s · Suite \(self["suite_version"].targetValue)"
    }
}

private enum TargetAction: String {
    case compare, verify, stop, approve, hold, grant, link
    case releaseHold = "release_hold"
    case setLimit = "set_limit"
    case cancelLink = "cancel_link"
    case inspectIntegration = "inspect_integration"
    case recordIntegration = "record_integration"

    var requiresTrip: Bool {
        switch self {
        case .releaseHold, .grant, .setLimit, .link, .cancelLink: return true
        case .compare, .verify, .stop, .approve, .hold, .inspectIntegration, .recordIntegration: return false
        }
    }
}

@MainActor
private struct TargetReport: View {
    @ObservedObject var model: DesktopModel
    let view: J
    let stage: (J, String, String) -> Void
    @Environment(\.studio) private var studio
    @State private var limit = ""

    private var report: J { view["report"] }
    private var point: J { report["checkpoint"] }
    private var source: J { point["source"] }
    private var comparison: J { report["comparison"] }
    private var quote: J { report["quote"] }
    private var evidence: J { report["evidence"] }
    private var replacement: J { single ? .null : report["replacement"] }
    private var inspection: J { report["inspection"] }
    private var acceptedLocally: Bool {
        // The review result can be sealed before the human decision.
        model.task.acceptedDeliveryTarget.sameDeliveryTarget([
            "project_id": report["target"]["project_id"], "task_id": source["task_id"],
            "attempt_id": source["attempt_id"], "snapshot_id": source["accepted_snapshot_id"],
            "candidate_hash": source["candidate_hash"]
        ])
    }
    private var scopeNotices: [String] {
        let published = point["target"]["remote"]["head"]["commit"]
        var notices = [String]()
        if report["changed_scope"].flag, published.present, published != source["head"], acceptedLocally,
           !report["replay_options"].items.isEmpty || !replacement.isNull,
           comparison["original"].items.contains(where: { $0["commit"] == published }) {
            notices.append("The replacement includes both the published PR revision (\(published.text.prefix(10))) " +
                "and the newer revision accepted locally (\(source["head"].text.prefix(10))). " +
                "Linking leaves the PR at the earlier revision. Updating the PR requires separate approval.")
        }
        if !comparison["affected_inputs"].items.isEmpty {
            notices.append("Project inputs changed. Review the affected inputs.")
        }
        return notices
    }
    private var recorded: Bool { report["stage"] == "success" && inspection["recorded"].flag }
    private var commands: [J] { report["commands"].items }
    private var single: Bool { model.task["workflow"]["family"] == "single_agent" }
    private var block: String? {
        if model.busy { return "A request is running. You can inspect evidence while it finishes." }
        if model.confirmation != nil { return "Finish the current confirmation before deciding." }
        return model.deliveryBlock
    }
    private let roles = ["plan", "code", "final_review"]

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            summary.studioCard()
            branches.studioCard()
            impacts.studioCard()
            verification.studioCard()
            if !single && !quote.isNull { capacity.studioCard() }
            if !replacement.isNull || !inspection.isNull { result.studioCard() }
            if !recorded { choices.studioCard() }
        }
    }

    private var summary: some View {
        let receipt = view["receipt"]
        let notice = model.state.targetNotice(for: model.task)
        let heading: String
        if recorded { heading = "Local integration complete" }
        else if report["approval_id"].present { heading = "Saved comparison approved" }
        else if report["stage"] == "held" && report.rejectedOnOriginalTarget { heading = "Saved revision needs changes" }
        else { heading = "Target review · " + desktopWords(report["stage"].text) }
        return VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: heading).font(.headline)
            if let advisory = notice.targetAdvisory {
                Text(verbatim: advisory)
                if !single && notice["other_task_id"].present && replacement.isNull && notice["state"] != "linked" {
                    let original = model.state.row("tasks", notice["other_task_id"].text)
                    if original["project_id"].matchesIdentifier(model.task["project_id"]) {
                        let successor = notice["state"] == "successor"
                        relatedTask(successor ? "Open original task" : "Open linked task", original)
                        if successor && model.task["lifecycle"] == "backlog" { Text(linkedSetup) }
                    }
                }
            }
            if report["reason"].present { Text(verbatim: step(report["reason"])).foregroundColor(studio.colors.warning) }
            if report["stage"].oneOf("pending", "uncertain") || report["active_operation_id"].present {
                Text("Outcome pending or unknown. Check status before retrying. A stop request still needs confirmation from the Mac.")
            }
            if !receipt.isNull {
                Text(verbatim: "Request · \(desktopWords(receipt["request"]["decision"]["action"].text)) · \(desktopWords(receipt["state"].text))")
                if receipt["reason"].present { Text(verbatim: step(receipt["reason"])) }
            }
            Group {
                if source["prior_hold"].present { Text(verbatim: "Previous hold · " + desktopWords(source["prior_hold"].text)) }
                let notices = scopeNotices
                if !notices.isEmpty {
                    Text(verbatim: notices.joined(separator: "\n"))
                } else if report["changed_scope"].flag {
                    Text("Review the file scope and project inputs.")
                }
                if acceptedLocally {
                    Text(recorded ? "Accepted locally." : "Accepted locally. This comparison does not prove integration.")
                } else if source["accepted_snapshot_id"].present {
                    if replacement.isNull && DecisionContext(model).reviewingResult {
                        Text("Result saved. Your decision is pending. Review the result in Decisions and choose Accept result if you agree.")
                    } else {
                        Text("Result saved. Local acceptance is unconfirmed.")
                    }
                }
            }
            DeliveryStatus(model: model, task: model.task)
            if recorded {
                Text("The Mac verified and recorded the local squash. GitHub merge status is separate.")
            } else if report["approval_id"].present && report["reason"] != "refresh_comparison" {
                Text("Approval covers the saved comparison only. Accepting the result and publishing it are separate decisions.")
                if !single && !acceptedLocally {
                    Text("Any further paid review requires available rounds and a current target.")
                }
            }
            if report["active_operation_id"].present || report["proposal_id"].present {
                StudioDisclosure("Request details") {
                    if report["active_operation_id"].present { facts("Active request", report["active_operation_id"]) }
                    facts("Task", report["target"]["task_id"])
                    facts("Comparison", report["proposal_id"])
                    facts("Approval", report["approval_id"])
                    facts("Verification", evidence["verification_id"])
                    if !inspection.isNull { facts("Inspection", inspection["operation_id"]) }
                    facts("Attempt", report["target"]["attempt_id"])
                    facts("Round", source["round_id"])
                    facts("Candidate snapshot", source["snapshot_id"])
                    facts(acceptedLocally ? "Accepted snapshot" : "Review result snapshot", source["accepted_snapshot_id"])
                }
            }
        }
    }

    private func step(_ reason: J) -> String {
        if single && reason == "review_scope" {
            return "Review the changed instructions and workspace setup. Keep this result on hold or start a separate task on the new target."
        }
        if single && reason == "review_conflicts" {
            return "Review the affected files and task result. Resolve conflicts before comparing again."
        }
        if single && reason.oneOf("add_rounds", "raise_limit", "review_replacement") {
            return "Refresh this Single agent task to check the available decisions."
        }
        return reason.targetStep
    }

    private func relatedTask(_ title: String, _ task: J) -> some View {
        let origin = model.binding
        return Button(title) {
            guard model.binding == origin, model.state.row("tasks", task.id) == task,
                  task["project_id"].text == origin.project else { model.showError(DesktopError.stale.localizedDescription); return }
            model.openOverview(.inbox, revision: origin.revision, project: origin.project, task: task.id)
        }.desktopAction(.navigation).disabled(model.busy)
    }

    private var branches: some View {
        let observed = report["observed"]
        let plan = model.state.workspacePlan(for: model.task)
        return VStack(alignment: .leading, spacing: 6) {
            Text("Branches and checkpoint").font(.headline)
            facts("Starting branch", plan["branch"])
            facts("Reviewed start", plan["reviewed_base"])
            facts("Task branch", plan["task_branch"])
            if source["task_id"].present { facts("Saved branch owner", source["task_id"]) }
            if !observed.isNull {
                branchPair("Current observation", observed, target: observed["target"])
            }
            if !point.isNull {
                branchPair("Saved comparison · " + point["method"].text, source, target: point["target"])
                facts("Combined tree", point["combined_tree"])
                if source["review"]["verdict"].present {
                    Text(verbatim: "Saved review · " + desktopWords(source["review"]["verdict"].text))
                } else if !single {
                    Text("No independent verdict is available for this checkpoint.")
                }
                if source["cleared"].flag { Text("This saved revision needs changes. It cannot be accepted as approved.") }
                if !observed.isNull && (observed["head"] != source["head"] || observed["base"] != source["base"] ||
                    observed["target"]["local"] != point["target"]["local"]) {
                    Text("Stale comparison. Compare again before using this decision.").foregroundColor(studio.colors.warning)
                }
            } else if observed.isNull {
                facts("Reserved start", plan["reserved_base"])
                facts("Task tip", plan["task_head"])
                let notice = model.state.targetNotice(for: model.task)
                facts("Last observed local target", notice["local"])
                Text("Comparison is an inspection. Review the actual branch tips and file scope after it finishes. The remote is unconfirmed.")
            }
        }
    }

    private func branchPair(_ title: String, _ pair: J, target: J) -> some View {
        let remote = target["remote"]
        let commit = remote["target"]["commit"]
        return VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: title).fontWeight(.semibold)
            facts("Task start", pair["base"])
            facts("Task tip", pair["head"])
            facts("Local " + target["branch"].text, target["local"])
            if remote.isNull {
                Text("Local only · Remote unknown")
            } else {
                facts("Repository", remote["repository"])
                facts("Remote target", commit.isNull ? remote["target"] : commit)
                facts("Remote task tip", remote["head"]["commit"].isNull ? remote["head"] : remote["head"]["commit"])
                if commit.present && commit != target["local"] {
                    Text("Local and remote targets differ.").foregroundColor(studio.colors.warning)
                }
            }
        }
    }

    private var impacts: some View {
        let combined = comparison["combined"]
        let input = report["selected_input"]
        return VStack(alignment: .leading, spacing: 8) {
            Text("Files and inputs").font(.headline)
            if comparison.isNull {
                Text("No file comparison available.")
            } else {
                changes("Target changes", comparison["target_changes"])
                changes("Task changes", comparison["task_changes"])
                if !combined["conflict"].isNull {
                    paths("Conflicts", combined["conflict"]["paths"])
                } else {
                    changes("Combined changes", combined["clean"]["changes"])
                }
                paths("Affected inputs", comparison["affected_inputs"])
                StudioDisclosure("Original commits (\(comparison["original"].items.count))") {
                    rows(comparison["original"]) { revision($0) }
                }
            }
            if !input.isNull {
                StudioDisclosure("Selected edits (\(input["files"].items.count))") {
                    facts("Original parent", input["parent"])
                    facts("Input commit", input["commit"])
                    rows(input["files"]) { file in
                        Text(verbatim: "\(file.editLabel) · \(file["status"].text) · \(file["mode"].targetValue) · \(file["bytes"].targetValue) bytes")
                        facts("Digest", file["digest"])
                    }
                }
            } else if point["selected_input_hash"].present {
                Text("Selected edits unavailable. Review setup before continuing.")
            } else {
                Text(point.isNull ? "Selected edits unconfirmed." : "No selected edits in this checkpoint.")
            }
        }
    }

    private var verification: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Combined verification").font(.headline)
            if !evidence.isNull {
                Text(verbatim: "Outcome · " + desktopWords(evidence["outcome"].text))
            } else {
                Text("No verification result for this comparison.")
            }
            if evidence["manual_required"].flag && report["approval_id"].isNull {
                Text("You must inspect the combined files. A clean merge alone cannot verify behavior.")
            } else if evidence["manual_required"].flag {
                Text("Manual verification confirmed for this comparison.")
            }
            if !commands.isEmpty && commands.count == point["checks"].items.count {
                Text("These commands run in a private copy on this Mac. Review scripts and dependencies before allowing execution.")
                ForEach(commands.indices, id: \.self) { index in
                    let check = point["checks"].items[index]
                    StudioDisclosure(check.id) {
                        Text(verbatim: commands[index].targetCommand).font(.callout.monospaced()).textSelection(.enabled)
                        facts("Input", check["input_hash"])
                    }
                }
            } else if !point["checks"].items.isEmpty {
                Text("Commands unavailable. Review project checks.")
                rows(point["checks"]) { facts($0.id, $0["input_hash"]) }
            } else if checkPlanMissing {
                Text("Verification unavailable. Check conflicts and unsupported inputs before relying on this result.")
            } else {
                Text(point.isNull ? "Check selection unknown." : "No checks selected.")
            }
        }
    }

    private var result: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !replacement.isNull {
                let id = replacement["successor_task_id"].text
                let task = model.state.row("tasks", id)
                Text("Linked replacement · Original branch retained").font(.headline)
                Text("The original task cannot spend review rounds while linked. Cancelling an unused draft does not restore Full access.")
                facts("Successor", replacement["successor_task_id"])
                if !task.isNull && task["project_id"] == model.task["project_id"] {
                    Text(verbatim: task["title"].text)
                    DeliveryStatus(model: model, task: task)
                    if task["lifecycle"] == "backlog" { Text(linkedSetup) }
                    relatedTask("Open replacement task", task)
                }
                rows(replacement["replay"]) { replay in
                    StudioDisclosure("Original · " + replay["original"]["commit"].text) {
                        revision(replay["original"])
                        if !replay["replacement"].isNull {
                            Text("Replacement").font(.headline)
                            revision(replay["replacement"])
                        } else { Text("No replacement commit recorded.") }
                        paths("Replay conflicts", replay["conflicts"])
                    }
                }
            }
            if !inspection.isNull {
                Text(recorded ? "Local integration recorded" : "Local integration inspected · Not recorded").font(.headline)
                facts("Local branch", point["target"]["branch"])
                facts("Local squash commit", inspection["commit"])
                facts("First parent", inspection["first_parent"])
                facts("Tree", inspection["tree"])
            }
        }
    }

    private func facts(_ name: String, _ value: J) -> some View {
        Text(verbatim: name + " · " + value.targetValue).font(.callout.monospaced()).textSelection(.enabled)
    }

    private func rows<Content: View>(_ list: J, @ViewBuilder content: @escaping (J) -> Content) -> some View {
        LazyVStack(alignment: .leading, spacing: 6) {
            ForEach(list.items.indices, id: \.self) { index in content(list.items[index]) }
        }
    }

    private func changes(_ title: String, _ list: J) -> some View {
        StudioDisclosure("\(title) (\(list.items.count))") {
            rows(list) { Text(verbatim: $0.targetChange).textSelection(.enabled) }
        }
    }

    private func paths(_ title: String, _ list: J) -> some View {
        StudioDisclosure("\(title) (\(list.items.count))") {
            rows(list) { Text(verbatim: $0.text).textSelection(.enabled) }
        }
    }

    private func revision(_ item: J) -> some View {
        VStack(alignment: .leading) {
            facts("Parent", item["parent"])
            facts("Commit", item["commit"])
            facts("Tree", item["tree"])
            changes("Files", item["changes"])
        }
    }

    private var capacity: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Review capacity for a replacement").font(.headline)
            ForEach(roles, id: \.self) { role in
                let row = quote["rounds"][role]
                Text(verbatim: "\(roleName(role)) · \(row["spent"].targetValue) charged · \(row["reserved"].targetValue) reserved · \(row["initial_left"].targetValue) initial + \(row["extension_left"].targetValue) added left · \(row["needed"].targetValue) needed · \(row["missing"].targetValue) missing")
            }
            Text(verbatim: "Across attempts · \(quote["spent"].targetValue) charged · \(quote["reserved"].targetValue) reserved · \(capLabel) · \(quote["missing_total"].targetValue) missing")
            Text(verbatim: "Repair cycles · \(quote["used_repairs"].targetValue) used · \(quote["extra_repairs"].targetValue) additional")
            Text("Paid resumes and uncertain calls still count. Dedicated rechecks stay with their repair. Adding capacity starts no work and approves no files, checks or Git actions.").font(.callout)
        }
    }

    private func roleName(_ key: String) -> String {
        key == "final_review" ? "Final" : key.capitalized
    }

    private var capLabel: String {
        guard let cap = quote["delivery_cap"].number else { return "no total limit" }
        return "limit \(cap) · \(max(0, cap - used)) left"
    }

    private var used: Int64 { (quote["spent"].number ?? 0) + (quote["reserved"].number ?? 0) }

    private var checkPlanMissing: Bool {
        !point.isNull && (point["combined_tree"].isNull || report["actions"].items.contains {
            $0["action"] == "verify" && $0["blocked"] == "unsupported_inputs"
        })
    }

    private var approvalScopeMessage: String {
        if report.rejectedOnOriginalTarget { return "Approval unavailable. The saved revision is still rejected." }
        if report.comparesOriginalTarget && source["review"].isNull {
            return "Approval unavailable. This revision has no review verdict."
        }
        return "Approval unavailable. Review the instructions and scope in a linked task’s new plan or keep this work on hold."
    }

    private var choices: some View {
        let actions = report["actions"].items.compactMap { item -> (TargetAction, J)? in
            guard let action = TargetAction(rawValue: item["action"].text), !single || !action.requiresTrip else { return nil }
            return (action, item["blocked"])
        }
        return VStack(alignment: .leading, spacing: 10) {
            Text("Next action").font(.headline)
            if let block { Text(verbatim: block) }
            if actions.isEmpty && report["reason"].isNull {
                Text("No action available. Refresh comparison status to check for a new decision.")
            }
            ForEach(actions.indices, id: \.self) { index in
                let (choice, reason) = actions[index]
                if choice == .stop && model.canStopTargetReview {
                    Text("Use Stop target comparison or verification above. Check request status afterward.")
                } else if reason.isNull {
                    action(choice).disabled(block != nil)
                } else if choice == .link && reason == "review_setup" {
                    Text("Link unavailable. Check the TRIP team in Project setup and review any knowledge attached to this task. Then refresh the comparison.")
                        .font(.callout).foregroundColor(studio.muted)
                } else if report.comparesOriginalTarget && choice == .link && reason == "refresh_comparison" {
                    Text("Link unavailable. The target is unchanged. Check Decisions for available actions.")
                        .font(.callout).foregroundColor(studio.muted)
                } else if !single && choice == .approve && reason == "review_scope" {
                    Text(verbatim: approvalScopeMessage).font(.callout).foregroundColor(studio.muted)
                } else if choice == .recordIntegration && reason == "resolve_request" && !inspection.isNull {
                    Text("Resolve the pending publication on GitHub. In Review pull request, choose Refresh pull request and check the PR outcome. Then refresh this inspection.")
                } else {
                    let title = choice == .releaseHold ? "Release target hold" : desktopWords(choice.rawValue).capitalized
                    Text(verbatim: title + " unavailable · " + step(reason))
                        .font(.callout).foregroundColor(studio.muted)
                }
            }
        }
    }

    @ViewBuilder private func action(_ name: TargetAction) -> some View {
        switch name {
        case .compare:
            option("Compare locally", .compare, ["live": false],
                   "Inspect both local branch tips in isolation. Review the new comparison before verifying it. This does not check GitHub.")
            if report["live_blocked"].isNull {
                option("Compare with remote", .compare, ["live": true],
                       "Inspect the local and GitHub target and task branches. Review the new comparison before delivery. Either remote branch can change again.")
            } else {
                Text(verbatim: "Remote comparison unavailable · " + report["live_blocked"].targetStep)
            }
        case .verify:
            option("Verify combined files", .verify, [:],
                   "Verify this combined tree once in a private copy on this Mac. Review the outcome before approval.")
        case .stop:
            option("Stop this target check", .stop, ["stops_operation_id": report["active_operation_id"]],
                   "Request a stop only for \(report["active_operation_id"].text). Check status before comparing or verifying again.")
        case .approve:
            let manual = evidence["manual_required"].flag
            let paid = single || acceptedLocally ? "" :
                " Any further paid review requires available rounds and a fresh branch check."
            option(manual ? "Confirm manual verification" : "Approve comparison", .approve,
                   ["verification_id": evidence["verification_id"], "manual": evidence["manual_required"]],
                   (manual ? "Confirm you inspected the combined result yourself. " : "") +
                   "Approve this comparison and verification (\(desktopWords(evidence["outcome"].text))).\(paid) Review acceptance and delivery separately. A new target or task revision needs a fresh comparison.")
        case .hold:
            option("Keep on hold", .hold, [:],
                   "Retain the saved work and charges. Reopen Review target changes to decide later.")
        case .releaseHold:
            Text("Releasing the target hold does not approve the comparison or start work.")
            option("Release target hold", .releaseHold, [:],
                   "Permissions, previous review results and charges stay unchanged. Releasing this hold does not approve work, run a provider or make Git changes. Choose any repair or continuation separately in Decisions.")
        case .grant:
            grantOptions
        case .setLimit:
            limitOption
        case .link:
            linkOptions
        case .cancelLink:
            option("Cancel unused replacement", .cancelLink, ["link_id": replacement["link_id"]],
                   "Retire the unused draft \(replacement["successor_task_id"].text) and unused grants. Keep history and charges. This does not restore Full access on the original. An accepted task stays parked. An unfinished task needs a free place to return on hold. If full, check status and try again when a place opens. Decide separately whether to resume.")
        case .inspectIntegration:
            option("Inspect local integration", .inspectIntegration, [:],
                   "Check local history and the combined tree. Review the commit before recording integration.")
        case .recordIntegration:
            option("Record local integration", .recordIntegration, ["inspection_id": inspection["operation_id"]],
                   "Record local integration at \(inspection["commit"].text) with parent \(inspection["first_parent"].text) and tree \(inspection["tree"].text). Review dependent tasks separately. This does not confirm a remote merge.\nInspection · \(inspection["operation_id"].text)")
        }
    }

    private var grantOptions: some View {
        let missing = roles.filter { (quote["rounds"][$0]["missing"].number ?? 0) > 0 }
        return VStack(alignment: .leading) {
            if !missing.isEmpty { grant(missing, title: "Add missing rounds") }
            if missing.count > 1 {
                ForEach(missing, id: \.self) { role in
                    grant([role], title: "Add \(roleName(role).lowercased()) only")
                }
            }
        }
    }

    private func grant(_ selected: [String], title: String) -> some View {
        var rounds: J = [:]
        var summary = [String]()
        for role in roles {
            let missing = quote["rounds"][role]["missing"]
            rounds[role] = selected.contains(role) ? missing : 0
            summary.append("\(roleName(role)) · add \(rounds[role].targetValue) · still missing \(selected.contains(role) ? "0" : missing.targetValue)")
        }
        return option(title, .grant, ["quote_version": quote["version"], "rounds": rounds],
                      summary.joined(separator: "\n") + "\nTotal shortage remains \(quote["missing_total"].targetValue). \(grantEffect)")
    }

    private var grantEffect: String {
        "Keep all charges and holds. This starts no paid work and grants no file or Git permission. Review remaining shortages before starting a replacement separately."
    }

    private var limitOption: some View {
        let cap = quote["delivery_cap"].number ?? 0
        let minimum = cap + (quote["missing_total"].number ?? 0)
        let amount = Int64(limit) ?? 0
        let required = roles.reduce(used) { $0 + (quote["rounds"][$1]["needed"].number ?? 0) }
        return VStack(alignment: .leading) {
            if minimum > cap {
                Button("Use minimum limit of \(minimum)") { limit = String(minimum) }.desktopAction(.navigation)
            }
            HStack {
                TextField("New total limit", text: $limit).textFieldStyle(.roundedBorder).frame(width: 150)
                    .accessibilityLabel("New task review limit")
                option("Set task review limit", .setLimit, ["quote_version": quote["version"], "delivery_cap": .int(amount)],
                       "Change \(capLabel) to \(amount) reviews across attempts. Total still missing \(max(0, required - max(0, amount))). Role allowances stay unchanged. \(grantEffect)")
                    .disabled(amount <= cap || amount < used)
            }
            Text("Enter a positive limit above any existing cap that covers charged and reserved reviews.").font(.callout)
        }
    }

    private var linkedSetup: String {
        "Review workspace setup and grant permissions for this draft. Choose Queue task to start scheduling. The default writer works in a separate workspace. Run alone waits for other tasks in this project to finish. The draft needs a fresh plan, code review, checks, final review and separate acceptance."
    }

    private var linkEffect: String {
        var text = "Keep the original branch, reviews and charges. Creating the draft ends any Full access on the original. The replacement needs its own permission. Cancelling the draft does not restore the old grant."
        text += "\n" + linkedSetup
        if !point["target"]["remote"].isNull {
            text += "\nAfter queueing, choose Check and retry workspace setup to recheck the GitHub repository and both branches and apply the reviewed changes. Work stays paused until you choose Continue automatically in Decisions."
        }
        return text
    }

    private var linkOptions: some View {
        let commits = comparison["original"].items.map { $0["commit"] }
        let modes = report["replay_options"].items
        return VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: linkEffect)
            if commits.isEmpty || modes.isEmpty {
                Text("The original commits or replacement options are missing. Refresh the comparison before linking.")
            }
            ForEach(modes.indices, id: \.self) { index in
                let mode = modes[index]
                let title = mode == "repair" ? "Link repair task" : mode == "replacement" ? "Link replacement task" : "Link unpublished replay"
                let scope = report["changed_scope"].flag
                    ? "Use the compared target’s inputs for the new workspace. Review the instructions and scope in the new plan before allowing edits."
                    : "Review the retained scope in the new plan."
                let details = (scopeNotices + [scope, linkEffect]).joined(separator: "\n")
                option(title, .link, ["changed_scope": report["changed_scope"], "replay": mode,
                                      "revisions": .array(commits), "quote_version": quote["version"]],
                       "Park the original and create a held draft. \(details)\nOriginal commits in order\n" +
                       commits.map(\.text).joined(separator: "\n"))
                    .disabled(commits.isEmpty)
            }
        }
    }

    private func option(_ title: String, _ action: TargetAction, _ fields: J, _ effect: String) -> some View {
        Button(title) {
            var decision = fields
            decision["action"] = .string(action.rawValue)
            let details = [effect] + scope(for: action) + ["This decision does not update the target or publish work."]
            stage(decision, title, details.joined(separator: "\n"))
        }.desktopAction(.secondary)
    }

    private func scope(for action: TargetAction) -> [String] {
        let task = model.task
        let plan = model.state.workspacePlan(for: task)
        let notice = model.state.targetNotice(for: task)
        var lines = ["Project · \(model.project["display_name"].targetValue)",
                     "Task · \(task.id) · Version \(task["version"].targetValue)",
                     "Starting target · \(plan["branch"].targetValue) · \(plan["reviewed_base"].targetValue)",
                     "Reserved task start · \(plan["reserved_base"].targetValue)",
                     "Task branch · \(plan["task_branch"].targetValue) · \(plan["task_head"].targetValue)"]
        if action == .compare || point.isNull {
            let observed = report["observed"]["target"]["local"]
            lines.append("Last observed local target · \(observed.isNull ? notice["local"].targetValue : observed.targetValue)")
            if action == .compare { lines.append("This inspection determines the current tips and file scope. Review them before deciding.") }
            return lines
        }
        let target = point["target"], remote = target["remote"]
        lines.append("Compared target · \(target["branch"].targetValue) · \(target["local"].targetValue)")
        lines.append("Comparison · \(report["proposal_id"].targetValue)")
        if !remote.isNull {
            lines.append("GitHub · \(remote["repository"].targetValue)")
            for name in ["target", "head"] {
                let ref = remote[name]
                let label = name == "target" ? "Remote target" : "Remote task branch"
                lines.append("\(label) · \(ref["commit"].isNull ? ref.targetValue : ref["commit"].text)")
            }
        } else {
            lines.append("Local comparison only · Remote unconfirmed")
        }
        if action == .grant || action == .setLimit || action == .cancelLink {
            if !replacement.isNull { lines.append("Replacement · " + replacement["successor_task_id"].targetValue) }
            return lines
        }
        if action == .hold || action == .releaseHold { return lines }
        lines.append("Combined tree · \(point["combined_tree"].targetValue) · \(point["method"].text)")
        let changes = action == .link ? comparison["task_changes"] : comparison["combined"]["clean"]["changes"]
        if changes.isNull {
            lines.append("File scope unavailable.")
        } else {
            let label = action == .link ? "Task changes" : "Combined changes"
            lines.append("\(label) · \(changes.items.count)")
            lines += changes.items.map(\.targetChange)
        }
        lines += comparison["combined"]["conflict"]["paths"].items.map { "Conflict · " + $0.text }
        lines += comparison["affected_inputs"].items.map { "Affected input · " + $0.text }
        if point["selected_input_hash"].present && report["selected_input"].isNull {
            lines.append("Selected edits unavailable.")
        }
        lines += report["selected_input"]["files"].items.map { "Selected edit · " + $0.editEvidence }
        if !evidence.isNull && action != .verify {
            lines.append("Verification · \(evidence["verification_id"].targetValue) · \(desktopWords(evidence["outcome"].text))")
        }
        let checks = point["checks"].items
        if checks.isEmpty {
            lines.append(checkPlanMissing ? "Check selection unavailable." : "No checks selected. Manual verification is separate.")
        }
        for (index, check) in checks.enumerated() {
            lines.append("Check · \(check.id) · Input \(check["input_hash"].targetValue)")
            lines.append(commands.indices.contains(index) ? commands[index].targetCommand : "Command unavailable.")
        }
        return lines
    }
}
