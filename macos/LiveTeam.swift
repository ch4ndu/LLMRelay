import SwiftUI

@MainActor
struct LiveTaskControls: View {
    let scope: SessionScope
    let context: DecisionContext

    private enum Action: String {
        case pause = "Pause…", resume = "Resume…", resumeOptions = "Resume options…"
    }

    private var model: DesktopModel { scope.model }
    private var blocked: Bool {
        !scope.current || !model.terminalOwner.isEmpty || model.busy || model.confirmation != nil ||
            model.pending != nil || model.hasOpenWork || ChangesWindow.editing != nil || !model.storageAvailable
    }

    private func control(_ decision: DecisionContext) -> Action? {
        guard decision.live, decision.task["lifecycle"] != "backlog" else { return nil }
        let pending = decision.state["controls"].items.first {
            $0["kind"] == "main_checkout_verify" &&
                ($0["payload"]["task_id"] == decision.task["id"] || $0["attempt_id"] == decision.attempt["id"]) &&
                ($0["attempt_id"].isNull || $0["attempt_id"] == decision.attempt["id"]) &&
                !$0["state"].oneOf("finished", "cancelled", "rejected", "failed", "expired", "superseded")
        }
        if decision.task["attention"] == "paused" {
            guard decision.task.isolatedTask else { return nil }
            let fresh = decision.actions.contains { $0["kind"].oneOf("continue_fresh_dispatch", "fresh_accounted_retry") }
            if decision.allows("continue"), pending == nil, !fresh, !decision.queuedWriterTest,
               !decision.run["probe_admission_id"].present { return .resume }
            let writer = decision.offersRun("resume_run") && decision.run["resume"]["available"].flag &&
                !decision.providerHeld && !decision.decidingResult
            if writer || decision.actions.contains(where: {
                $0["kind"].oneOf("exact_resume", "continue_fresh_dispatch", "fresh_accounted_retry") && decision.offered($0)
            }) { return .resumeOptions }
            return nil
        }
        guard decision.task["attention"] != "pause_requested", pending?["state"] != "awaiting_native_evidence",
              decision.allows("pause_now") else { return nil }
        return .pause
    }

    var body: some View {
        Group {
            if let action = control(context) {
                Button(action.rawValue) {
                    guard let current = openDecisions(), control(current) == action else { return }
                    switch action {
                    case .pause:
                        current.control("pause_now", "Pause now", "Ask all work on this task to stop. Check the recorded stops before resuming.")
                    case .resume:
                        current.control("continue", "Continue automatically", "Resume automatic work on this task. Agents can use provider quota.")
                    case .resumeOptions: break
                    }
                }
                .desktopAction(.secondary)
                .help("Review this task in Decisions before continuing.")
            }
            if context.page == .sessions, let end = context.state.taskEnd(for: context.task),
               end.review(in: context.state, task: context.task, project: context.project) != nil {
                Button(end.phase == .held ? "Retry End…" : "End task…") {
                    guard model.endEditBlock == nil, openDecisions() != nil else { return }
                    model.reviewEnd(end, task: context.task, project: context.project, origin: model.binding)
                }
                .desktopAction(.destructive).disabled(model.endEditBlock != nil)
                .help(model.endEditBlock ?? "Review affected work, workspaces and dependent tasks before confirming.")
            }
        }.disabled(blocked)
    }

    // Controls and End from Sessions must be confirmed on the existing Decisions route.
    private func openDecisions() -> DecisionContext? {
        let pausedTask = context.page == .sessions && scope.sessionID.isEmpty && scope.target.isNull &&
            !model.watchInvalidated && context.task["attention"] == "paused"
        guard !blocked, context.current, !scope.taskID.isEmpty, !scope.projectID.isEmpty,
              context.task["project_id"] == context.project["id"],
              scope.target.isNull || scope.state.resolves(scope.target),
              pausedTask || scope.liveAgents.contains(where: { !$0.isSetup && scope.watchBinding(for: $0) != nil }) else {
            model.showError(DesktopError.stale.localizedDescription)
            return nil
        }
        model.openOverview(.decisions, revision: scope.state["revision"].text, project: scope.projectID, task: scope.taskID)
        let current = DecisionContext(model)
        guard current.current, current.key == context.key, current.task == context.task, current.project == context.project,
              current.target.isNull, current.state["revision"] == scope.state["revision"], model.sessionID.isEmpty,
              model.terminalOwner.isEmpty, !model.busy, model.confirmation == nil, model.pending == nil else { return nil }
        return current
    }
}

struct LiveElapsed: View {
    let sessions: [J]

    var body: some View {
        let start = sessions.compactMap { $0["process_identity"]["observed_started_at"].timestampDate }.min()
        if let start, start <= Date() {
            HStack(spacing: 4) {
                Text("Elapsed")
                Text(start, style: .timer).monospacedDigit()
            }
            .accessibilityElement(children: .combine)
            .accessibilityHint("Since the earliest recorded agent start in this run.")
            .help("Since the earliest recorded agent start in this run · " + start.formatted())
        } else {
            Text("Elapsed time unavailable")
        }
    }
}

@MainActor
struct LiveStages: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext

    private enum Stage: String, CaseIterable {
        case explore = "Explore", plan = "Plan", build = "Build", review = "Review", verify = "Verify"
    }

    private enum Status: String {
        case current = "Current", complete = "Done", pending = "Pending", skipped = "Skipped"
        case waived = "Waived", blocked = "Blocked", changes = "Changes requested", unknown = "Unconfirmed"

        var symbol: String {
            switch self {
            case .current: return "largecircle.fill.circle"
            case .complete: return "checkmark.circle.fill"
            case .pending: return "circle"
            case .skipped, .waived: return "minus.circle"
            case .changes, .blocked: return "exclamationmark.circle"
            case .unknown: return "questionmark.circle"
            }
        }
    }

    private var attempt: J { context.attempt }
    private var progression: J { attempt["progression"] }
    private var exploration: [J] { context.matching("trip_explorer") }
    private var waivers: [J] {
        progression["decisions"].items.filter {
            $0["decision"]["attempt_id"] == attempt["id"] && $0["decision"]["action"] == "waive"
        }
    }

    private var current: Stage? {
        if progression["explorer"].present, !exploration.contains(where: {
            $0["id"] == progression["explorer"] && $0["activated"] == false
        }) { return .explore }
        if progression.isNull, context.sessions.contains(where: {
            $0["role"] == "explorer" && $0["setup_operation_id"].isNull && SessionScope(context.model).agent($0).live
        }) { return .explore }
        switch context.phase {
        case "planning", "plan_review", "awaiting_plan_approval", "awaiting_implementation_authorization": return .plan
        case "implementation": return .build
        case "code_review": return .review
        case "checks", "final_review": return .verify
        default: return nil
        }
    }

    private func status(_ stage: Stage) -> Status {
        if stage == current { return .current }
        switch stage {
        case .explore:
            guard let decision = exploration.first(where: {
                $0["stage"] == "planning" || $0["candidate_hash"] == attempt["candidate_hash"]
            }) else { return context.phase == "planning" ? .pending : .unknown }
            if decision["activated"] == false { return .skipped }
            if waivers.contains(where: { $0["decision"]["gate"] == "exploration" && $0["explorer"] == decision["id"] }) {
                return .waived
            }
            guard decision["activated"].flag else { return .unknown }
            switch decision["outcome"]["outcome"].text {
            case "evidence_ready": return .complete
            case "blocked", "needs_input": return .blocked
            default: return .unknown
            }
        case .plan:
            if progression.planReviewWaived { return .waived }
            if attempt["plan_hash"].present, attempt["plan_approved_at"].timestampDate != nil { return .complete }
            return context.phase == "planning" ? .pending : .unknown
        case .build:
            if context.exactSnapshot { return .complete }
            return attempt["candidate_hash"].isNull ? .pending : .unknown
        case .review, .verify:
            return reviewStatus(verifying: stage == .verify)
        }
    }

    private func reviewStatus(verifying: Bool) -> Status {
        guard attempt["candidate_hash"].present, current != .build, !(verifying && current == .review) else { return .pending }
        // The same files can be published again after a repair. A prior waiver belongs to its exact review.
        if waivers.contains(where: {
            let gate = $0["decision"]["gate"]
            return (verifying ? gate.oneOf("checks", "final_review", "final_repair") : gate == "code_review") &&
                $0["candidate"]["manifest_hash"] == attempt["candidate_hash"] &&
                $0["candidate"]["freeze_id"] == progression["candidate"]["freeze_id"] &&
                $0["checks_revision"] == attempt["selected_checks_revision"] &&
                $0["latest_review"]["id"] == progression["latest_review"]["id"]
        }) { return .waived }
        guard let review = context.currentReview(verifying ? "final" : "code"),
              review["attempt_id"] == attempt["id"], review["delivery_state"] == "finished" else { return .unknown }
        guard context.reviewFollowsPublication(review) else { return .unknown }
        if review["verdict"] == "needs_rework" { return .changes }
        guard review["verdict"] == "approved", context.exactSnapshot else { return .unknown }
        if verifying {
            let required = context.matching("trip_task_verification").filter { $0["required"].flag }
            let unsettled = context.matching("checks").contains {
                $0["candidate_hash"] == attempt["candidate_hash"] &&
                    $0["status"].oneOf("launch_reserved", "running", "recovery_required", "launch_ambiguous")
            }
            guard !unsettled, !required.isEmpty, required.allSatisfy(context.currentPass) else { return .unknown }
        }
        return .complete
    }

    private func repetitions(_ stage: Stage) -> (Int, String) {
        switch stage {
        case .explore: return (exploration.count, "Explorer decisions")
        case .build:
            return (context.sessions.filter { $0["role"] == "implementer" && $0["setup_operation_id"].isNull }.count,
                    "Implementer sessions")
        case .plan, .review, .verify:
            let kind = stage == .plan ? "plan" : stage == .review ? "code" : "final"
            let requests = context.task["reviews"].items.filter { $0["attempt_id"] == attempt["id"] && $0["kind"].text == kind }
            return (requests.count, "review requests")
        }
    }

    var body: some View {
        if context.task["workflow"]["family"] == "trip", !attempt.id.isEmpty {
            HStack(alignment: .top, spacing: studio.rowGap) {
                ForEach(Stage.allCases, id: \.self) { stage in
                    let state = status(stage)
                    let (count, source) = repetitions(stage)
                    let repeatLabel = count > 1 ? " · \(count) \(source)" : ""
                    let label = stage.rawValue + " · " + state.rawValue + repeatLabel
                    VStack(spacing: 2) {
                        HStack(spacing: 3) {
                            Image(systemName: state.symbol)
                            Text(verbatim: stage.rawValue + (count > 1 ? " ×\(count)" : ""))
                        }.font(studio.secondary.weight(state == .current ? .bold : .medium))
                        Text(verbatim: state.rawValue)
                    }
                    .font(studio.secondary).foregroundColor(state == .current ? studio.colors.accent : studio.muted)
                    .frame(maxWidth: .infinity).fixedSize(horizontal: false, vertical: true)
                    .accessibilityElement(children: .ignore).accessibilityLabel(Text(verbatim: label)).help(label)
                }
            }
        }
        TaskOwner(context: context)
    }
}

private extension DecisionContext {
    func reviewFollowsPublication(_ review: J) -> Bool {
        guard let published = attempt["candidate_publication"]["completed_at"].timestampDate,
              let created = review["created_at"].timestampDate else { return false }
        return created >= published
    }

    var ownerCurrent: Bool {
        current && targetMatches && identity?.incarnation == state["incarnation"].text &&
            task["project_id"].matchesIdentifier(project["id"]) && task["id"].present &&
            !model.readOnly && !model.watchInvalidated
    }

    var ownerBlocked: Bool {
        !ownerCurrent || !model.terminalOwner.isEmpty || model.busy || model.pending != nil ||
            model.confirmation != nil || model.hasOpenWork || ChangesWindow.editing != nil
    }

    func ownerRequest(_ progress: QueueProgress) -> QueueEntry? {
        guard current, let identity else { return nil }
        let next = task["progress"]["next_target"]
        let unstarted = task.fields["active_attempt"] == .null && task.fields["progress"] == .null
        if unstarted {
            guard page == .sessions, model.sessionID.isEmpty, target.isNull, attentionID == nil,
                  attention.filter({ $0["target"]["kind"] == "task" }).count == 1 else { return nil }
        } else {
            guard QueueEntry.matchesNextTarget(next, task: task), target.isNull || target == next else { return nil }
        }
        guard var row = QueueEntry.nextRequests(model.queueRequests, in: state, identity: identity)[task.id],
              row.ticket?.task == task, row.project == project, state.resolves(row.item["target"]),
              attentionID == nil || attentionID == row.item.id else { return nil }
        if row.requestOwner == .you, !ownerCurrent { return nil }
        row.progress = progress
        return row
    }

    func ownerReport(_ progress: QueueProgress, request: QueueEntry?) -> TaskReport? {
        guard ownerCurrent, let identity, attempt["id"].present else { return nil }
        let destination = task["progress"].fields["next_target"]
        let action = request?.item["action"]["kind"] ?? .null
        if let request {
            guard case .request(let id, let selected) = request.focus, request.requestVerified,
                  request.identity == identity, request.ticket?.task == task, request.project == project,
                  selected == request.item["target"], state.row("attention", id) == request.item, state.resolves(selected),
                  destination == selected, target.isNull || target == selected,
                  (action == "review_plan" && selected["kind"] == "attempt") ||
                    (action == "review_result" && selected["kind"].oneOf("attempt", "task")) else { return nil }
        } else if !target.isNull || (destination != .null && !(terminal && task["progress"].isNull)) { return nil }

        let kind: String
        let source: ReportSource.Kind
        let id: String
        let revision: String
        if single {
            guard boundResult, !retired, run["probe_admission_id"].isNull,
                  request == nil || action == "review_result",
                  progress.owner == .single || progress.owner == .you || (acceptedResult && task["progress"].isNull) else { return nil }
            kind = "single"
            source = .single
            id = run["result"].id
            revision = attempt["candidate_hash"].text
        } else if progress.owner == .you {
            guard live, task.automaticTaskStep == nil, task["task_access"]["state"] != "blocked",
                  request == nil || action == "review_plan",
                  attempt["phase"].oneOf("awaiting_plan_approval", "awaiting_implementation_authorization"),
                  !actions.contains(where: { $0["kind"] == "migrate_attempt" }) else { return nil }
            kind = "plan"
            source = .plan
            id = attempt["plan_hash"].text
            revision = id
        } else {
            guard request == nil, let reviewKind = progress.reviewKind,
                  let review = currentReview(reviewKind), progress.matchesReviewer(review, task: task),
                  review.has("id", "verdict"), review["delivery_state"] == "finished",
                  reviewKind == "plan" || reviewFollowsPublication(review) else { return nil }
            let reviewers = state["active_sessions"].items.filter { $0["id"] == review["session_id"] }
            guard reviewers.count == 1, reviewers.first?["role"] == task["progress"]["responsible_role"] else { return nil }
            kind = reviewKind == "plan" ? "plan-review" : reviewKind
            source = .review
            id = review.id
            revision = attempt[reviewKind == "plan" ? "plan_hash" : "candidate_hash"].text
        }
        let scope = ReportScope(identity: identity, projectID: project.id, taskID: task.id)
        let key = ReportSource(scope: scope, attemptID: attempt.id, kind: source, id: id)
        let reports = TaskReport.current(self).filter { $0.sourceKey == key && $0.kind == kind && $0.revision == revision }
        return reports.count == 1 ? reports.first : nil
    }
}

@MainActor
struct ReviewReplacementLink: View {
    let context: DecisionContext
    let binding: J
    let revision: J

    private func matches(_ current: DecisionContext) -> Bool {
        current.ownerCurrent && current.attempt["progression"]["revision"] == revision &&
            ReviewReplacement(task: current.task, in: current.state)?.binding == binding
    }

    var body: some View {
        Button("Review in Decisions") {
            let model = context.model
            let current = DecisionContext(model, page: model.page)
            guard context.current, !current.ownerBlocked, matches(current) else {
                model.showError(DesktopError.stale.localizedDescription)
                return
            }
            model.openOverview(.decisions, revision: current.state["revision"].text, project: current.project.id, task: current.task.id)
        }.desktopAction(.primary).disabled(context.ownerBlocked || !matches(context))
    }
}

@MainActor
struct PermissionDeadline<Content: View>: View {
    let deadline: Date?
    @ViewBuilder let content: (Date) -> Content

    var body: some View {
        if let deadline {
            TimelineView(.explicit([Date.distantPast, deadline])) { _ in content(Date()) }
        } else {
            content(Date())
        }
    }
}

@MainActor
struct TaskOwner: View {
    let context: DecisionContext
    var row: QueueEntry?
    @Environment(\.studio) private var studio
    @State private var opened: TaskReport?

    private func request(_ current: DecisionContext, progress: QueueProgress) -> QueueEntry? {
        if let row { return row.isRequest ? row : nil }
        return current.ownerRequest(progress)
    }

    private var stage: String {
        guard context.single else { return "" }
        let run = context.currentRun && context.run["stage"].present ? desktopWords(context.run["stage"].text) : "Stage unavailable"
        return "Single agent · " + run + " · "
    }

    var body: some View {
        let progress = QueueProgress(task: context.task, decisions: context.decisions)
        let pending = request(context, progress: progress)
        let fallbackOwner = progress.ownerWithoutRequest(for: context.task)
        let taskNotice = pending?.item["target"]["kind"] == "task" &&
            pending?.item["action"]["kind"].oneOf("open_task", "resolve_issue") == true
        let replacement = row == nil && (pending == nil || taskNotice) ? ReviewReplacement(task: context.task, in: context.state) : nil
        let report = replacement == nil ? context.ownerReport(progress, request: pending) : nil
        let expectsReport = pending == nil || pending?.item["action"]["kind"].oneOf("review_plan", "review_result") == true
        let missing = expectsReport && report == nil && replacement == nil
        VStack(alignment: .leading, spacing: studio.rowGap) {
            PermissionDeadline(deadline: pending?.deadline) { now in
                let step = (row ?? pending)?.step(at: now)
                let owner = replacement == nil ? step?.owner ?? fallbackOwner : .you
                let reason = replacement?.failure ?? step?.reason ?? (pending == nil ? progress.reason : nil)
                let next = replacement == nil ? step?.next ?? progress.nextOperation(for: context.model.selectedTask) : nil
                let parts: [String?] = [stage + "Next · " + owner.rawValue, reason, next, context.single ? progress.lastStep : nil,
                                        context.single && missing ? "Report unavailable" : nil]
                Text(verbatim: parts.compactMap { $0 }.joined(separator: " · ")).fixedSize(horizontal: false, vertical: true)
            }
            if !context.single { Text(verbatim: progress.lastStep).foregroundColor(studio.muted) }
            if let replacement {
                ReviewReplacementLink(context: context, binding: replacement.binding,
                                      revision: context.attempt["progression"]["revision"])
            } else if let report {
                Button("Open " + report.title) { open(report) }
                    .desktopAction(.navigation).disabled(context.ownerBlocked)
            } else if missing && !context.single {
                Text("Report unavailable").foregroundColor(studio.muted)
            }
        }
        .font(studio.secondary)
        .onChange(of: report) { current in
            if opened != nil && opened != current { opened = nil }
        }
        .sheet(item: $opened) { report in ReportReader(model: context.model, report: report) }
    }

    private func open(_ report: TaskReport) {
        let model = context.model
        let current = DecisionContext(model, page: model.page)
        let progress = QueueProgress(task: current.task, decisions: current.decisions)
        guard context.current, !current.ownerBlocked,
              current.ownerReport(progress, request: request(current, progress: progress)) == report else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        opened = report
    }
}
